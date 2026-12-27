use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

use pilotd_proto::v1::{LanPeerDelta, LanPeerWindow};
use rusqlite::{params, OptionalExtension, Transaction};

use crate::ingest::aggregate::split_integer_proportionally;

pub const MINUTE: i64 = 60_000;
pub const HOUR: i64 = 60 * MINUTE;
pub const DAY: i64 = 24 * HOUR;
pub const LIVE: i64 = 15 * MINUTE;
const MAX_PAIRS: i64 = 65_536;
const MAX_OVERFLOW_CLIENTS: i64 = 4096;
const MAX_LIVE_BYTES: usize = 32 * 1024 * 1024;

pub type Window = (String, Arc<LanPeerWindow>);

#[derive(Default)]
pub struct Live {
    data: VecDeque<(Window, usize)>,
    bytes: usize,
    evicted_until: HashMap<String, i64>,
}

impl Live {
    pub fn publish(&mut self, windows: &[Window], now: i64) {
        self.evicted_until.retain(|_, ts| *ts > now - LIVE);
        for (node, w) in windows {
            if w.collected_at_ms <= now - LIVE {
                continue;
            }
            let size = 256
                + node.len()
                + w.scope.len()
                + w.rows
                    .iter()
                    .map(|r| {
                        192 + r.paths.iter().map(|p| 48 + p.iface.len()).sum::<usize>()
                            + r.ip.len()
                            + r.peer.len()
                            + r.mac.len()
                            + r.hostname.len()
                    })
                    .sum::<usize>();
            self.bytes += size;
            self.data.push_back(((node.clone(), w.clone()), size));
        }
        while self.bytes > MAX_LIVE_BYTES
            || self
                .data
                .front()
                .is_some_and(|((_, w), _)| w.collected_at_ms <= now - LIVE)
        {
            if let Some(((node, w), size)) = self.data.pop_front() {
                self.bytes -= size;
                if w.collected_at_ms > now - LIVE {
                    let last = self.evicted_until.entry(node).or_default();
                    *last = (*last).max(w.collected_at_ms);
                }
            }
        }
    }

    pub fn snapshot(&self, node: &str, now: i64) -> (Vec<Arc<LanPeerWindow>>, bool) {
        let rows = self
            .data
            .iter()
            .filter(|((id, w), _)| {
                id == node && w.collected_at_ms > now - LIVE && w.collected_at_ms <= now
            })
            .map(|((_, w), _)| w.clone())
            .collect();
        (
            rows,
            self.evicted_until
                .get(node)
                .is_some_and(|ts| *ts > now - LIVE),
        )
    }
}

pub fn valid(w: &LanPeerWindow) -> bool {
    !w.scope.is_empty()
        && w.scope.len() <= 64
        && (1..=3_600_000).contains(&w.duration_ms)
        && w.part < w.parts
        && w.parts <= 8192
        && w.rows.len() <= 8192
        && w.rows.iter().all(|r| {
            r.ip.parse::<std::net::IpAddr>().is_ok()
                && r.peer.parse::<std::net::IpAddr>().is_ok()
                && r.paths.len() <= 32
                && r.paths
                    .iter()
                    .all(|p| !p.iface.is_empty() && p.iface.len() <= 64)
                && r.paths.iter().map(|p| p.upload as u128).sum::<u128>() <= r.upload as u128
                && r.paths.iter().map(|p| p.download as u128).sum::<u128>() <= r.download as u128
                && r.hostname.len() <= 255
                && r.mac.len() <= 32
                && r.upload <= i64::MAX as u64
                && r.download <= i64::MAX as u64
        })
}

// A whole scan contributes time exactly once, even across batch boundaries.
// A non-zero balance indicates missing chunks.
pub fn balance(w: &LanPeerWindow) -> i64 {
    if w.part == 0 {
        i64::from(w.parts) - 1
    } else {
        -1
    }
}

pub fn rate(bytes: u64, duration: u64) -> f64 {
    bytes as f64 * 1000.0 / duration.max(1) as f64
}

fn key(
    tx: &Transaction<'_>,
    node: &str,
    scope: &str,
    row: &LanPeerDelta,
    counts: &mut HashMap<String, i64>,
) -> rusqlite::Result<(i64, bool)> {
    let mut lookup = tx.prepare_cached(
        "SELECT id FROM lan_peer_keys WHERE node=? AND scope=? AND ip=? AND mac=? AND peer=?",
    )?;
    if let Some(id) = lookup
        .query_row(params![node, scope, row.ip, row.mac, row.peer], |r| {
            r.get(0)
        })
        .optional()?
    {
        return Ok((id, false));
    }
    if !counts.contains_key(node) {
        let n = tx.query_row(
            "SELECT COUNT(*) FROM lan_peer_keys WHERE node=?",
            [node],
            |r| r.get(0),
        )?;
        counts.insert(node.to_owned(), n);
    }
    let count = counts.get_mut(node).unwrap();
    let merged = *count >= MAX_PAIRS;
    let peer = if merged { "other" } else { &row.peer };
    // Also bound the number of "other" rows when a LAN rotates through new clients.
    let (ip, mac) = if merged {
        if let Some(id) = lookup
            .query_row(params![node, scope, row.ip, row.mac, peer], |r| r.get(0))
            .optional()?
        {
            return Ok((id, true));
        }
        if *count >= MAX_PAIRS + MAX_OVERFLOW_CLIENTS {
            ("other", "unknown")
        } else {
            (row.ip.as_str(), row.mac.as_str())
        }
    } else {
        (row.ip.as_str(), row.mac.as_str())
    };
    let mut insert = tx.prepare_cached(
        "INSERT INTO lan_peer_keys(node,scope,ip,mac,peer) VALUES(?,?,?,?,?)
        ON CONFLICT(node,scope,ip,mac,peer) DO UPDATE SET peer=excluded.peer RETURNING id",
    )?;
    let id = insert.query_row(params![node, scope, ip, mac, peer], |r| r.get(0))?;
    *count += 1;
    Ok((id, merged))
}

