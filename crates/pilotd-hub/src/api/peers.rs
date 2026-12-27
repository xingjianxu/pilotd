use std::collections::BTreeMap;

use super::dto::{LanPeerPointDto, LanPeerRowDto, LanPeersDto};
use super::{
    json_error, now_ms, require_session, AxumPath, HeaderMap, IntoResponse, Json, Query, Response,
    State, StatusCode, WebState,
};
use crate::storage::{
    peers::{balance, rate, DAY, HOUR, MINUTE},
    HubDb, StorageError,
};
use rusqlite::params;
use serde::Deserialize;

#[derive(Default, Deserialize)]
#[serde(default)]
pub(super) struct Filter {
    scope: String,
    ip: String,
    mac: String,
    peer: String,
    via: Option<String>,
    search: String,
    days: u32,
    offset: usize,
    sort: String,
    asc: bool,
}

pub(super) async fn live(
    State(state): State<WebState>,
    headers: HeaderMap,
    AxumPath(node): AxumPath<String>,
    Query(mut q): Query<Filter>,
) -> Response {
    q.days = 0;
    respond(state, headers, node, q).await
}
pub(super) async fn history(
    State(state): State<WebState>,
    headers: HeaderMap,
    AxumPath(node): AxumPath<String>,
    Query(mut q): Query<Filter>,
) -> Response {
    if q.days == 0 {
        q.days = 1
    }
    respond(state, headers, node, q).await
}

async fn respond(state: WebState, headers: HeaderMap, node: String, q: Filter) -> Response {
    if let Err(resp) = require_session(&state, &headers) {
        return resp;
    }
    if !matches!(q.days, 0 | 1 | 7 | 30)
        || (q.via.is_some() && (q.days != 0 || q.ip.is_empty()))
        || (q.ip.is_empty() && (!q.peer.is_empty() || !q.scope.is_empty() || !q.mac.is_empty()))
        || (!q.ip.is_empty()
            && (q.scope.is_empty()
                || q.mac.is_empty()
                || q.ip.parse::<std::net::IpAddr>().is_err()))
    {
        return json_error(StatusCode::BAD_REQUEST, "invalid LAN peer selection");
    }
    let offline = state.nodes.get(&node).is_none_or(|n| !n.online);
    match tokio::task::spawn_blocking(move || query(&state.db, &node, &q, now_ms(), offline)).await
    {
        Ok(Ok(res)) => Json(res).into_response(),
        _ => json_error(StatusCode::INTERNAL_SERVER_ERROR, "无法读取终端对端流量"),
    }
}

#[derive(Default)]
struct Tick {
    duration: u64,
    partial: bool,
    missing: i64,
    up: u64,
    down: u64,
}
#[derive(Default)]
struct Entry {
    row: LanPeerRowDto,
    current: (u64, u64),
}
#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum Group {
    Device,
    Interface(String),
    Peer(String),
}
type Key = (String, String, String, Group);
#[derive(Default)]
struct Report {
    clocks: BTreeMap<String, BTreeMap<i64, Tick>>,
    rows: BTreeMap<Key, Entry>,
    partial: bool,
    found_pair: bool,
}

impl Report {
    fn add(&mut self, q: &Filter, mut r: LanPeerRowDto) {
        if !q.ip.is_empty() && (q.scope != r.scope || q.ip != r.ip || q.mac != r.mac) {
            return;
        }
        if !q.peer.is_empty() {
            if r.peer == q.peer {
                if let Some(t) = self
                    .clocks
                    .get_mut(&r.scope)
                    .and_then(|c| c.get_mut(&r.last_ms))
                {
                    self.found_pair = true;
                    t.up += r.upload;
                    t.down += r.download;
                }
            }
            return;
        }
        if q.ip.is_empty() {
            r.peer.clear();
            self.record(Group::Device, r);
        } else if r.peer.contains(&q.search) {
            self.record(Group::Peer(r.peer.clone()), r);
        }
    }

