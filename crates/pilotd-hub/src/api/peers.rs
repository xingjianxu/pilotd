use std::collections::{BTreeMap, BTreeSet};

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

// dnsmasq can prefix an Ethernet address with its hardware type.
fn device_mac(raw: &str) -> Option<&str> {
    let mac = raw.strip_prefix("01-").unwrap_or(raw);
    (mac.len() == 17
        && mac.bytes().enumerate().all(|(i, b)| {
            if i % 3 == 2 {
                b == b':'
            } else {
                b.is_ascii_hexdigit()
            }
        })
        && mac != "00:00:00:00:00:00"
        && !mac.eq_ignore_ascii_case("ff:ff:ff:ff:ff:ff"))
    .then_some(mac)
}

impl Filter {
    fn selected(&self) -> bool {
        !self.mac.is_empty()
    }

    fn valid(&self) -> bool {
        if !matches!(self.days, 0 | 1 | 7 | 30)
            || (self.via.is_some() && (self.days != 0 || !self.selected()))
        {
            return false;
        }
        if !self.selected() {
            return self.scope.is_empty() && self.ip.is_empty() && self.peer.is_empty();
        }
        if self.ip.is_empty() {
            return self.scope.is_empty() && device_mac(&self.mac).is_some();
        }
        !self.scope.is_empty()
            && self.ip.parse::<std::net::IpAddr>().is_ok()
            && (self.mac == "unknown" || device_mac(&self.mac).is_some())
    }

    // An explicit scope + IP remains an exact address query for older clients.
    fn matches(&self, ip: &str, mac: &str) -> bool {
        !self.selected()
            || ((self.ip.is_empty() || self.ip == ip) && mac.eq_ignore_ascii_case(&self.mac))
    }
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

async fn respond(state: WebState, headers: HeaderMap, node: String, mut q: Filter) -> Response {
    if let Err(resp) = require_session(&state, &headers) {
        return resp;
    }
    if !q.valid() {
        return json_error(StatusCode::BAD_REQUEST, "invalid LAN peer selection");
    }
    if q.selected() {
        q.mac = device_mac(&q.mac).unwrap_or("unknown").to_ascii_lowercase();
    }
    let offline = state.nodes.get(&node).is_none_or(|n| !n.online);
    match tokio::task::spawn_blocking(move || query(&state.db, &node, &q, now_ms(), offline)).await
    {
        Ok(Ok(res)) => Json(res).into_response(),
        _ => json_error(StatusCode::INTERNAL_SERVER_ERROR, "无法读取终端对端流量"),
    }
}

#[derive(Clone, Copy, Default)]
struct Tick {
    duration: u64,
    partial: bool,
    missing: i64,
    up: u64,
    down: u64,
}
type Series = BTreeMap<i64, Tick>;
type Clocks = BTreeMap<String, Series>;

#[derive(Default)]
struct Entry {
    row: LanPeerRowDto,
    current: (u64, u64),
    ips: BTreeSet<String>,
    scopes: BTreeSet<String>,
}
#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum Group {
    Mac(String),
    Address(String, String),
    Interface(String),
    Peer(String),
}
#[derive(Default)]
struct Report {
    clocks: Clocks,
    rows: BTreeMap<Group, Entry>,
    selected_scopes: BTreeSet<String>,
    partial: bool,
    found_pair: bool,
}

// All LAN interfaces in a TC scan share one time interval. Fold simultaneous
// samples only after accounting for missing parts on each individual interface.
fn combined_clock(clocks: &Clocks, scopes: &BTreeSet<String>) -> Series {
    let mut series = Series::new();
    for source in scopes.iter().filter_map(|scope| clocks.get(scope)) {
        for (&ts, t) in source {
            let tick = series.entry(ts).or_default();
            tick.duration = tick.duration.max(t.duration);
            tick.partial |= t.partial;
            if t.missing != 0 || t.duration == 0 {
                tick.missing = 1;
            }
            tick.up += t.up;
            tick.down += t.down;
        }
    }
    series
}

