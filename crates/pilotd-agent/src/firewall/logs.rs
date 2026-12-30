//! Aggregate marked firewall events, never arbitrary messages that contain an IP.
use std::collections::HashMap;
use std::net::IpAddr;

use serde::Serialize;

use crate::systemd;

#[derive(Default)]
struct Totals {
    sources: HashMap<IpAddr, usize>,
    ports: HashMap<(&'static str, u16), usize>,
    total: usize,
}

#[derive(Serialize)]
struct Ranked {
    name: String,
    count: usize,
}

#[derive(Serialize)]
pub(super) struct Report {
    error: &'static str,
    since_secs: u64,
    truncated: bool,
    total: usize,
    sources: Vec<Ranked>,
    ports: Vec<Ranked>,
}

fn top<K: Ord>(items: HashMap<K, usize>, label: impl Fn(K) -> String) -> Vec<Ranked> {
    let mut rows = Vec::from_iter(items);
    rows.sort_unstable_by(|(a, x), (b, y)| y.cmp(x).then_with(|| a.cmp(b)));
    rows.into_iter()
        .take(10)
        .map(|(key, count)| Ranked {
            name: label(key),
            count,
        })
        .collect()
}

impl Totals {
    fn record(&mut self, prefixes: &[String], message: &str) {
        // Prefix matching is exact. In particular "pilotd-drop-test" must not
        // match "pilotd-drop". Only inspect the outer header for ICMP errors.
        let Some((prefix, header)) = message.split_once("IN=") else {
            return;
        };
        if !prefixes
            .iter()
            .any(|p| p.trim_end() == prefix.trim_end() && !p.trim().is_empty())
        {
            return;
        }
        let mut source = None;
        let mut dest = None;
        let mut port = None;
        let mut proto = None;
        for field in header
            .split_ascii_whitespace()
            .take_while(|f| !f.starts_with('['))
        {
            if let Some(address) = field.strip_prefix("SRC=") {
                source = address.parse::<IpAddr>().ok();
            } else if let Some(address) = field.strip_prefix("DST=") {
                dest = address.parse::<IpAddr>().ok();
            } else if let Some(value) = field.strip_prefix("DPT=") {
                port = value.parse::<u16>().ok();
            } else if let Some(value) = field.strip_prefix("PROTO=") {
                proto = match value {
                    "UDP" => Some("UDP"),
                    "TCP" => Some("TCP"),
                    "SCTP" => Some("SCTP"),
                    _ => None,
                };
            }
        }
        let (Some(src), Some(dst)) = (source, dest) else {
            return;
        };
        if src.is_ipv4() != dst.is_ipv4() {
            return;
        }
        self.total += 1;
        *self.sources.entry(src).or_default() += 1;
        if let (Some(proto), Some(port)) = (proto, port) {
            *self.ports.entry((proto, port)).or_default() += 1;
        }
    }

    fn report(self, since_secs: u64, scan: Result<bool, &'static str>) -> Report {
        let (data, truncated, error) = match scan {
            Ok(partial) => (self, partial, ""),
            Err(code) => (Self::default(), false, code),
        };
        Report {
            error,
            since_secs,
            truncated,
            total: data.total,
            sources: top(data.sources, |ip| ip.to_string()),
            ports: top(data.ports, |(proto, port)| format!("{proto}/{port}")),
        }
    }
}

pub(super) fn rankings(prefixes: &[String], now: u64) -> Report {
    let since = now.saturating_sub(3600);
    let mut hits = Totals::default();
    let result = if prefixes.is_empty() {
        Err("denied")
    } else {
        systemd::firewall_events(since, now, |msg| hits.record(prefixes, msg))
    };
    hits.report(since, result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_only_marked_outer_packets_and_keeps_protocols_separate() {
        let prefixes = ["pilotd-drop".into(), "[UFW BLOCK] ".into()];
        let mut hits = Totals::default();
        let msg = "IN=eth0 OUT= SRC=192.0.2.1 DST=192.0.2.2 PROTO=TCP SPT=8899 DPT=53";
        for prefix in [
            "pilotd-drop ",
            "pilotd-drop ",
            "[UFW BLOCK] ",
            "",
            "other ",
            "pilotd-drop-test ",
            "pilotd-drop accept ",
        ] {
            hits.record(&prefixes, &format!("{prefix}{msg}"));
        }
        for extra in [
            "pilotd-drop IN= OUT=eth0 SRC=2001:db8::1 DST=2001:db8::2 PROTO=UDP DPT=53",
            "pilotd-drop IN=eth0 OUT= SRC=192.0.2.1 DST=192.0.2.2 PROTO=ICMP [SRC=192.0.2.3 DST=192.0.2.4 PROTO=TCP DPT=80 ]",
            "pilotd-drop IN=eth0 OUT= SRC=private-data DST=192.0.2.2 PROTO=TCP DPT=53",
            "pilotd-drop IN=eth0 SRC=192.0.2.1 DST=2001:db8::1",
        ] { hits.record(&prefixes, extra); }
        let report = hits.report(42, Ok(true));
        assert!(report.truncated);
        assert_eq!(report.total, 5);
        assert_eq!(report.sources.len(), 2);
        assert_eq!(report.sources[0].name, "192.0.2.1");
        assert_eq!(report.sources[0].count, 4);
        assert_eq!(report.ports.len(), 2);
        assert_eq!(report.ports[0].name, "TCP/53");
        assert_eq!(report.ports[0].count, 3);
        assert_eq!(report.ports[1].name, "UDP/53");
        let output = serde_json::to_string(&report).unwrap();
        assert!(
            !output.contains("private-data")
                && !output.contains("eth0")
                && !output.contains("192.0.2.2")
        );
    }

    #[test]
    fn caps_ranking_and_discards_partial_data_on_failure() {
        let entries: HashMap<_, _> = (1..=128).map(|n| (n, n)).collect();
        let rows = top(entries, |n| n.to_string());
        assert_eq!((rows.len(), rows[9].count), (10, 119));
        let denied = rankings(&[], 7200);
        assert_eq!(denied.since_secs, 3600);
        assert_eq!(denied.error, "denied");
        let mut hits = Totals::default();
        hits.record(
            &["block".into()],
            "block IN=eth0 SRC=192.0.2.1 DST=192.0.2.2",
        );
        let failed = hits.report(1, Err("failed"));
        assert!(failed.sources.is_empty());
        assert_eq!(failed.error, "failed");
    }
}
