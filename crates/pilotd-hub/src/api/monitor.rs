use super::{dto::MonitorSeriesDto, dto::MonitorWindowDto, require_session, WebState};
use crate::realtime::RealtimeStore;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use std::collections::BTreeMap;

const MAX_TICKS: usize = 180;
const MAX_SERIES: usize = 192;

pub(super) async fn query(
    State(state): State<WebState>,
    headers: HeaderMap,
    Path((node, monitor)): Path<(String, String)>,
) -> Response {
    if let Err(resp) = require_session(&state, &headers) {
        return resp;
    }
    let matches: fn(&str) -> bool = match monitor.as_str() {
        "disk-io" => |id| id.starts_with("sys.disk_io."),
        "psi" => |id| id.starts_with("sys.psi."),
        "hardware" => |id| id == "sys.temp.millicelsius" || id.starts_with("sys.hwmon."),
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    Json(window(&state.realtime, &node, matches)).into_response()
}

#[derive(serde::Deserialize)]
pub(super) struct Range {
    start_ms: i64,
    end_ms: i64,
}

// Only enumerate the series dictionary and probe its covering indexes. Fetch
// actual buckets via /history with the exact labels of the selected device.
pub(super) async fn catalog(
    State(state): State<WebState>,
    headers: HeaderMap,
    Path((node, monitor)): Path<(String, String)>,
    Query(range): Query<Range>,
) -> Response {
    if let Err(resp) = require_session(&state, &headers) {
        return resp;
    }
    let (metrics, limit): (&[&str], usize) = match monitor.as_str() {
        "dae" => (
            &[
                pilotd_proto::dae_history::NODE_AVAILABILITY,
                pilotd_proto::dae_history::NODE_LATENCY,
                pilotd_proto::dae_history::OUTBOUND_UPLOAD,
                pilotd_proto::dae_history::OUTBOUND_DOWNLOAD,
            ],
            crate::storage::dae::MAX_SERIES_PER_NODE,
        ),
        "disk-io" => (&["sys.disk_io.in_flight"], MAX_SERIES),
        "hardware" => (
            &[
                "sys.temp.millicelsius",
                "sys.hwmon.fan_rpm",
                "sys.hwmon.alarm",
                "sys.hwmon.temp_limit_millicelsius",
                "sys.hwmon.fan_limit_rpm",
            ],
            MAX_SERIES,
        ),
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    if range.start_ms >= range.end_ms
        || range.end_ms.saturating_sub(range.start_ms) > super::MAX_HISTORY_SPAN_MS
    {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let result = state.db.with_read_conn(|conn| {
        let mut stmt = conn.prepare_cached(
            "SELECT metric_id, labels_json FROM metric_series s
             WHERE node_id = ?1 AND metric_id IN (SELECT value FROM json_each(?2))
               AND (EXISTS (SELECT 1 FROM metrics_10s WHERE series_id = s.series_id AND bucket_start_ms >= ?3 AND bucket_start_ms < ?4)
                 OR EXISTS (SELECT 1 FROM metrics_5m WHERE series_id = s.series_id AND bucket_start_ms >= ?3 AND bucket_start_ms < ?4)
                 OR EXISTS (SELECT 1 FROM metrics_1h WHERE series_id = s.series_id AND bucket_start_ms >= ?3 AND bucket_start_ms < ?4))
             ORDER BY s.series_id DESC LIMIT ?5")?;
        let rows = stmt.query_map(rusqlite::params![node, serde_json::json!(metrics).to_string(), range.start_ms, range.end_ms, limit + 1], |row| {
            Ok(MonitorSeriesDto { metric_id: row.get(0)?, labels_json: row.get(1)?, values: Vec::new() })
        })?;
        let series = rows.collect::<Result<Vec<_>, _>>()?;
        // The persistent dictionary can be full even for a short history window.
        let full = monitor == "dae" && conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM metric_series WHERE node_id = ?1
             AND metric_id >= 'dae.' AND metric_id < 'dae/' LIMIT 1 OFFSET ?2)",
            rusqlite::params![node, limit - 1], |row| row.get::<_, bool>(0),
        )?;
        Ok::<_, rusqlite::Error>((series, full))
    });
    let Ok((mut series, full)) = result else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let truncated = full || series.len() > limit;
    series.truncate(limit);
    Json(MonitorWindowDto {
        timestamps_ms: vec![],
        intervals_ms: vec![],
        series,
        truncated,
        provisional: false,
        server_time_ms: super::now_ms(),
    })
    .into_response()
}

// Use the sys memory gauge as a clock even when a device vanishes. Merge in
// independently staged timestamps so a split batch cannot lose its last point.
fn window(rt: &RealtimeStore, node: &str, matches: fn(&str) -> bool) -> MonitorWindowDto {
    let mut ticks = BTreeMap::new();
    for p in rt.series_points(node, "sys.mem.total_bytes", "{}") {
        ticks.insert(p.collected_at_ms, p.interval_ms);
    }
    let mut keys: Vec<_> = rt
        .latest_for_node(node)
        .into_iter()
        .filter(|((id, _), _)| matches(id))
        .collect();
    keys.sort_by_key(|(_, p)| std::cmp::Reverse(p.collected_at_ms));
    let truncated = keys.len() > MAX_SERIES;
    keys.truncate(MAX_SERIES);
    let mut rows = Vec::new();
    for ((id, labels), _) in keys {
        let mut points = rt.series_points(node, &id, &labels);
        points.drain(..points.len().saturating_sub(MAX_TICKS));
        for p in &points {
            ticks.entry(p.collected_at_ms).or_insert(p.interval_ms);
        }
        rows.push((id, labels, points));
    }
    let (timestamps_ms, intervals_ms): (Vec<_>, Vec<_>) = ticks
        .iter()
        .skip(ticks.len().saturating_sub(MAX_TICKS))
        .unzip();
    let mut series = Vec::new();
    let mut provisional = false;
    for (metric_id, labels_json, points) in rows {
        let mut values = vec![None; timestamps_ms.len()];
        let mut observed = false;
        for p in points {
            if let Ok(i) = timestamps_ms.binary_search(&p.collected_at_ms) {
                observed = true;
                provisional |= p.provisional;
                values[i] = p.value;
            }
        }
        if observed {
            series.push(MonitorSeriesDto {
                metric_id,
                labels_json,
                values,
            });
        }
    }
    MonitorWindowDto {
        timestamps_ms,
        intervals_ms,
        series,
        truncated,
        provisional,
        server_time_ms: super::now_ms(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pilotd_proto::v1::{metric_sample::Value, MetricSample};

    #[test]
    fn bounds_the_window_and_keeps_missing_readings_distinct_from_zero() {
        let rt = RealtimeStore::default();
        let samples: Vec<_> = (0..=MAX_TICKS)
            .map(|i| MetricSample {
                collected_at_ms: i as i64 * 1000,
                metric_id: "sys.disk_io.read_await_ms".into(),
                ..Default::default()
            })
            .collect();
        rt.stage_samples("a", &samples, 1, 180_000);
        let result = window(&rt, "a", |_| true);
        assert_eq!(result.timestamps_ms.len(), MAX_TICKS);
        assert_eq!(result.timestamps_ms[0], 1000);
        assert_eq!(result.series[0].values, vec![None; MAX_TICKS]);
    }

    #[test]
    fn isolates_nodes_and_keeps_zero_gaps_and_rollback() {
        let rt = RealtimeStore::default();
        let sample = |ts, id: &str| MetricSample {
            collected_at_ms: ts,
            covered_duration_ms: Some(1000),
            metric_id: id.into(),
            value: Some(Value::GaugeValue(0.0)),
            ..Default::default()
        };
        let clock = "sys.mem.total_bytes";
        let id = "sys.disk_io.in_flight";
        rt.stage_samples("a", &[sample(1000, id), sample(2000, clock)], 1, 3000);
        rt.mark_committed(&[1], &["a".into()]);
        rt.stage_samples("b", &[sample(2000, id)], 2, 3000);
        rt.stage_samples("a", &[sample(3000, id)], 3, 3000);
        let read = || window(&rt, "a", |id| id.starts_with("sys.disk_io."));
        assert_eq!(read().series[0].values, [Some(0.0), None, Some(0.0)]);
        assert!(read().provisional);
        rt.rollback_staged(&[3], &["a".into()], "test");
        assert_eq!(read().series[0].values, [Some(0.0), None]);
        assert!(!read().provisional);
    }
}