pub fn write(tx: &Transaction<'_>, windows: &[Window]) -> rusqlite::Result<()> {
    if windows.is_empty() {
        return Ok(());
    }
    let mut counts = HashMap::new();
    let mut coverage = tx.prepare_cached(
        "INSERT INTO lan_peer_coverage VALUES(?,?,?,?,?,?,?)
        ON CONFLICT(step,ts,node,scope) DO UPDATE SET duration=duration+excluded.duration,
        partial=partial|excluded.partial, missing=missing+excluded.missing",
    )?;
    let mut bucket = tx.prepare_cached(
        "INSERT INTO lan_peer_buckets VALUES(?,?,?,?,?,?,?,?,?,?)
        ON CONFLICT(step,ts,pair) DO UPDATE SET
        hostname=CASE WHEN excluded.last_ms>=last_ms THEN excluded.hostname ELSE hostname END,
        last_ms=max(last_ms,excluded.last_ms), up=up+excluded.up, down=down+excluded.down,
        peak_up=max(peak_up,excluded.peak_up), peak_down=max(peak_down,excluded.peak_down), merged=merged+excluded.merged")?;
    for (node, w) in windows {
        let end = w.collected_at_ms;
        let start = end - w.duration_ms as i64;
        let ids = w
            .rows
            .iter()
            .map(|r| key(tx, node, &w.scope, r, &mut counts))
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for step in [MINUTE, HOUR] {
            let first = start.div_euclid(step) * step;
            let spans: Vec<_> = (first..end)
                .step_by(step as usize)
                .map(|ts| (end.min(ts + step) - start.max(ts)) as u64)
                .collect();
            for (i, &span) in spans.iter().enumerate() {
                coverage.execute(params![
                    step,
                    first + i as i64 * step,
                    node,
                    w.scope,
                    if w.part == 0 { span } else { 0 },
                    w.partial,
                    balance(w)
                ])?;
            }
            for (row, (id, merged)) in w.rows.iter().zip(&ids) {
                let up = split_integer_proportionally(row.upload, &spans);
                let down = split_integer_proportionally(row.download, &spans);
                for i in 0..spans.len() {
                    bucket.execute(params![
                        step,
                        first + i as i64 * step,
                        id,
                        row.hostname,
                        end,
                        up[i],
                        down[i],
                        rate(row.upload, w.duration_ms),
                        rate(row.download, w.duration_ms),
                        *merged && i == 0
                    ])?;
                }
            }
        }
    }
    Ok(())
}

pub fn cleanup(tx: &Transaction<'_>, now: i64, limit: i64) -> rusqlite::Result<usize> {
    let mut deleted = 0;
    for (step, age) in [(MINUTE, DAY), (HOUR, 30 * DAY)] {
        let cutoff = (now - age).div_euclid(step) * step;
        deleted += tx.execute(
            "DELETE FROM lan_peer_buckets WHERE (step,ts,pair) IN
            (SELECT step,ts,pair FROM lan_peer_buckets WHERE step=? AND ts<? LIMIT ?)",
            params![step, cutoff, limit],
        )?;
        deleted += tx.execute(
            "DELETE FROM lan_peer_coverage WHERE (step,ts,node,scope) IN
            (SELECT step,ts,node,scope FROM lan_peer_coverage WHERE step=? AND ts<? LIMIT ?)",
            params![step, cutoff, limit],
        )?;
    }
    deleted += tx.execute(
        "DELETE FROM lan_peer_keys WHERE id IN (SELECT id FROM lan_peer_keys k
        WHERE NOT EXISTS(SELECT 1 FROM lan_peer_buckets WHERE pair=k.id) LIMIT ?)",
        [limit],
    )?;
    Ok(deleted)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overflow_keeps_known_keys_and_bounds_new_clients() {
        let mut c = rusqlite::Connection::open_in_memory().unwrap();
        c.execute_batch(include_str!("../../migrations/0009_lan_peers.sql"))
            .unwrap();
        let tx = c.transaction().unwrap();
        let mut counts = HashMap::from([("r".into(), MAX_PAIRS - 1)]);
        let mut row = LanPeerDelta {
            ip: "192.0.2.1".into(),
            peer: "192.0.2.2".into(),
            ..Default::default()
        };
        let first = key(&tx, "r", "lan", &row, &mut counts).unwrap();
        assert!(!first.1);
        assert_eq!(key(&tx, "r", "lan", &row, &mut counts).unwrap(), first);
        row.peer = "192.0.2.3".into();
        let other = key(&tx, "r", "lan", &row, &mut counts).unwrap();
        assert!(other.1);
        row.peer = "192.0.2.4".into();
        assert_eq!(key(&tx, "r", "lan", &row, &mut counts).unwrap(), other);
        counts.insert("r".into(), MAX_PAIRS + MAX_OVERFLOW_CLIENTS);
        row.ip = "192.0.2.5".into();
        let overflow = key(&tx, "r", "lan", &row, &mut counts).unwrap();
        row.ip = "192.0.2.6".into();
        assert_ne!(overflow, other);
        assert_eq!(key(&tx, "r", "lan", &row, &mut counts).unwrap(), overflow);
    }
}
