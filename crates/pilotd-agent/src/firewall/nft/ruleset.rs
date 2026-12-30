use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;
use serde_json::{json, Map, Value};

use super::Reply;

const ITEM_LIMIT: usize = 48 * 1024;
const SNAPSHOT_ITEMS_LIMIT: usize = 450 * 1024;

#[derive(Default)]
struct Totals {
    packets: u128,
    bytes: u128,
    rules: usize,
    counted_rules: usize,
}

impl Totals {
    fn value(&self) -> Value {
        json!({
            "packets": self.packets.to_string(),
            "bytes": self.bytes.to_string(),
            "rules": self.rules,
            "counted_rules": self.counted_rules,
        })
    }
}

#[derive(Default, Serialize)]
struct Snapshot {
    collected_at_ms: u64,
    fingerprint: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    member_fingerprints: Option<MemberFingerprints>,
    truncated: bool,
    omitted_items: usize,
    tables: Vec<Value>,
    chains: Vec<Value>,
    sets: Vec<Value>,
    rules: Vec<Value>,
    objects: Vec<Value>,
    verdicts: Value,
}

#[derive(Serialize)]
struct MemberFingerprints {
    tables: Vec<String>,
    chains: Vec<String>,
    sets: Vec<String>,
    rules: Vec<String>,
    objects: Vec<String>,
}

struct Inventory {
    snapshot: Snapshot,
    left: usize,
    accept: Totals,
    drop: Totals,
    reject: Totals,
    unknown: usize,
}

pub(super) fn snapshot(mut output: Value) -> Reply {
    let entries = output
        .get_mut("nftables")
        .and_then(Value::as_array_mut)
        .ok_or("unsupported")?;
    let mut inventory = Inventory {
        snapshot: Snapshot::default(),
        left: SNAPSHOT_ITEMS_LIMIT,
        accept: Totals::default(),
        drop: Totals::default(),
        reject: Totals::default(),
        unknown: 0,
    };
    for entry in std::mem::take(entries) {
        inventory.push(entry);
    }
    if !inventory.snapshot.truncated {
        let (whole, members) = fingerprints(&inventory.snapshot);
        inventory.snapshot.fingerprint = Some(whole);
        inventory.snapshot.member_fingerprints = Some(members);
    }
    inventory.snapshot.verdicts = json!({
        "accept": inventory.accept.value(),
        "drop": inventory.drop.value(),
        "reject": inventory.reject.value(),
        "unknown_rules": inventory.unknown,
    });
    inventory.snapshot.collected_at_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    serde_json::to_value(inventory.snapshot).map_err(|_| "failed")
}

impl Inventory {
    fn push(&mut self, entry: Value) {
        let Value::Object(entry) = entry else {
            self.omit();
            return;
        };
        let Some((kind, Value::Object(mut item))) = entry.into_iter().next() else {
            self.omit();
            return;
        };
        if kind == "metainfo" {
            return;
        }
        if let Some(handle) = item.get_mut("handle") {
            if let Some(number) = unsigned(handle) {
                *handle = json!(number.to_string());
            }
        }
        let collection = match kind.as_str() {
            "table" => &mut self.snapshot.tables,
            "chain" => &mut self.snapshot.chains,
            "set" | "map" | "meter" => {
                item.insert("kind".into(), json!(kind));
                if trim_set(&mut item) {
                    self.snapshot.truncated = true;
                }
                &mut self.snapshot.sets
            }
            "rule" => {
                let (item, verdict, counted) = rule(item);
                if !self.consume(&item) {
                    return;
                }
                if let Some(totals) = match verdict {
                    Some("accept") => Some(&mut self.accept),
                    Some("drop") => Some(&mut self.drop),
                    Some("reject") => Some(&mut self.reject),
                    _ => None,
                } {
                    totals.rules += 1;
                    if let Some((packets, bytes)) = counted {
                        totals.counted_rules += 1;
                        totals.packets += u128::from(packets);
                        totals.bytes += u128::from(bytes);
                    }
                } else {
                    self.unknown += 1;
                }
                self.snapshot.rules.push(item);
                return;
            }
            _ => {
                item = Map::from_iter([(kind, Value::Object(item))]);
                &mut self.snapshot.objects
            }
        };
        let item = Value::Object(item);
        if fits(&mut self.left, &item) {
            collection.push(item);
        } else {
            self.omit();
        }
    }

