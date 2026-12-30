//! Validate the envelope and the fields read by the Web console. Expressions,
//! set elements and other nftables-specific fields stay as JSON.
use serde_json::Value;

use super::Operation;

const MAX_DATE_SECS: u64 = 253_402_300_799; // End of year 9999.

pub(super) fn parse(body: &[u8], operation: Option<Operation>) -> Option<Value> {
    let value: Value = serde_json::from_slice(body).ok()?;
    let object = value.as_object()?;
    let valid = match operation {
        None => !object.contains_key("ticket") && snapshot(&value),
        Some(Operation::Preview | Operation::Restore) => {
            !object.contains_key("management")
                && ticket(&value["ticket"])
                && seconds(&value["expires_at"])
                && duration(&value["seconds_remaining"])
                && value["ruleset"].is_string()
                && config(&value["config"])
        }
        Some(Operation::Apply) => {
            let state = &value["management"];
            ticket(&value["ticket"])
                && seconds(&value["confirm_by"])
                && duration(&value["seconds_remaining"])
                && active_management(state)
                && value["confirm_by"] == state["pending"]["confirm_by"]
                && last_action(state) == Some("applied")
        }
        Some(operation @ (Operation::Confirm | Operation::Rollback)) => {
            let state = &value["management"];
            let expected = if matches!(operation, Operation::Confirm) {
                "confirmed"
            } else {
                "rolled_back"
            };
            object.len() == 1
                && active_management(state)
                && state["pending"].is_null()
                && last_action(state) == Some(expected)
        }
    };
    valid.then_some(value)
}

fn snapshot(value: &Value) -> bool {
    let inventory = &value["ruleset"];
    let logs = &value["logs"];
    seconds(&value["collected_at_secs"])
        && inventory["collected_at_ms"]
            .as_u64()
            .is_some_and(|v| (1..=MAX_DATE_SECS * 1_000).contains(&v))
        && (inventory["fingerprint"].is_string() || inventory["fingerprint"].is_null())
        && inventory["truncated"].is_boolean()
        && inventory["omitted_items"].is_u64()
        && optional(inventory, "member_fingerprints", |fingerprints| {
            ["tables", "chains", "sets", "rules", "objects"]
                .into_iter()
                .all(|kind| {
                    fingerprints[kind].as_array().is_some_and(|values| {
                        values.iter().all(Value::is_string)
                            && inventory[kind]
                                .as_array()
                                .is_some_and(|items| items.len() == values.len())
                    })
                })
        })
        && rows(&inventory["objects"], nft_object)
        && rows(&inventory["tables"], table)
        && rows(&inventory["chains"], chain)
        && rows(&inventory["sets"], set)
        && rows(&inventory["rules"], rule)
        && ["accept", "drop", "reject"].into_iter().all(|verdict| {
            let summary = &inventory["verdicts"][verdict];
            counter(summary)
                && summary["counted_rules"]
                    .as_u64()
                    .zip(summary["rules"].as_u64())
                    .is_some_and(|(counted, total)| counted <= total)
        })
        && inventory["verdicts"]["unknown_rules"].is_u64()
        && logs["error"].is_string()
        && logs["truncated"].is_boolean()
        && logs["since_secs"]
            .as_u64()
            .zip(value["collected_at_secs"].as_u64())
            .is_some_and(|(since, end)| since <= end)
        && logs["total"].is_u64()
        && rows(&logs["sources"], rank)
        && rows(&logs["ports"], rank)
        && value
            .get("management")
            .is_some_and(|value| value.is_null() || management(value))
}

fn table(row: &Value) -> bool {
    row["family"].is_string() && row["name"].is_string()
}

fn chain(row: &Value) -> bool {
    table(row)
        && row["table"].is_string()
        && optional(row, "hook", Value::is_string)
        && optional(row, "prio", Value::is_i64)
        && optional(row, "policy", verdict)
}

fn set_type(value: &Value) -> bool {
    value.is_string()
        || rows(value, Value::is_string)
        || value
            .as_object()
            .is_some_and(|v| v.len() == 1 && v.contains_key("typeof"))
}

fn set(row: &Value) -> bool {
    table(row)
        && row["table"].is_string()
        && optional(row, "type", set_type)
        && optional(row, "map", set_type)
        && row["kind"].is_string()
        && optional(row, "elements_omitted", Value::is_u64)
        && optional(row, "elem", Value::is_array)
}

fn nft_object(row: &Value) -> bool {
    row.as_object().is_some_and(|row| {
        row.len() == 1
            && row.values().all(|item| {
                item.is_object()
                    && ["family", "table", "name"]
                        .into_iter()
                        .all(|field| optional(item, field, Value::is_string))
                    && optional(item, "handle", |value| value.is_string() || value.is_u64())
            })
    })
}