fn summarize(
    series: &Series,
    step: i64,
    trend: bool,
    now: i64,
    res: &mut LanPeersDto,
) -> (i64, Tick, u64) {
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
        if trend {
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
    res.last_ms = res.last_ms.max(previous);
    (
        previous,
        series.get(&previous).copied().unwrap_or_default(),
        sum,
    )
}

impl Report {
    fn add(&mut self, q: &Filter, r: LanPeerRowDto) {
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
        if !q.selected() {
            self.device(r);
        } else if r.peer.contains(&q.search) {
            self.record(Group::Peer(r.peer.clone()), r);
        }
    }

    fn device(&mut self, mut r: LanPeerRowDto) {
        r.peer.clear();
        let group = if r.mac == "unknown" {
            Group::Address(r.scope.clone(), r.ip.clone())
        } else {
            Group::Mac(r.mac.clone())
        };
        self.record(group, r);
    }

    fn record(&mut self, group: Group, r: LanPeerRowDto) {
        let device = matches!(group, Group::Mac(_) | Group::Address(..));
        let e = self.rows.entry(group).or_default();
        if device {
            e.ips.insert(r.ip.clone());
            e.scopes.insert(r.scope.clone());
        }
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
        // Reuse the device's clock for every peer and forwarding path, including
        // idle intervals. A trend must emit just one point per timestamp.
        let mut summaries = BTreeMap::new();
        let selected = if !self.selected_scopes.is_empty() {
            let series = combined_clock(&self.clocks, &self.selected_scopes);
            Some(summarize(&series, step, self.found_pair, now, &mut res))
        } else {
            for (scope, series) in &self.clocks {
                summaries.insert(
                    BTreeSet::from([scope.clone()]),
                    summarize(series, step, false, now, &mut res),
                );
            }
            None
        };
        for (group, mut e) in self.rows {
            let (ts, t, total) = selected.unwrap_or_else(|| {
                *summaries.entry(e.scopes.clone()).or_insert_with(|| {
                    let series = combined_clock(&self.clocks, &e.scopes);
                    summarize(&series, step, false, now, &mut res)
                })
            });
            let row = &mut e.row;
            row.ips = e.ips.into_iter().collect();
            row.scopes = e.scopes.into_iter().collect();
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
            match group {
                Group::Mac(_) | Group::Address(..) if q.selected() => res.device = Some(e.row),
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
                let mac = device_mac(&r.mac).unwrap_or("unknown");
                if !q.matches(&r.ip, mac) {
                    continue;
                }
                let mut row = LanPeerRowDto {
                    scope: w.scope.clone(),
                    ip: r.ip.clone(),
                    mac: mac.to_ascii_lowercase(),
                    hostname: r.hostname.clone(),
                    peer: r.peer.clone(),
                    upload: r.upload,
                    download: r.download,
                    last_ms: w.collected_at_ms,
                    ..Default::default()
                };
                if q.selected() {
                    report.selected_scopes.insert(w.scope.clone());
                    if q.peer.is_empty() {
                        report.device(row.clone());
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

    // Include idle buckets after a device changes LAN, even if only its previous
    // network saw the selected peer. Match the device list's coverage interval.
    const MAC_FILTER: &str = " AND k.mac COLLATE NOCASE IN (?, '01-' || ?)";
    if !q.peer.is_empty() && q.ip.is_empty() && report.clocks.len() > 1 {
        let mut scopes = tx.prepare_cached(&format!(
            "SELECT DISTINCT k.scope FROM lan_peer_keys k WHERE k.node=?{MAC_FILTER}
             AND EXISTS (SELECT 1 FROM lan_peer_buckets b WHERE b.pair=k.id
                         AND b.step=? AND b.ts>=? AND b.ts<?)"
        ))?;
        let mut rows = scopes.query(params![node, q.mac, q.mac, step, start, now])?;
        while let Some(r) = rows.next()? {
            report.selected_scopes.insert(r.get(0)?);
        }
    }

    // The single MAX aggregate selects the hostname from the newest contributing bucket.
    let mut args: Vec<&dyn rusqlite::ToSql> = vec![&node, &step, &start, &now];
    let mut sql = if q.peer.is_empty() {
        String::from("SELECT k.scope,k.ip,k.mac,k.peer,b.hostname,MAX(b.last_ms),SUM(up),SUM(down),SUM(merged)")
    } else {
        String::from("SELECT k.scope,k.ip,k.mac,k.peer,b.hostname,b.ts,up,down,merged")
    };
    sql.push_str(
        " FROM lan_peer_keys k JOIN lan_peer_buckets b ON b.pair=k.id
        WHERE k.node=? AND step=? AND ts>=? AND ts<?",
    );
    if !q.ip.is_empty() {
        sql.push_str(" AND k.scope=? AND k.ip=?");
        args.push(&q.scope);
        args.push(&q.ip);
    }
    if q.selected() && q.mac != "unknown" {
        sql.push_str(MAC_FILTER);
        args.push(&q.mac);
        args.push(&q.mac);
    }
    if q.peer.is_empty() {
        sql.push_str(" GROUP BY k.id");
    } else {
        sql.push_str(" AND k.peer=?");
        args.push(&q.peer);
    }
    let mut stmt = tx.prepare_cached(&sql)?;
    let mut rows = stmt.query(args.as_slice())?;
    while let Some(r) = rows.next()? {
        let row = LanPeerRowDto {
            scope: r.get(0)?,
            ip: r.get(1)?,
            mac: device_mac(r.get_ref(2)?.as_str()?)
                .unwrap_or("unknown")
                .to_ascii_lowercase(),
            peer: r.get(3)?,
            hostname: r.get(4)?,
            last_ms: r.get(5)?,
            upload: r.get(6)?,
            download: r.get(7)?,
            merged: r.get(8)?,
            ..Default::default()
        };
        if !q.matches(&row.ip, &row.mac) {
            continue;
        }
        if q.selected() {
            report.selected_scopes.insert(row.scope.clone());
            if q.peer.is_empty() {
                report.device(row.clone());
            }
        }
        report.add(q, row);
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
    fn mac_combines_addresses_scopes_and_peers_before_pagination() {
        let dir = tempfile::tempdir().unwrap();
        let db = HubDb::open(&dir.path().join("mac.db"), "NORMAL").unwrap();
        let now = BOUNDARY + 10_000;
        let peer = "192.0.2.1";
        let a = pair(peer, 100, 200);
        let mut b = pair(peer, 200, 100);
        b.ip = "2001:db8::2".into();
        b.mac = a.mac.to_ascii_uppercase();
        let mut c = pair("192.0.2.2", 100, 100);
        c.mac = format!("01-{}", a.mac);
        let mut guest = scan(now, 0, 1, vec![b.clone(), c]);
        Arc::make_mut(&mut guest.1).scope = "guest".into();
        let mut clients = vec![a.clone()];
        for i in 1..=50 {
            let mut other = pair(peer, 300, 300);
            other.mac = format!("02:00:00:00:00:{i:02x}");
            other.ip = format!("10.0.1.{i}");
            clients.push(other);
        }
        let mut another_node = scan(now, 0, 1, vec![a.clone()]);
        another_node.0 = "another".into();
        let windows = [
            scan(now - 5000, 0, 1, vec![a.clone()]),
            scan(now, 0, 1, clients),
            guest,
            another_node,
        ];
        db.with_conn(|conn| {
            let tx = conn.unchecked_transaction()?;
            write(&tx, &windows)?;
            tx.commit()
        })
        .unwrap();
        db.peers.lock().unwrap().publish(&windows, now);
        let read = |q: &Filter| query(&db, "router", q, now, false).unwrap();
        for days in [0, 1, 7, 30] {
            let mut q = Filter {
                days,
                ..Default::default()
            };
            let res = read(&q);
            assert_eq!((res.total, res.rows.len()), (51, 50));
            let first = &res.rows[0];
            assert_eq!(first.mac, a.mac);
            assert_eq!(first.scopes, ["guest", "lan"]);
            assert_eq!(first.ips, [a.ip.clone(), b.ip.clone()]);
            assert_eq!((first.upload, first.download), (500, 600));
            let rates = if days == 0 {
                (Some(80.), Some(80.))
            } else {
                (Some(50.), Some(60.))
            };
            assert_eq!((first.up_bps, first.down_bps), rates);
            q.offset = 50;
            q.asc = true;
            let page = read(&q);
            assert_eq!(page.rows.len(), 1);
            assert_eq!(page.rows[0].mac, a.mac);
            q.mac = a.mac.clone();
            q.offset = 0;
            q.search = peer.into();
            let detail = read(&q);
            let device = detail.device.unwrap();
            assert_eq!((device.upload, device.download), (500, 600));
            assert_eq!((device.up_bps, device.down_bps), rates);
            assert_eq!(detail.total, 1);
            let row = &detail.rows[0];
            assert_eq!((row.upload, row.download), (400, 500));
            q.peer = peer.into();
            let points = read(&q).points;
            assert_eq!(points.len(), if days == 0 { 2 } else { 1 });
            let last = points.last().unwrap();
            assert_eq!(
                (last.up_bps, last.down_bps),
                if days == 0 {
                    (Some(60.), Some(60.))
                } else {
                    (Some(40.), Some(50.))
                }
            );
        }
        // A peer only seen on the guest network was idle in the first LAN scan.
        let q = Filter {
            mac: a.mac.clone(),
            peer: "192.0.2.2".into(),
            days: 1,
            ..Default::default()
        };
        assert_eq!(read(&q).points[0].up_bps, Some(10.));
        let mut broken = scan(now + 5000, 0, 2, vec![b]);
        Arc::make_mut(&mut broken.1).scope = "guest".into();
        db.peers.lock().unwrap().publish(
            &[broken, scan(now + 5000, 0, 1, vec![a.clone()])],
            now + 5000,
        );
        let q = Filter {
            mac: a.mac,
            peer: peer.into(),
            ..Default::default()
        };
        let report = query(&db, "router", &q, now + 5000, false).unwrap();
        assert!(report.partial && report.points.last().unwrap().up_bps.is_none());
    }

    #[test]
    fn reused_ip_and_unknown_devices_stay_separate() {
        let dir = tempfile::tempdir().unwrap();
        let db = HubDb::open(&dir.path().join("unknown.db"), "NORMAL").unwrap();
        let a = pair("192.0.2.1", 100, 0);
        let mut b = a.clone();
        b.mac = "02:11:22:33:44:55".into();
        let mut unknown = a.clone();
        unknown.mac = "unknown".into();
        let mut missing = unknown.clone();
        missing.mac.clear();
        missing.ip = "10.0.0.3".into();
        let now = BOUNDARY;
        let mut guest = scan(now, 0, 1, vec![unknown.clone()]);
        Arc::make_mut(&mut guest.1).scope = "guest".into();
        let windows = [scan(now, 0, 1, vec![a, b, unknown, missing]), guest];
        db.with_conn(|conn| {
            let tx = conn.unchecked_transaction()?;
            write(&tx, &windows)?;
            tx.commit()
        })
        .unwrap();
        db.peers.lock().unwrap().publish(&windows, now);
        for days in [0, 1, 7, 30] {
            let mut q = Filter {
                days,
                ..Default::default()
            };
            let report = query(&db, "router", &q, now, false).unwrap();
            assert_eq!(report.total, 5);
            assert_eq!(report.rows.iter().filter(|r| r.mac == "unknown").count(), 3);
            q.mac = "unknown".into();
            assert!(!q.valid());
            q.ip = "10.0.0.3".into();
            q.scope = "lan".into();
            assert!(q.valid());
            let detail = query(&db, "router", &q, now, false).unwrap();
            assert_eq!(detail.device.unwrap().upload, 100);
            assert_eq!(detail.rows[0].upload, 100);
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
