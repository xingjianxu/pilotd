use std::collections::{HashMap, HashSet};

use pilotd_proto::dae_history::{
    valid_id, valid_name, SelectionChange, MAX_SELECTION_BYTES, NODE_AVAILABILITY, NODE_LATENCY,
    OUTBOUND_DOWNLOAD, OUTBOUND_UPLOAD,
};
use pilotd_proto::v1::{metric_sample::Value, DataQuality, MetricKind, MetricSample, MetricUnit};
use rusqlite::{params, Connection, Transaction};
use serde::Serialize;

use crate::ingest::aggregate::BucketKey;

pub(crate) const RETENTION_MS: i64 = 30 * 24 * 60 * 60 * 1_000;
const MAX_EVENTS: usize = 500;
const MAX_STORED_EVENTS_PER_NODE: i64 = 20_000;
pub(crate) const MAX_SERIES_PER_NODE: usize = 1_024;

pub(crate) type SelectionEvent = (String, SelectionChange);

#[derive(Serialize)]
pub(crate) struct SelectionHistory {
    events: Vec<SelectionChange>,
    truncated: bool,
}

pub(crate) fn parse_event(sample: &MetricSample) -> Option<SelectionChange> {
    let Some(Value::StateValue(state)) = &sample.value else {
        return None;
    };
    if !sample.labels.is_empty()
        || sample.covered_duration_ms.is_some()
        || sample.unit != MetricUnit::State as i32
        || sample.kind != MetricKind::State as i32
        || sample.quality != DataQuality::Ok as i32
        || state.restart_count != 0
        || state.state_since_ms != sample.collected_at_ms
        || state.current_state.len() > MAX_SELECTION_BYTES
    {
        return None;
    }
    let event: SelectionChange = serde_json::from_str(&state.current_state).ok()?;
    (event.observed_at_ms == sample.collected_at_ms && event.valid()).then_some(event)
}

fn label<'a>(sample: &'a MetricSample, key: &str) -> Option<&'a str> {
    sample
        .labels
        .iter()
        .find(|label| label.key == key)
        .map(|label| label.value.as_str())
}

fn valid_health_labels(sample: &MetricSample) -> bool {
    sample.labels.len() == 4
        && label(sample, "node_id").is_some_and(valid_id)
        && matches!(label(sample, "ip_version"), Some("4" | "6"))
        && matches!(
            (label(sample, "protocol"), label(sample, "purpose")),
            (Some("tcp"), Some("data")) | (Some("udp"), Some("data" | "dns"))
        )
}

pub(crate) fn valid_trend(sample: &MetricSample) -> bool {
    let quality = DataQuality::try_from(sample.quality).ok();
    match sample.metric_id.as_str() {
        NODE_LATENCY => {
            valid_health_labels(sample)
                && sample.covered_duration_ms.is_none()
                && sample.unit == MetricUnit::Milliseconds as i32
                && sample.kind == MetricKind::Gauge as i32
                && match (&sample.value, quality) {
                    (Some(Value::GaugeValue(ms)), Some(DataQuality::Ok)) => {
                        ms.is_finite() && *ms >= 0.0
                    }
                    (None, Some(DataQuality::NoData)) => true,
                    _ => false,
                }
        }
        NODE_AVAILABILITY => {
            valid_health_labels(sample)
                && sample.covered_duration_ms.is_none()
                && sample.unit == MetricUnit::Ppm as i32
                && sample.kind == MetricKind::Ratio as i32
                && quality == Some(DataQuality::Ok)
                && matches!(&sample.value, Some(Value::RatioValue(r)) if
                    r.denominator == 1
                    && r.numerator <= 1
                    && r.loss_ppm == Some(r.numerator as u32 * 1_000_000))
        }
        OUTBOUND_UPLOAD | OUTBOUND_DOWNLOAD => {
            sample.labels.len() == 2
                && matches!(label(sample, "kind"), Some("group" | "builtin"))
                && label(sample, "outbound").is_some_and(valid_name)
                && sample.unit == MetricUnit::BytesPerSec as i32
                && sample.kind == MetricKind::Rate as i32
                && match (&sample.value, quality) {
                    (Some(Value::RateValue(r)), Some(DataQuality::Ok)) => {
                        sample.covered_duration_ms.is_some_and(|ms| {
                            (1..=pilotd_proto::dae_history::MAX_COVERAGE_MS).contains(&ms)
                        }) && r.delta <= i64::MAX as u64
                            && r.value_per_sec.is_finite()
                            && r.value_per_sec >= 0.0
                            && r.peak_per_sec == r.value_per_sec
                    }
                    (None, Some(DataQuality::Gap | DataQuality::CounterReset)) => {
                        sample.covered_duration_ms.is_none()
                    }
                    _ => false,
                }
        }
        _ => false,
    }
}