    fn record(&mut self, group: Group, r: LanPeerRowDto) {
        let key = (r.scope.clone(), r.ip.clone(), r.mac.clone(), group);
        let e = self.rows.entry(key).or_default();
        if r.last_ms > e.row.last_ms {
            e.current = (0, 0);
            e.row.last_ms = r.last_ms;
            e.row.hostname = r.hostname;
            e.row.scope = r.scope;
            e.row.ip = r.ip;
            e.row.mac = r.mac;
            e.row.peer = r.peer;
        }
        if r.last_ms == e.row.last_ms {
            e.current.0 += r.upload;
            e.current.1 += r.download;
        }
        e.row.upload += r.upload;
        e.row.download += r.download;
        e.row.merged += r.merged;
    }

    fn finish(self, q: &Filter, now: i64, offline: bool, step: i64) -> LanPeersDto {
        let mut res = LanPeersDto {
            partial: self.partial,
            offline,
            ..Default::default()
        };
        let mut clocks = BTreeMap::new();
        for (scope, series) in &self.clocks {
            let mut sum = 0;
            let mut previous = 0;
            for (&ts, t) in series {
                let broken = t.missing != 0 || t.duration == 0;
                let gap = previous > 0
                    && ts - previous
                        > if step > 0 {
                            step
                        } else {
                            t.duration as i64 + 500
                        };
                res.partial |= broken
                    || gap
                    || t.partial
                    || (step > 0 && ts + step <= now && t.duration + 500 < step as u64);
                if !q.peer.is_empty() && self.found_pair {
                    if gap {
                        res.points.push(LanPeerPointDto {
                            ts: previous + 1,
                            up_bps: None,
                            down_bps: None,
                        });
                    }
                    let available = !broken && (!t.partial || t.up + t.down > 0);
                    res.points.push(LanPeerPointDto {
                        ts,
                        up_bps: available.then(|| rate(t.up, t.duration)),
                        down_bps: available.then(|| rate(t.down, t.duration)),
                    });
                }
                sum += t.duration;
                previous = ts;
            }
            if let Some((&ts, t)) = series.last_key_value() {
                res.last_ms = res.last_ms.max(ts);
                clocks.insert(scope, (ts, t, sum));
            }
        }
        for ((_, _, _, group), mut e) in self.rows {
            let row = &mut e.row;
            if let Some(&(ts, t, total)) = clocks.get(&row.scope) {
                if step > 0 && total > 0 {
                    row.up_bps = Some(rate(row.upload, total));
                    row.down_bps = Some(rate(row.download, total));
                } else if step == 0
                    && !offline
                    && t.duration > 0
                    && t.missing == 0
                    && now - ts <= (3 * t.duration as i64).max(20_000)
                    && (ts == row.last_ms || !t.partial)
                {
                    let (up, down) = if row.last_ms == ts { e.current } else { (0, 0) };
                    row.up_bps = Some(rate(up, t.duration));
                    row.down_bps = Some(rate(down, t.duration));
                } else {
                    res.partial = true
                }
            }
            match group {
                Group::Device if !q.ip.is_empty() => res.device = Some(e.row),
                Group::Interface(name) => {
                    e.row.via = name;
                    res.interfaces.push(e.row);
                }
                _ => res.rows.push(e.row),
            }
        }
        let order = |r: &LanPeerRowDto| match q.sort.as_str() {
            "upload" => r.upload as f64,
            "download" => r.download as f64,
            "up_bps" => r.up_bps.unwrap_or(-1.0),
            "down_bps" => r.down_bps.unwrap_or(-1.0),
            _ => r.upload as f64 + r.download as f64,
        };
        res.rows.sort_by(|a, b| {
            if q.asc {
                order(a).total_cmp(&order(b))
            } else {
                order(b).total_cmp(&order(a))
            }
        });
        res.total = res.rows.len();
        res.rows = res.rows.into_iter().skip(q.offset).take(50).collect();
        res
    }
}