fn rule(row: &Value) -> bool {
    row["family"].is_string()
        && row["table"].is_string()
        && row["chain"].is_string()
        && row["handle"]
            .as_str()
            .is_some_and(|value| value.parse::<u64>().is_ok())
        && row["expr"].is_array()
        && optional(row, "comment", Value::is_string)
        && (row["verdict"].is_null() || verdict(&row["verdict"]))
        && row["verdict_counted"].is_boolean()
        && (row["counter"].is_null() || counter(&row["counter"]))
        && (row["verdict_counted"] != true || verdict(&row["verdict"]) && counter(&row["counter"]))
}

fn verdict(value: &Value) -> bool {
    matches!(value.as_str(), Some("accept" | "drop" | "reject"))
}

fn counter(value: &Value) -> bool {
    ["packets", "bytes"].into_iter().all(|field| {
        value[field].as_str().is_some_and(|count| {
            count.bytes().all(|b| b.is_ascii_digit()) && count.parse::<u128>().is_ok()
        })
    })
}

fn rank(row: &Value) -> bool {
    row["name"].is_string() && row["count"].is_u64()
}

fn rows(value: &Value, validate: impl Fn(&Value) -> bool) -> bool {
    value
        .as_array()
        .is_some_and(|items| items.iter().all(validate))
}

fn optional(value: &Value, field: &str, validate: impl FnOnce(&Value) -> bool) -> bool {
    value
        .get(field)
        .is_none_or(|field| field.is_null() || validate(field))
}

fn management(value: &Value) -> bool {
    if value["enabled"] == false {
        return value.as_object().is_some_and(|v| v.len() == 2)
            && management_error(&value["error"]);
    }
    active_management(value)
}

fn active_management(value: &Value) -> bool {
    value["enabled"] == true
        && value.get("ticket").is_none()
        && config(&value["config"])
        && value["backup_available"].is_boolean()
        && optional(value, "missing", Value::is_boolean)
        && rows(&value["audit"], |row| {
            matches!(
                row["action"].as_str(),
                Some(
                    "apply_started"
                        | "applied"
                        | "apply_failed"
                        | "confirmed"
                        | "rolled_back"
                        | "recovered"
                        | "rollback_failed"
                )
            ) && seconds(&row["at"])
                && optional(row, "source", Value::is_string)
                && optional(row, "before", audit_counts)
                && optional(row, "after", audit_counts)
        })
        && optional(value, "error", management_error)
        && value.get("pending").is_some_and(|pending| {
            pending.is_null()
                || (pending.get("ticket").is_none()
                    && seconds(&pending["confirm_by"])
                    && duration(&pending["seconds_remaining"]))
        })
}

fn audit_counts(value: &Value) -> bool {
    ["rules", "forwards", "allowlist", "denylist"]
        .into_iter()
        .all(|key| value[key].is_u64())
}

fn last_action(value: &Value) -> Option<&str> {
    value["audit"].as_array()?.last()?["action"].as_str()
}

fn management_error(value: &Value) -> bool {
    matches!(
        value.as_str(),
        Some(
            "denied"
                | "permission_denied"
                | "unsupported"
                | "invalid_request"
                | "stale"
                | "expired"
                | "conflict"
                | "busy"
                | "offline"
                | "unavailable"
                | "uncertain"
                | "failed"
                | "not_found"
                | "too_large"
                | "timeout"
        )
    )
}

fn config(value: &Value) -> bool {
    rows(&value["rules"], |row| {
        matches!(row["chain"].as_str(), Some("input" | "output" | "forward"))
            && verdict(&row["action"])
            && matches!(row["protocol"].as_str(), Some("any" | "tcp" | "udp"))
            && optional(row, "source", Value::is_string)
            && optional(row, "destination", Value::is_string)
            && optional(row, "port", port)
    }) && rows(&value["forwards"], |row| {
        row["ingress"].is_string()
            && matches!(row["protocol"].as_str(), Some("tcp" | "udp"))
            && port(&row["listen_port"])
            && row["destination"].is_string()
            && port(&row["destination_port"])
    }) && rows(&value["allowlist"], Value::is_string)
        && rows(&value["denylist"], Value::is_string)
}

fn port(value: &Value) -> bool {
    value.as_u64().is_some_and(|p| (1..=65535).contains(&p))
}

fn seconds(value: &Value) -> bool {
    value
        .as_u64()
        .is_some_and(|v| (1..=MAX_DATE_SECS).contains(&v))
}

fn duration(value: &Value) -> bool {
    value.as_u64().is_some_and(|v| v <= 120)
}