#[derive(Default)]
pub(crate) struct SeriesBudget<'a> {
    seen_by_node: HashMap<&'a str, HashSet<(String, String)>>,
}

impl<'a> SeriesBudget<'a> {
    pub(crate) fn admit(
        &mut self,
        tx: &Transaction<'_>,
        key: &'a BucketKey,
    ) -> rusqlite::Result<bool> {
        if !key.metric_id.starts_with("dae.") {
            return Ok(true);
        }
        // The persisted series dictionary is the budget across restarts and
        // rotating subscriptions. Existing series continue at the cap.
        let series = match self.seen_by_node.entry(key.node_id.as_str()) {
            std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::hash_map::Entry::Vacant(entry) => {
                let mut stmt = tx.prepare_cached(
                    "SELECT metric_id, labels_json FROM metric_series
                     WHERE node_id = ?1 AND metric_id >= 'dae.' AND metric_id < 'dae/'
                     ORDER BY metric_id, labels_json LIMIT ?2",
                )?;
                let rows = stmt.query_map(params![key.node_id, MAX_SERIES_PER_NODE], |row| {
                    Ok((row.get(0)?, row.get(1)?))
                })?;
                entry.insert(rows.collect::<Result<_, _>>()?)
            }
        };
        let identity = (key.metric_id.clone(), key.labels_json.clone());
        if series.contains(&identity) {
            return Ok(true);
        }
        if series.len() >= MAX_SERIES_PER_NODE {
            return Ok(false);
        }
        series.insert(identity);
        Ok(true)
    }
}

pub(crate) fn write(tx: &Transaction<'_>, events: &[SelectionEvent]) -> rusqlite::Result<()> {
    if events.is_empty() {
        return Ok(());
    }
    let mut stmt = tx.prepare_cached(
        "INSERT OR IGNORE INTO dae_selection_events
           (node_id, observed_at_ms, group_id, protocol, group_name,
            from_node_id, to_node_id, from_node_name, to_node_name)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
    )?;
    let mut changed_nodes = HashSet::new();
    for (node, event) in events {
        let changed = stmt.execute(params![
            node,
            event.observed_at_ms,
            event.group_id,
            event.protocol,
            event.group_name,
            event.from_node_id,
            event.to_node_id,
            event.from_node_name,
            event.to_node_name,
        ])?;
        if changed > 0 {
            changed_nodes.insert(node.as_str());
        }
    }
    let mut trim = tx.prepare_cached(
        "DELETE FROM dae_selection_events
         WHERE node_id = ?1 AND (observed_at_ms, group_id, protocol) <=
           (SELECT observed_at_ms, group_id, protocol
            FROM dae_selection_events WHERE node_id = ?1
            ORDER BY observed_at_ms DESC, group_id DESC, protocol DESC LIMIT 1 OFFSET ?2)",
    )?;
    for node in changed_nodes {
        trim.execute(params![node, MAX_STORED_EVENTS_PER_NODE])?;
    }
    Ok(())
}

pub(crate) fn cleanup(tx: &Transaction<'_>, now_ms: i64, limit: i64) -> rusqlite::Result<usize> {
    tx.execute(
        "DELETE FROM dae_selection_events
         WHERE (node_id, observed_at_ms, group_id, protocol) IN (
             SELECT node_id, observed_at_ms, group_id, protocol FROM dae_selection_events
             WHERE observed_at_ms < ?1 ORDER BY observed_at_ms LIMIT ?2
         )",
        params![now_ms.saturating_sub(RETENTION_MS), limit],
    )
}