fn query(
    db: &HubDb,
    node: &str,
    q: &Filter,
    now: i64,
    offline: bool,
) -> Result<LanPeersDto, StorageError> {
    let mut report = Report::default();
    if q.days == 0 {
        let (windows, truncated) = db
            .peers
            .lock()
            .map_err(|_| StorageError::LockPoisoned)?
            .snapshot(node, now);
        report.partial = truncated;
        for w in windows {
            if !q.scope.is_empty() && q.scope != w.scope {
                continue;
            }
            let t = report
                .clocks
                .entry(w.scope.clone())
                .or_default()
                .entry(w.collected_at_ms)
                .or_default();
            t.missing += balance(&w);
            t.partial |= w.partial;
            if w.part == 0 {
                t.duration += w.duration_ms;
            }
            for r in &w.rows {
                if !q.ip.is_empty() && (q.ip != r.ip || q.mac != r.mac) {
                    continue;
                }
                let mut row = LanPeerRowDto {
                    scope: w.scope.clone(),
                    ip: r.ip.clone(),
                    mac: r.mac.clone(),
                    hostname: r.hostname.clone(),
                    peer: r.peer.clone(),
                    upload: r.upload,
                    download: r.download,
                    last_ms: w.collected_at_ms,
                    ..Default::default()
                };
                if !q.ip.is_empty() {
                    if q.peer.is_empty() {
                        let mut device = row.clone();
                        device.peer.clear();
                        report.record(Group::Device, device);
                    }
                    let mut remaining = (r.upload, r.download);
                    let mut selected = (0, 0);
                    for path in &r.paths {
                        remaining.0 = remaining.0.saturating_sub(path.upload);
                        remaining.1 = remaining.1.saturating_sub(path.download);
                    }
                    for (iface, up, down) in r
                        .paths
                        .iter()
                        .map(|p| (p.iface.as_str(), p.upload, p.download))
                        .chain(std::iter::once(("", remaining.0, remaining.1)))
                    {
                        if up == 0 && down == 0 {
                            continue;
                        }
                        if q.peer.is_empty() {
                            report.record(
                                Group::Interface(iface.to_owned()),
                                LanPeerRowDto {
                                    peer: String::new(),
                                    upload: up,
                                    download: down,
                                    ..row.clone()
                                },
                            );
                        }
                        if q.via.as_deref() == Some(iface) {
                            selected.0 += up;
                            selected.1 += down;
                        }
                    }
                    if q.via.is_some() {
                        if selected == (0, 0) {
                            continue;
                        }
                        (row.upload, row.download) = selected;
                    }
                }
                report.add(q, row);
            }
        }
        return Ok(report.finish(q, now, offline, 0));
    }
    let step = if q.days == 1 { MINUTE } else { HOUR };
    let start = (now - 1).div_euclid(step) * step + step - q.days as i64 * DAY;
    db.with_read_conn(|conn| {
        let tx = conn.unchecked_transaction()?;
        read_history(&tx, &mut report, q, node, step, start, now)?;
        tx.commit()
    })?;
    Ok(report.finish(q, now, offline, step))
}

