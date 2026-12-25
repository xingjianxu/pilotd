use std::collections::BTreeMap;
use std::time::{SystemTime, UNIX_EPOCH};

use pilotd_proto::v1::{ClientActiveFlows, CoverageState, FlowEntry, FlowSnapshot, TcpStateCount};
use prost::Message;

const MAX_ENCODED_FLOW_BYTES: usize = 512 * 1024;
const TCP_STATES: [&str; 4] = ["ESTABLISHED", "SYN_SENT", "TIME_WAIT", "CLOSE_WAIT"];

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub fn build_mock_flow_snapshot(
    session_id: &[u8],
    snapshot_id: u64,
    max_entries: u32,
) -> FlowSnapshot {
    let total_scanned = 640u32;
    let cap = (max_entries.max(1) as usize).min(total_scanned as usize);
    let mut entries = Vec::with_capacity(cap.min(200));
    let mut state_counts: BTreeMap<&'static str, u32> = BTreeMap::new();
    let mut client_counts: BTreeMap<[u8; 4], u32> = BTreeMap::new();

    let mut snap = FlowSnapshot {
        session_id: session_id.to_vec(),
        snapshot_id,
        collected_at_ms: now_ms(),
        aggregation_coverage: CoverageState::Full as i32,
        display_truncated: false,
        scan_incomplete: false,
        filter_scope: "mock:lan_clients".to_string(),
        total_scanned,
        entries: Vec::new(),
        tcp_state_counts: Vec::new(),
        client_active_flows: Vec::new(),
    };

    for idx in 0..total_scanned {
        let client_octet = ((idx % 12) + 10) as u8;
        let client_ip = [192, 168, 1, client_octet];
        let st = TCP_STATES[(idx as usize) % TCP_STATES.len()];
        *state_counts.entry(st).or_insert(0) += 1;
        *client_counts.entry(client_ip).or_insert(0) += 1;
    }

    snap.tcp_state_counts = state_counts
        .into_iter()
        .map(|(state, count)| TcpStateCount {
            state: state.to_string(),
            count,
        })
        .collect();
    snap.client_active_flows = client_counts
        .into_iter()
        .map(|(ip, active_flows)| ClientActiveFlows {
            client_ip: ip.to_vec(),
            active_flows,
            truncated: false,
        })
        .collect();

    for idx in 0..cap {
        let client_octet = ((idx % 12) + 10) as u8;
        let dst_octet = ((idx % 40) + 1) as u8;
        let st = TCP_STATES[idx % TCP_STATES.len()];
        let pkt_base = (snapshot_id.saturating_mul(3)).saturating_add(idx as u64);
        let entry = FlowEntry {
            src_ip: vec![192, 168, 1, client_octet],
            dst_ip: vec![198, 51, 100, dst_octet],
            src_port: 30_000 + (idx as u32 % 20_000),
            dst_port: if idx % 3 == 0 { 443 } else { 8443 },
            proto: 6,
            nat_src_ip: vec![203, 0, 113, 1],
            nat_dst_ip: Vec::new(),
            nat_src_port: 40_000 + (idx as u32 % 20_000),
            nat_dst_port: 0,
            tcp_state: st.to_string(),
            fwmark: None,
            ctmark: Some(1),
            packets_orig: pkt_base + 1,
            packets_reply: pkt_base,
            acct_available: true,
            bytes_orig: (pkt_base + 1) * 140,
            bytes_reply: pkt_base * 320,
        };
        entries.push(entry);
        snap.entries.push(entries.last().cloned().unwrap());
        if snap.encoded_len() > MAX_ENCODED_FLOW_BYTES {
            snap.entries.pop();
            snap.display_truncated = true;
            break;
        }
    }
    if snap.entries.len() < total_scanned as usize {
        snap.display_truncated = true;
    }
    snap
}