pub(crate) fn query(
    conn: &Connection,
    node: &str,
    start_ms: i64,
    end_ms: i64,
) -> rusqlite::Result<SelectionHistory> {
    let mut stmt = conn.prepare_cached(
        "SELECT observed_at_ms, group_id, protocol, group_name,
                from_node_id, to_node_id, from_node_name, to_node_name
         FROM dae_selection_events
         WHERE node_id = ?1 AND observed_at_ms >= ?2 AND observed_at_ms < ?3
         ORDER BY observed_at_ms DESC, group_id DESC, protocol DESC LIMIT ?4",
    )?;
    let rows = stmt.query_map(params![node, start_ms, end_ms, MAX_EVENTS + 1], |row| {
        Ok(SelectionChange {
            observed_at_ms: row.get(0)?,
            group_id: row.get(1)?,
            protocol: row.get(2)?,
            group_name: row.get(3)?,
            from_node_id: row.get(4)?,
            to_node_id: row.get(5)?,
            from_node_name: row.get(6)?,
            to_node_name: row.get(7)?,
        })
    })?;
    let mut events = rows.collect::<Result<Vec<_>, _>>()?;
    let truncated = events.len() > MAX_EVENTS;
    events.truncate(MAX_EVENTS);
    Ok(SelectionHistory { events, truncated })
}

#[cfg(test)]
mod tests {
    use super::*;
    use pilotd_proto::v1::StateValue;

    fn event(timestamp: i64, protocol: &str) -> SelectionChange {
        SelectionChange {
            observed_at_ms: timestamp,
            group_id: "g_test".into(),
            group_name: "test".into(),
            protocol: protocol.into(),
            from_node_id: "n_one".into(),
            to_node_id: "n_two".into(),
            from_node_name: Some("节点一".into()),
            to_node_name: None,
        }
    }

    #[test]
    fn selection_payload_must_match_the_allowlisted_fields_and_sample_clock() {
        let value = event(42, "udp");
        let mut sample = MetricSample {
            kind: MetricKind::State as i32,
            unit: MetricUnit::State as i32,
            metric_id: pilotd_proto::dae_history::SELECTION_CHANGE.into(),
            quality: DataQuality::Ok as i32,
            value: Some(Value::StateValue(StateValue {
                current_state: serde_json::to_string(&value).unwrap(),
                restart_count: 0,
                state_since_ms: 42,
            })),
            collected_at_ms: 42,
            ..Default::default()
        };
        assert_eq!(parse_event(&sample), Some(value.clone()));
        sample.collected_at_ms += 1;
        assert!(parse_event(&sample).is_none());
        sample.collected_at_ms = 42;
        let Some(Value::StateValue(state)) = &mut sample.value else {
            panic!("test must start with a state value");
        };
        state.current_state = serde_json::to_string(&SelectionChange {
            from_node_name: Some("scheme://private".into()),
            ..value
        })
        .unwrap();
        assert!(parse_event(&sample).is_none());
    }

    #[test]
    fn selection_history_preserves_individual_events_and_deduplicates_replays() {
        let mut db = Connection::open_in_memory().unwrap();
        db.execute_batch(include_str!("../../migrations/0010_dae_selections.sql"))
            .unwrap();
        let items = [
            ("router".into(), event(30_001, "tcp")),
            ("router".into(), event(30_001, "udp")),
            ("router".into(), event(30_002, "tcp")),
            ("other".into(), event(30_002, "tcp")),
        ];
        let tx = db.transaction().unwrap();
        write(&tx, &items).unwrap();
        write(&tx, &items).unwrap();
        tx.commit().unwrap();

        let result = query(&db, "router", 30_001, 30_010).unwrap();
        assert_eq!(
            result.events,
            [items[2].1.clone(), items[1].1.clone(), items[0].1.clone()]
        );
        assert!(!result.truncated);

        let tx = db.transaction().unwrap();
        assert_eq!(cleanup(&tx, RETENTION_MS + 30_002, 1).unwrap(), 1);
        assert_eq!(cleanup(&tx, RETENTION_MS + 30_002, 1).unwrap(), 1);
        assert_eq!(cleanup(&tx, RETENTION_MS + 30_002, 1).unwrap(), 0);
        tx.commit().unwrap();
        assert_eq!(
            query(&db, "router", 0, 40_000).unwrap().events,
            [items[2].1.clone()]
        );
        assert_eq!(
            query(&db, "other", 0, 40_000).unwrap().events,
            [items[3].1.clone()]
        );
    }
}