fn ticket(value: &Value) -> bool {
    value
        .as_str()
        .is_some_and(|v| v.len() == 48 && v.bytes().all(|b| b.is_ascii_hexdigit()))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn parse_value(value: &Value, operation: Option<Operation>) -> Option<Value> {
        parse(&serde_json::to_vec(value).unwrap(), operation)
    }

    fn plan() -> Value {
        json!({
            "rules":[{"chain":"input", "action":"drop", "protocol":"tcp",
                "source":"192.0.2.0/24", "destination":null, "port":80}],
            "forwards":[{"ingress":"test0", "protocol":"udp", "listen_port":5000,
                "destination":"2001:db8::1", "destination_port":5001}],
            "allowlist":["2001:db8::/64"],
            "denylist":[]
        })
    }

    #[test]
    fn management_replies_are_validated_for_the_requested_operation() {
        let ticket = "123abc".repeat(8);
        let mut preview = json!({
            "ticket":ticket, "expires_at":1_700_000_120, "seconds_remaining":120,
            "ruleset":"add table inet pilotd", "config":plan()
        });
        assert!(parse_value(&preview, Some(Operation::Preview)).is_some());
        assert!(parse_value(&preview, Some(Operation::Restore)).is_some());
        assert!(parse_value(&preview, Some(Operation::Apply)).is_none());
        assert!(parse_value(&preview, None).is_none());
        preview["ticket"] = json!("bogus-ticket");
        assert!(parse_value(&preview, Some(Operation::Preview)).is_none());

        let pending = json!({"confirm_by":1_700_000_060, "seconds_remaining":55});
        let state = json!({
            "enabled":true, "config":plan(), "pending":pending, "backup_available":false,
            "audit":[{"action":"applied", "at":1_700_000_000, "source":"editor"}]
        });
        let mut apply = json!({
            "ticket":ticket, "confirm_by":pending["confirm_by"], "seconds_remaining":55,
            "management":state
        });
        assert!(parse_value(&apply, Some(Operation::Apply)).is_some());
        apply["management"]["pending"]["confirm_by"] = json!(1_700_000_100);
        assert!(parse_value(&apply, Some(Operation::Apply)).is_none());

        let mut finish = json!({"management":state});
        assert!(parse_value(&finish, Some(Operation::Confirm)).is_none());
        finish["management"]["pending"] = Value::Null;
        finish["management"]["audit"][0]["action"] = json!("confirmed");
        assert!(parse_value(&finish, Some(Operation::Confirm)).is_some());
        assert!(parse_value(&finish, Some(Operation::Rollback)).is_none());
        finish["management"]["audit"][0]["action"] = json!("rolled_back");
        assert!(parse_value(&finish, Some(Operation::Rollback)).is_some());
        finish["management"]["config"]["forwards"][0]["ingress"] = json!(["test0"]);
        assert!(parse_value(&finish, Some(Operation::Rollback)).is_none());
    }

    #[test]
    fn malformed_rows_and_status_do_not_reach_the_browser() {
        let sum = json!({
            "packets":"2", "bytes":"240", "rules":1, "counted_rules":1
        });
        let rule = json!({
            "family":"inet", "table":"demo", "chain":"input", "handle":"8",
            "expr":[{"counter":{"packets":2, "bytes":240}}, {"drop":null}],
            "verdict":"drop", "verdict_counted":true, "counter":{"packets":"2", "bytes":"240"}
        });
        let mut snapshot = json!({
            "ruleset":{
                "collected_at_ms":1_700_000_000_000u64,
                "fingerprint":"0123456789abcdef", "truncated":false,
                "omitted_items":0, "objects":[],
                "rules":[rule], "tables":[], "chains":[], "sets":[],
                "member_fingerprints":{
                    "rules":["hash"], "tables":[], "chains":[], "sets":[], "objects":[]
                },
                "verdicts":{"accept":sum, "drop":sum, "reject":sum, "unknown_rules":0}
            },
            "logs":{
                "error":"", "since_secs":1_699_999_900, "total":1, "truncated":false,
                "sources":[{"name":"192.0.2.1", "count":1}], "ports":[]
            },
            "collected_at_secs":1_700_000_000,
            "management":{"enabled":false, "error":"unavailable"}
        });
        assert_eq!(parse_value(&snapshot, None), Some(snapshot.clone()));
        snapshot["ruleset"]["rules"][0]["expr"] = json!({"counter":{}});
        assert!(parse_value(&snapshot, None).is_none());
        snapshot["ruleset"]["rules"][0] = rule;
        snapshot["logs"]["sources"][0]["count"] = json!("1");
        assert!(parse_value(&snapshot, None).is_none());
        snapshot["logs"]["sources"][0]["count"] = json!(1);
        snapshot["management"]["enabled"] = json!(true);
        assert!(parse_value(&snapshot, None).is_none());
    }
}
