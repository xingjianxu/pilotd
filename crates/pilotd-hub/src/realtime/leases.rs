use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pilotd_proto::v1::hub_control::Body as HubCtrlBody;
use pilotd_proto::v1::{BoostLease, BoostLeaseRelease, BoostLeaseUpdate, HubControl, LeaseAck};
use tokio::time::Instant;

use crate::node::NodeRegistry;
use crate::realtime::{RealtimeEvent, RealtimeStore};

pub const DEFAULT_LEASE_TTL_MS: u32 = 15_000;
pub const DEFAULT_LEASE_RENEW_INTERVAL_MS: u64 = 10_000;
pub const DEFAULT_MAX_LEASE_TTL_MS: u32 = 60_000;

#[derive(Debug, Clone)]
pub struct LeaseConfig {
    pub default_ttl_ms: u32,
    pub renew_interval_ms: u64,
    pub max_ttl_ms: u32,
}

impl Default for LeaseConfig {
    fn default() -> Self {
        Self {
            default_ttl_ms: DEFAULT_LEASE_TTL_MS,
            renew_interval_ms: DEFAULT_LEASE_RENEW_INTERVAL_MS,
            max_ttl_ms: DEFAULT_MAX_LEASE_TTL_MS,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeaseDemand {
    pub node_id: String,
    pub module_id: String,
    pub interval_ms: u32,
    pub include_details: bool,
}

#[derive(Debug, Clone)]
pub struct ActiveMergedLease {
    pub lease_id: String,
    pub node_id: String,
    pub module_id: String,
    pub requested_interval_ms: u32,
    pub effective_interval_ms: u32,
    pub requested_include_details: bool,
    pub effective_include_details: bool,
    pub effective_ttl_ms: u32,
    pub accepted: bool,
    pub reason: String,
    pub subscriber_count: usize,
    pub expires_at: Instant,
    pub last_renewed_at: Instant,
}

struct MergedLeaseState {
    lease_id: String,
    requested_interval_ms: u32,
    effective_interval_ms: u32,
    requested_include_details: bool,
    effective_include_details: bool,
    effective_ttl_ms: u32,
    accepted: bool,
    reason: String,
    subscriber_count: usize,
    expires_at: Instant,
    last_renewed_at: Instant,
}

impl MergedLeaseState {
    fn snapshot(&self, node_id: &str, module_id: &str) -> ActiveMergedLease {
        ActiveMergedLease {
            lease_id: self.lease_id.clone(),
            node_id: node_id.to_string(),
            module_id: module_id.to_string(),
            requested_interval_ms: self.requested_interval_ms,
            effective_interval_ms: self.effective_interval_ms,
            requested_include_details: self.requested_include_details,
            effective_include_details: self.effective_include_details,
            effective_ttl_ms: self.effective_ttl_ms,
            accepted: self.accepted,
            reason: self.reason.clone(),
            subscriber_count: self.subscriber_count,
            expires_at: self.expires_at,
            last_renewed_at: self.last_renewed_at,
        }
    }
}

struct LeaseInner {
    next_sub_id: u64,
    next_lease_seq: u64,
    subscribers: HashMap<u64, Vec<LeaseDemand>>,
    active: HashMap<(String, String), MergedLeaseState>,
}

#[derive(Clone)]
pub struct LeaseManager {
    cfg: LeaseConfig,
    nodes: NodeRegistry,
    realtime: RealtimeStore,
    inner: Arc<Mutex<LeaseInner>>,
}

impl LeaseManager {
    pub fn new(cfg: LeaseConfig, nodes: NodeRegistry, realtime: RealtimeStore) -> Self {
        Self {
            cfg,
            nodes,
            realtime,
            inner: Arc::new(Mutex::new(LeaseInner {
                next_sub_id: 1,
                next_lease_seq: 1,
                subscribers: HashMap::new(),
                active: HashMap::new(),
            })),
        }
    }

    pub fn config(&self) -> &LeaseConfig {
        &self.cfg
    }

    pub fn next_subscriber_id(&self) -> u64 {
        let mut guard = self.inner.lock().expect("lease lock");
        let id = guard.next_sub_id;
        guard.next_sub_id = guard.next_sub_id.saturating_add(1);
        id
    }

    pub fn set_subscription(&self, sub_id: u64, raw_demands: Vec<LeaseDemand>) -> Vec<String> {
        self.set_subscription_at(sub_id, raw_demands, Instant::now())
    }

    pub fn set_subscription_at(
        &self,
        sub_id: u64,
        raw_demands: Vec<LeaseDemand>,
        now: Instant,
    ) -> Vec<String> {
        // Deduplicate within one subscriber: min interval, OR include_details.
        let mut dedup: HashMap<(String, String), (u32, bool)> = HashMap::new();
        for d in raw_demands {
            let nid = d.node_id.trim();
            let mid = d.module_id.trim();
            if nid.is_empty() || mid.is_empty() || d.interval_ms == 0 {
                continue;
            }
            let entry = dedup
                .entry((nid.to_string(), mid.to_string()))
                .or_insert((d.interval_ms, false));
            entry.0 = entry.0.min(d.interval_ms);
            entry.1 |= d.include_details;
        }
        let cleaned: Vec<LeaseDemand> = dedup
            .into_iter()
            .map(
                |((node_id, module_id), (interval_ms, include_details))| LeaseDemand {
                    node_id,
                    module_id,
                    interval_ms,
                    include_details,
                },
            )
            .collect();

        let over_budget = self.realtime.is_over_budget();
        let mut affected_keys: BTreeSet<(String, String)> = BTreeSet::new();
        let mut outbound: Vec<(String, HubControl)> = Vec::new();
        let mut clear_flow_nodes: BTreeSet<String> = BTreeSet::new();
        let mut changed_nodes: BTreeSet<String> = BTreeSet::new();

        {
            let mut guard = self.inner.lock().expect("lease lock");
            if let Some(prev) = guard.subscribers.insert(sub_id, cleaned.clone()) {
                for d in prev {
                    affected_keys.insert((d.node_id, d.module_id));
                }
            }
            for d in &cleaned {
                affected_keys.insert((d.node_id.clone(), d.module_id.clone()));
            }
            if cleaned.is_empty() {
                guard.subscribers.remove(&sub_id);
            }

            let ttl_ms = self.cfg.default_ttl_ms.min(self.cfg.max_ttl_ms).max(1);
            let ttl_dur = Duration::from_millis(ttl_ms as u64);

            for key in affected_keys {
                let (node_id, module_id) = key.clone();
                let mut min_interval: Option<u32> = None;
                let mut want_details = false;
                let mut sub_count = 0usize;

                for list in guard.subscribers.values() {
                    for d in list {
                        if d.node_id == node_id && d.module_id == module_id {
                            sub_count += 1;
                            min_interval =
                                Some(min_interval.map_or(d.interval_ms, |m| m.min(d.interval_ms)));
                            want_details |= d.include_details;
                        }
                    }
                }

                let details_denied_budget = want_details && over_budget;
                if details_denied_budget {
                    want_details = false;
                }

                changed_nodes.insert(node_id.clone());

                if sub_count == 0 {
                    if let Some(removed) = guard.active.remove(&key) {
                        outbound.push((
                            node_id.clone(),
                            HubControl {
                                body: Some(HubCtrlBody::LeaseRelease(BoostLeaseRelease {
                                    lease_id: removed.lease_id,
                                })),
                            },
                        ));
                        if removed.requested_include_details || removed.effective_include_details {
                            clear_flow_nodes.insert(node_id.clone());
                        }
                    }
                    continue;
                }

                let req_interval = min_interval.unwrap_or(1_000);
                let node_online = self.nodes.get(&node_id).map(|r| r.online).unwrap_or(false);

                if let Some(existing) = guard.active.get_mut(&key) {
                    let changed = existing.requested_interval_ms != req_interval
                        || existing.requested_include_details != want_details
                        || (details_denied_budget && existing.reason.is_empty());
                    let had_details =
                        existing.requested_include_details || existing.effective_include_details;
                    existing.subscriber_count = sub_count;
                    existing.requested_interval_ms = req_interval;
                    existing.requested_include_details = want_details;
                    if changed {
                        existing.expires_at = now + ttl_dur;
                        existing.last_renewed_at = now;
                        existing.effective_ttl_ms = ttl_ms;
                        if details_denied_budget {
                            existing.reason = "global memory budget exceeded".into();
                        }
                        if node_online {
                            outbound.push((
                                node_id.clone(),
                                HubControl {
                                    body: Some(HubCtrlBody::LeaseUpdate(BoostLeaseUpdate {
                                        lease: Some(BoostLease {
                                            lease_id: existing.lease_id.clone(),
                                            module_id: module_id.clone(),
                                            interval_ms: req_interval,
                                            ttl_ms,
                                            include_details: want_details,
                                        }),
                                    })),
                                },
                            ));
                        }
                    }
                    if had_details && !want_details {
                        existing.effective_include_details = false;
                        clear_flow_nodes.insert(node_id.clone());
                    }
                } else {
                    let seq = guard.next_lease_seq;
                    guard.next_lease_seq = guard.next_lease_seq.saturating_add(1);
                    let lease_id = format!("lease-{seq}");
                    let reason = if details_denied_budget {
                        "global memory budget exceeded".to_string()
                    } else if !node_online {
                        "node offline".to_string()
                    } else {
                        String::new()
                    };
                    guard.active.insert(
                        key,
                        MergedLeaseState {
                            lease_id: lease_id.clone(),
                            requested_interval_ms: req_interval,
                            effective_interval_ms: req_interval,
                            requested_include_details: want_details,
                            effective_include_details: false,
                            effective_ttl_ms: ttl_ms,
                            accepted: node_online,
                            reason,
                            subscriber_count: sub_count,
                            expires_at: now + ttl_dur,
                            last_renewed_at: now,
                        },
                    );
                    if node_online {
                        outbound.push((
                            node_id.clone(),
                            HubControl {
                                body: Some(HubCtrlBody::LeaseUpdate(BoostLeaseUpdate {
                                    lease: Some(BoostLease {
                                        lease_id,
                                        module_id,
                                        interval_ms: req_interval,
                                        ttl_ms,
                                        include_details: want_details,
                                    }),
                                })),
                            },
                        ));
                    }
                }
            }

            // Only clear flow snapshot if NO remaining lease on that node requests/has details.
            clear_flow_nodes.retain(|nid| {
                !guard.active.iter().any(|((k_nid, _), st)| {
                    k_nid == nid && (st.requested_include_details || st.effective_include_details)
                })
            });
        }

        for (nid, msg) in outbound {
            let _ = self.nodes.send_control(&nid, msg);
        }
        for nid in clear_flow_nodes {
            self.realtime.clear_flow_snapshot(&nid);
        }
        let out: Vec<String> = changed_nodes.into_iter().collect();
        for nid in &out {
            self.realtime.publish_event(RealtimeEvent::LeaseChanged {
                node_id: nid.clone(),
            });
        }
        out
    }

    pub fn remove_subscriber(&self, sub_id: u64) {
        self.set_subscription(sub_id, Vec::new());
    }

    pub fn replay_for_node(&self, node_id: &str) {
        let now = Instant::now();
        let ttl_ms = self.cfg.default_ttl_ms.min(self.cfg.max_ttl_ms).max(1);
        let ttl_dur = Duration::from_millis(ttl_ms as u64);
        let over_budget = self.realtime.is_over_budget();
        let mut outbound: Vec<HubControl> = Vec::new();
        let mut recomputed: HashMap<String, (u32, bool, usize)> = HashMap::new();

        {
            let mut guard = self.inner.lock().expect("lease lock");
            for list in guard.subscribers.values() {
                for d in list {
                    if d.node_id == node_id {
                        let entry = recomputed.entry(d.module_id.clone()).or_insert((
                            d.interval_ms,
                            false,
                            0,
                        ));
                        entry.0 = entry.0.min(d.interval_ms);
                        entry.1 |= d.include_details && !over_budget;
                        entry.2 += 1;
                    }
                }
            }
            for (module_id, (req_interval, want_details, sub_count)) in recomputed {
                let key = (node_id.to_string(), module_id.clone());
                let lease_id = if let Some(existing) = guard.active.get_mut(&key) {
                    existing.requested_interval_ms = req_interval;
                    existing.requested_include_details = want_details;
                    existing.subscriber_count = sub_count;
                    existing.expires_at = now + ttl_dur;
                    existing.last_renewed_at = now;
                    existing.effective_ttl_ms = ttl_ms;
                    existing.lease_id.clone()
                } else {
                    let seq = guard.next_lease_seq;
                    guard.next_lease_seq = guard.next_lease_seq.saturating_add(1);
                    let id = format!("lease-{seq}");
                    guard.active.insert(
                        key,
                        MergedLeaseState {
                            lease_id: id.clone(),
                            requested_interval_ms: req_interval,
                            effective_interval_ms: req_interval,
                            requested_include_details: want_details,
                            effective_include_details: false,
                            effective_ttl_ms: ttl_ms,
                            accepted: true,
                            reason: String::new(),
                            subscriber_count: sub_count,
                            expires_at: now + ttl_dur,
                            last_renewed_at: now,
                        },
                    );
                    id
                };
                outbound.push(HubControl {
                    body: Some(HubCtrlBody::LeaseUpdate(BoostLeaseUpdate {
                        lease: Some(BoostLease {
                            lease_id,
                            module_id,
                            interval_ms: req_interval,
                            ttl_ms,
                            include_details: want_details,
                        }),
                    })),
                });
            }
        }

        let had_updates = !outbound.is_empty();
        for msg in outbound {
            let _ = self.nodes.send_control(node_id, msg);
        }
        if had_updates {
            self.realtime.publish_event(RealtimeEvent::LeaseChanged {
                node_id: node_id.to_string(),
            });
        }
    }

    pub fn on_node_disconnect(&self, node_id: &str) {
        let removed_any = {
            let mut guard = self.inner.lock().expect("lease lock");
            let before = guard.active.len();
            guard.active.retain(|(nid, _), _| nid != node_id);
            guard.active.len() != before
        };
        self.realtime.clear_flow_snapshot(node_id);
        if removed_any {
            self.realtime.publish_event(RealtimeEvent::LeaseChanged {
                node_id: node_id.to_string(),
            });
        }
    }

    pub fn on_lease_ack(&self, node_id: &str, ack: &LeaseAck) {
        let mut changed = false;
        let mut clear_flow = false;
        {
            let mut guard = self.inner.lock().expect("lease lock");
            for ((nid, _), st) in guard.active.iter_mut() {
                if nid == node_id && st.lease_id == ack.lease_id {
                    st.accepted = ack.accepted;
                    st.effective_interval_ms = ack.effective_interval_ms;
                    st.effective_ttl_ms = ack.effective_ttl_ms;
                    st.effective_include_details = ack.accepted && ack.effective_include_details;
                    st.reason = ack.reason.clone();
                    changed = true;
                    break;
                }
            }
            if changed {
                let any_details = guard.active.iter().any(|((nid, _), st)| {
                    nid == node_id && (st.effective_include_details || st.requested_include_details)
                });
                if !any_details {
                    clear_flow = true;
                }
            }
        }
        if clear_flow {
            self.realtime.clear_flow_snapshot(node_id);
        }
        if changed {
            self.realtime.publish_event(RealtimeEvent::LeaseChanged {
                node_id: node_id.to_string(),
            });
        }
    }

    pub fn renew_all(&self) {
        self.renew_and_expire(Instant::now());
    }

    pub fn renew_and_expire(&self, now: Instant) {
        let renew_every = Duration::from_millis(self.cfg.renew_interval_ms.max(50));
        let ttl_ms = self.cfg.default_ttl_ms.min(self.cfg.max_ttl_ms).max(1);
        let ttl_dur = Duration::from_millis(ttl_ms as u64);
        let mut outbound: Vec<(String, HubControl)> = Vec::new();
        let mut expired_keys: Vec<(String, String)> = Vec::new();
        let mut clear_flow_nodes: BTreeSet<String> = BTreeSet::new();
        let mut changed_nodes: BTreeSet<String> = BTreeSet::new();

        {
            let mut guard = self.inner.lock().expect("lease lock");
            for ((node_id, module_id), st) in guard.active.iter_mut() {
                if st.subscriber_count == 0 {
                    expired_keys.push((node_id.clone(), module_id.clone()));
                    continue;
                }
                if now.duration_since(st.last_renewed_at) >= renew_every {
                    let msg = HubControl {
                        body: Some(HubCtrlBody::LeaseUpdate(BoostLeaseUpdate {
                            lease: Some(BoostLease {
                                lease_id: st.lease_id.clone(),
                                module_id: module_id.clone(),
                                interval_ms: st.requested_interval_ms,
                                ttl_ms,
                                include_details: st.requested_include_details,
                            }),
                        })),
                    };
                    if self.nodes.send_control(node_id, msg) {
                        st.last_renewed_at = now;
                        st.expires_at = now + ttl_dur;
                        st.effective_ttl_ms = ttl_ms;
                    } else if now >= st.expires_at {
                        expired_keys.push((node_id.clone(), module_id.clone()));
                    }
                } else if now >= st.expires_at {
                    expired_keys.push((node_id.clone(), module_id.clone()));
                }
            }
            for key in expired_keys {
                if let Some(removed) = guard.active.remove(&key) {
                    changed_nodes.insert(key.0.clone());
                    if removed.requested_include_details || removed.effective_include_details {
                        clear_flow_nodes.insert(key.0.clone());
                    }
                    outbound.push((
                        key.0,
                        HubControl {
                            body: Some(HubCtrlBody::LeaseRelease(BoostLeaseRelease {
                                lease_id: removed.lease_id,
                            })),
                        },
                    ));
                }
            }
            clear_flow_nodes.retain(|nid| {
                !guard.active.iter().any(|((k_nid, _), st)| {
                    k_nid == nid && (st.requested_include_details || st.effective_include_details)
                })
            });
        }

        for (nid, msg) in outbound {
            let _ = self.nodes.send_control(&nid, msg);
        }
        for nid in clear_flow_nodes {
            self.realtime.clear_flow_snapshot(&nid);
        }
        for nid in changed_nodes {
            self.realtime
                .publish_event(RealtimeEvent::LeaseChanged { node_id: nid });
        }
    }

    pub fn active_for_node(&self, node_id: &str) -> Vec<ActiveMergedLease> {
        let Ok(guard) = self.inner.lock() else {
            return Vec::new();
        };
        let mut out: Vec<ActiveMergedLease> = guard
            .active
            .iter()
            .filter(|((nid, _), _)| nid == node_id)
            .map(|((nid, mid), st)| st.snapshot(nid, mid))
            .collect();
        out.sort_by(|a, b| a.module_id.cmp(&b.module_id));
        out
    }

    pub fn all_active_count(&self) -> usize {
        self.inner.lock().map(|g| g.active.len()).unwrap_or(0)
    }

    pub fn has_details_subscriber(&self, node_id: &str) -> bool {
        self.inner
            .lock()
            .map(|g| {
                g.active
                    .iter()
                    .any(|((nid, _), st)| nid == node_id && st.requested_include_details)
            })
            .unwrap_or(false)
    }
}