    fn consume(&mut self, item: &Value) -> bool {
        if fits(&mut self.left, item) {
            true
        } else {
            self.omit();
            false
        }
    }

    fn omit(&mut self) {
        self.snapshot.truncated = true;
        self.snapshot.omitted_items += 1;
    }
}

fn fits(left: &mut usize, item: &Value) -> bool {
    // Include both array separators and one member fingerprint string.
    let size = value_len(item) + 20;
    if size > ITEM_LIMIT || size > *left {
        return false;
    }
    *left -= size;
    true
}

fn value_len(value: &impl Serialize) -> usize {
    // Serializing Value into a Vec can only fail at the recursion limit or on
    // an allocation failure. Treat a serialization error as an omitted item.
    serde_json::to_vec(value).map_or(ITEM_LIMIT + 1, |v| v.len())
}

fn trim_set(item: &mut Map<String, Value>) -> bool {
    let Some(elements) = item.remove("elem") else {
        return false;
    };
    let Value::Array(mut elements) = elements else {
        item.insert("elem".into(), elements);
        return false;
    };
    let item_bytes = value_len(item);
    let mut remaining = ITEM_LIMIT.saturating_sub(item_bytes + 128);
    let total = elements.len();
    let retained = elements
        .iter()
        .take_while(|element| {
            let size = value_len(element) + 1;
            if size > remaining {
                return false;
            }
            remaining -= size;
            true
        })
        .count();
    elements.truncate(retained);
    item.insert("elem".into(), Value::Array(elements));
    if retained < total {
        item.insert("elements_omitted".into(), json!(total - retained));
        true
    } else {
        false
    }
}

// libnftables serializes u64 counters as Jansson signed integers.
fn unsigned(value: &Value) -> Option<u64> {
    value.as_u64().or_else(|| value.as_i64().map(|v| v as u64))
}

fn inline_counter(statement: &Value) -> Option<(u64, u64)> {
    let counter = statement.get("counter")?;
    Some((
        unsigned(counter.get("packets")?)?,
        unsigned(counter.get("bytes")?)?,
    ))
}