fn read_history(
    tx: &rusqlite::Transaction<'_>,
    report: &mut Report,
    q: &Filter,
    node: &str,
    step: i64,
    start: i64,
    now: i64,
) -> rusqlite::Result<()> {
    let mut coverage = tx.prepare_cached(
        "SELECT scope,ts,duration,partial,missing FROM lan_peer_coverage
         WHERE node=? AND step=? AND ts>=? AND ts<? AND (?='' OR scope=?)",
    )?;
    let mut rows = coverage.query(params![node, step, start, now, q.scope, q.scope])?;
    while let Some(r) = rows.next()? {
        report.clocks.entry(r.get(0)?).or_default().insert(
            r.get(1)?,
            Tick {
                duration: r.get(2)?,
                partial: r.get(3)?,
                missing: r.get(4)?,
                ..Default::default()
            },
        );
    }

    // The single MAX aggregate selects the hostname from the newest contributing bucket.
    // Keep the client filter indexable when drilling into one terminal.
    let conditions = if q.ip.is_empty() {
        ""
    } else {
        " AND scope=?5 AND ip=?6 AND mac=?7"
    };
    let sql = if q.peer.is_empty() {
        format!("SELECT k.scope,k.ip,k.mac,k.peer,b.hostname,MAX(b.last_ms),SUM(up),SUM(down),SUM(merged)
            FROM lan_peer_keys k JOIN lan_peer_buckets b ON b.pair=k.id
            WHERE k.node=?1 AND step=?2 AND ts>=?3 AND ts<?4{conditions} GROUP BY k.id")
    } else {
        "SELECT k.scope,k.ip,k.mac,k.peer,b.hostname,b.ts,up,down,merged
         FROM lan_peer_keys k JOIN lan_peer_buckets b ON b.pair=k.id
         WHERE k.node=?1 AND step=?2 AND ts>=?3 AND ts<?4
         AND scope=?5 AND ip=?6 AND mac=?7 AND peer=?8"
            .into()
    };
    let mut stmt = tx.prepare_cached(&sql)?;
    let mut rows = if q.ip.is_empty() {
        stmt.query(params![node, step, start, now])?
    } else if q.peer.is_empty() {
        stmt.query(params![node, step, start, now, q.scope, q.ip, q.mac])?
    } else {
        stmt.query(params![
            node, step, start, now, q.scope, q.ip, q.mac, q.peer
        ])?
    };
    while let Some(r) = rows.next()? {
        report.add(
            q,
            LanPeerRowDto {
                scope: r.get(0)?,
                ip: r.get(1)?,
                mac: r.get(2)?,
                peer: r.get(3)?,
                hostname: r.get(4)?,
                last_ms: r.get(5)?,
                upload: r.get(6)?,
                download: r.get(7)?,
                merged: r.get(8)?,
                ..Default::default()
            },
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::peers::{cleanup, write, Window};
    use pilotd_proto::v1::{LanPeerDelta, LanPeerWindow};
    use std::sync::Arc;
    const BOUNDARY: i64 = 500_000 * HOUR;
    fn scan(at: i64, part: u32, parts: u32, rows: Vec<LanPeerDelta>) -> Window {
        (
            "router".into(),
            Arc::new(LanPeerWindow {
                scope: "lan".into(),
                collected_at_ms: at,
                duration_ms: 5000,
                part,
                parts,
                rows,
                partial: false,
            }),
        )
    }
    fn pair(peer: &str, up: u64, down: u64) -> LanPeerDelta {
        LanPeerDelta {
            ip: "10.0.0.2".into(),
            mac: "aa:bb:cc:dd:ee:ff".into(),
            hostname: "one".into(),
            peer: peer.into(),
            upload: up,
            download: down,
            paths: vec![],
        }
    }
    #[test]
    fn interface_filter_preserves_totals_unknown_and_direction() {
        let dir = tempfile::tempdir().unwrap();
        let db = HubDb::open(&dir.path().join("paths.db"), "NORMAL").unwrap();
        let mut row = pair("192.0.2.1", 100, 200);
        row.paths.push(pilotd_proto::v1::LanPathDelta {
            iface: "wan0".into(),
            upload: 75,
            download: 0,
        });
        row.paths.push(pilotd_proto::v1::LanPathDelta {
            iface: "wan1".into(),
            upload: 0,
            download: 200,
        });
        let mut filter = Filter {
            scope: "lan".into(),
            ip: row.ip.clone(),
            mac: row.mac.clone(),
            via: Some("wan0".into()),
            ..Default::default()
        };
        let now = BOUNDARY;
        let w = scan(now, 0, 1, vec![row.clone(), pair("192.0.2.2", 10, 0)]);
        assert!(crate::storage::peers::valid(&w.1));
        db.peers.lock().unwrap().publish(&[w], now);
        let report = query(&db, "router", &filter, now, false).unwrap();
        assert_eq!(report.device.unwrap().up_bps, Some(22.));
        assert_eq!(report.interfaces.len(), 3);
        assert_eq!(report.total, 1);
        assert_eq!(report.rows[0].up_bps, Some(15.));
        assert_eq!(report.rows[0].down_bps, Some(0.));
        filter.peer = row.peer.clone();
        filter.via = Some(String::new());
        let report = query(&db, "router", &filter, now, false).unwrap();
        assert_eq!(report.points[0].up_bps, Some(5.));
        row.paths[0].upload = 101;
        assert!(!crate::storage::peers::valid(&scan(now, 0, 1, vec![row]).1));
    }

    #[test]
    fn multipart_conservation_idle_gaps_and_cleanup() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.db");
        let db = HubDb::open(&path, "NORMAL").unwrap();
        let now = BOUNDARY + 2000;
        let windows = vec![
            scan(now, 0, 2, vec![pair("192.0.2.1", 1001, 3000)]),
            scan(now, 1, 2, vec![pair("192.0.2.2", 999, 0)]),
        ];
        db.with_conn(|c| {
            let tx = c.unchecked_transaction()?;
            write(&tx, &windows)?;
            tx.commit()
        })
        .unwrap();
        db.peers.lock().unwrap().publish(&windows, now);
        for days in [0, 1, 7, 30] {
            let mut filter = Filter {
                days,
                ..Default::default()
            };
            let res = query(&db, "router", &filter, now, false).unwrap();
            assert_eq!(res.total, 1);
            let r = &res.rows[0];
            assert_eq!((r.upload, r.download), (2000, 3000));
            assert_eq!((r.up_bps, r.down_bps), (Some(400.), Some(600.)));
            assert!(query(&db, "other", &filter, now, false)
                .unwrap()
                .rows
                .is_empty());
            filter.scope = r.scope.clone();
            filter.ip = r.ip.clone();
            filter.mac = r.mac.clone();
            assert_eq!(query(&db, "router", &filter, now, false).unwrap().total, 2);
            filter.peer = "192.0.2.1".into();
            let pts = query(&db, "router", &filter, now, false).unwrap().points;
            assert_eq!(pts.len(), if days == 0 { 1 } else { 2 });
            assert_eq!(pts[0].down_bps, Some(600.));
        }
        let filter = Filter::default();
        db.peers
            .lock()
            .unwrap()
            .publish(&[scan(now + 5000, 0, 1, vec![])], now + 5000);
        assert_eq!(
            query(&db, "router", &filter, now + 5000, false)
                .unwrap()
                .rows[0]
                .up_bps,
            Some(0.)
        );
        db.peers
            .lock()
            .unwrap()
            .publish(&[scan(now + 15000, 0, 2, vec![])], now + 15000);
        let broken = query(&db, "router", &filter, now + 15000, false).unwrap();
        assert!(broken.partial && broken.rows[0].up_bps.is_none());
        drop(db);
        let db = HubDb::open(&path, "NORMAL").unwrap();
        assert_eq!(
            query(
                &db,
                "router",
                &Filter {
                    days: 1,
                    ..Default::default()
                },
                now,
                true
            )
            .unwrap()
            .rows[0]
                .upload,
            2000
        );
        db.with_conn(|c| {
            let tx = c.unchecked_transaction()?;
            cleanup(&tx, now + DAY + MINUTE, 100)?;
            let count = |sql: &str| tx.query_row(sql, [], |r| r.get::<_, u32>(0));
            assert_eq!(
                count("SELECT count(*) FROM lan_peer_buckets WHERE step=60000")?,
                0
            );
            assert_eq!(
                count("SELECT count(*) FROM lan_peer_buckets WHERE step=3600000")?,
                4
            );
            cleanup(&tx, now + 30 * DAY + HOUR, 100)?;
            assert_eq!(count("SELECT count(*) FROM lan_peer_keys")?, 0);
            assert_eq!(count("SELECT count(*) FROM lan_peer_coverage")?, 0);
            tx.commit()
        })
        .unwrap();
    }
}