type Rule = (Value, Option<&'static str>, Option<(u64, u64)>);

fn rule(mut row: Map<String, Value>) -> Rule {
    let empty = vec![];
    let expr = row.get("expr").and_then(Value::as_array).unwrap_or(&empty);
    let verdict = expr.last().and_then(|expr| {
        ["accept", "drop", "reject"]
            .into_iter()
            .find(|kind| expr.get(kind).is_some())
    });
    let counters: Vec<_> = expr
        .iter()
        .enumerate()
        .filter(|(_, statement)| statement.get("counter").is_some())
        .collect();
    let (counter, counted) = match counters.as_slice() {
        [(index, statement)] => {
            let counter = inline_counter(statement);
            // A match after a counter can filter out packets it already counted.
            // Log statements alone between the counter and verdict are unconditional.
            let reaches_verdict = verdict.is_some()
                && *index < expr.len() - 1
                && expr[index + 1..expr.len() - 1]
                    .iter()
                    .all(|statement| statement.get("log").is_some());
            (counter, counter.filter(|_| reaches_verdict))
        }
        _ => (None, None),
    };
    row.insert("verdict".into(), json!(verdict));
    row.insert("verdict_counted".into(), json!(counted.is_some()));
    row.insert(
        "counter".into(),
        counter.map_or(Value::Null, |(packets, bytes)| {
            json!({ "packets": packets.to_string(), "bytes": bytes.to_string() })
        }),
    );
    (Value::Object(row), verdict, counted)
}

fn sort_key(value: &Value) -> (&str, &str, &str) {
    let get = |field| value.get(field).and_then(Value::as_str).unwrap_or_default();
    (get("family"), get("table"), get("chain"))
}

fn fingerprints(snapshot: &Snapshot) -> (String, MemberFingerprints) {
    fn member(item: &Value, set: bool) -> String {
        let mut item = item.clone();
        if set {
            stable_set(&mut item);
        }
        clear_state(&mut item);
        let mut hasher = DefaultHasher::new();
        item.hash(&mut hasher);
        format!("{:016x}", hasher.finish())
    }

    // Change markers within the same Agent version, never authorization or
    // concurrency tokens. Retain rule order within each independent chain.
    let members = MemberFingerprints {
        tables: snapshot
            .tables
            .iter()
            .map(|item| member(item, false))
            .collect(),
        chains: snapshot
            .chains
            .iter()
            .map(|item| member(item, false))
            .collect(),
        sets: snapshot
            .sets
            .iter()
            .map(|item| member(item, true))
            .collect(),
        rules: snapshot
            .rules
            .iter()
            .map(|item| member(item, false))
            .collect(),
        objects: snapshot
            .objects
            .iter()
            .map(|item| member(item, false))
            .collect(),
    };
    let mut whole = DefaultHasher::new();
    for group in [
        &members.tables,
        &members.chains,
        &members.sets,
        &members.objects,
    ] {
        let mut ordered: Vec<_> = group.iter().collect();
        ordered.sort_unstable();
        ordered.hash(&mut whole);
    }
    let mut ordered: Vec<_> = snapshot.rules.iter().zip(&members.rules).collect();
    ordered.sort_by(|(a, _), (b, _)| sort_key(a).cmp(&sort_key(b)));
    for (_, member) in ordered {
        member.hash(&mut whole);
    }
    (format!("{:016x}", whole.finish()), members)
}

fn stable_set(set: &mut Value) {
    let runtime = set.get("timeout").is_some()
        || set
            .get("flags")
            .and_then(Value::as_array)
            .is_some_and(|flags| {
                flags
                    .iter()
                    .any(|flag| matches!(flag.as_str(), Some("dynamic" | "timeout")))
            });
    if let Some(set) = set.as_object_mut() {
        if runtime {
            // Dynamic and expiring membership is visible in the snapshot, but
            // changes as packets arrive or timers expire.
            set.remove("elem");
            set.remove("count");
        } else if let Some(elements) = set.get_mut("elem").and_then(Value::as_array_mut) {
            elements.retain(|value| {
                let element = value.as_array().and_then(|v| v.first()).unwrap_or(value);
                element.get("elem").is_none_or(|elem| {
                    elem.get("timeout").is_none() && elem.get("expires").is_none()
                })
            });
            for element in elements.iter_mut() {
                clear_state(element);
            }
            elements.sort_by_cached_key(Value::to_string);
            if elements.is_empty() {
                set.remove("elem");
                set.remove("count");
            }
        }
    }
}

fn clear_state(value: &mut Value) {
    match value {
        Value::Object(fields) => {
            if let Some(counter) = fields.get_mut("counter").and_then(Value::as_object_mut) {
                counter.remove("bytes");
                counter.remove("packets");
            }
            if let Some(quota) = fields.get_mut("quota").and_then(Value::as_object_mut) {
                quota.remove("used");
                quota.remove("used_unit");
            }
            if let Some(last) = fields.get_mut("last") {
                *last = Value::Null;
            }
            if let Some(element) = fields.get_mut("elem").and_then(Value::as_object_mut) {
                element.remove("expires");
            }
            for field in fields.values_mut() {
                clear_state(field);
            }
        }
        Value::Array(values) => values.iter_mut().for_each(clear_state),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_counter_precision_and_counts_only_unconditional_verdicts() {
        let value = snapshot(json!({"nftables":[
            {"rule":{"family":"inet","table":"fw","chain":"input","handle":1,
                "expr":[{"counter":{"bytes":-1,"packets":2}},{"log":null},{"drop":null}]}},
            {"rule":{"family":"inet","table":"fw","chain":"input","handle":2,
                "expr":[{"counter":{"bytes":64,"packets":1}},{"match":{}},{"drop":null}]}},
            {"rule":{"family":"inet","table":"fw","chain":"input","handle":3,
                "expr":[{"counter":"shared"},{"accept":null}]}},
            {"rule":{"family":"inet","table":"fw","chain":"input","handle":4,
                "expr":[{"jump":{"target":"other"}}]}},
        ]}))
        .unwrap();
        assert_eq!(value["rules"][0]["handle"], "1");
        assert_eq!(value["rules"][0]["counter"]["bytes"], u64::MAX.to_string());
        assert_eq!(value["verdicts"]["drop"]["bytes"], u64::MAX.to_string());
        assert_eq!(value["verdicts"]["drop"]["rules"], 2);
        assert_eq!(value["verdicts"]["drop"]["counted_rules"], 1);
        assert!(value["rules"][2]["counter"].is_null());
        assert_eq!(value["verdicts"]["unknown_rules"], 1);
    }

    #[test]
    fn ignores_runtime_state_but_detects_rule_order_and_static_membership() {
        let baseline = json!({"nftables":[
            {"set":{"name":"dynamic","flags":["dynamic","timeout"],"elem":[1]}},
            {"set":{"name":"static","elem":[1,2]}},
            {"counter":{"name":"shared","packets":0,"bytes":0}},
            {"rule":{"family":"ip","table":"fw","chain":"input","handle":1,
                "expr":[{"quota":{"val":1}},{"last":null},{"counter":{"bytes":0,"packets":0}},{"drop":null}]}},
            {"rule":{"family":"ip","table":"fw","chain":"input","handle":2,"expr":[{"accept":null}]}},
        ]});
        let original = snapshot(baseline.clone()).unwrap()["fingerprint"].clone();
        let mut next = baseline;
        next["nftables"][0]["set"]["elem"] = json!([1, 2, 3]);
        next["nftables"][0]["set"]["count"] = json!(3);
        next["nftables"][1]["set"]["elem"] = json!([2, 1]);
        next["nftables"][2]["counter"]["packets"] = json!(10);
        next["nftables"][3]["rule"]["expr"][0]["quota"]["used"] = json!(12);
        next["nftables"][3]["rule"]["expr"][1]["last"] = json!({"used":1});
        next["nftables"][3]["rule"]["expr"][2]["counter"]["bytes"] = json!(120);
        let unchanged = snapshot(next.clone()).unwrap();
        assert_eq!(unchanged["fingerprint"], original);
        assert_eq!(
            unchanged["member_fingerprints"]["rules"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        next["nftables"].as_array_mut().unwrap().swap(3, 4);
        assert_ne!(snapshot(next.clone()).unwrap()["fingerprint"], original);
        next["nftables"].as_array_mut().unwrap().swap(3, 4);
        next["nftables"][1]["set"]["elem"] = json!([2, 3]);
        assert_ne!(snapshot(next).unwrap()["fingerprint"], original);
    }

    #[test]
    fn large_sets_keep_identity_and_report_omitted_elements() {
        let many = vec!["x".repeat(1024); 200];
        let value = snapshot(json!({"nftables":[
            {"set":{"family":"inet","table":"fw","name":"large","elem":many}}
        ]}))
        .unwrap();
        assert_eq!(value["sets"][0]["name"], "large");
        assert!(value["sets"][0]["elements_omitted"].as_u64().unwrap() > 0);
        assert_eq!(value["truncated"], true);
        assert!(value["fingerprint"].is_null());
        assert!(value.get("member_fingerprints").is_none());
    }
}
