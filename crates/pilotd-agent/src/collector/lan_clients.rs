use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use pilotd_proto::v1::metric_sample::Value;
use pilotd_proto::v1::{
    CoverageState, DataQuality, MetricKind, MetricUnit, ModuleCapability, ModuleState,
};

use crate::collector::{
    label, make_sample, metrics, CollectContext, CollectOutput, Collector, CollectorError,
    CollectorMeta, EffectiveModuleConfig, InitContext,
};
use crate::source::lan_clients::{
    bind_observations, read_dhcp_leases_if_authorized, LeaseReadResult, SharedLanObsQueue,
};
use crate::source::NetTopologySource;

pub struct LanClientsCollector {
    default_interval_ms: u32,
    allow_ebpf_tc: bool,
    allow_dhcp_leases: bool,
    dhcp_lease_file: Option<PathBuf>,
    lan_scope: String,
    enabled: bool,
    allow_peers: bool,
    obs_queue: SharedLanObsQueue,
    topology: Option<Arc<dyn NetTopologySource>>,
}

impl LanClientsCollector {
    pub fn new(
        default_interval_ms: u32,
        allow_ebpf_tc: bool,
        allow_dhcp_leases: bool,
        dhcp_lease_file: Option<PathBuf>,
        lan_scope: String,
        obs_queue: SharedLanObsQueue,
    ) -> Self {
        Self {
            default_interval_ms: default_interval_ms.max(1_000),
            allow_ebpf_tc,
            allow_dhcp_leases,
            dhcp_lease_file,
            lan_scope,
            enabled: allow_ebpf_tc,
            allow_peers: true,
            obs_queue,
            topology: None,
        }
    }

    pub fn with_peers(mut self, allowed: bool) -> Self {
        self.allow_peers = allowed;
        self
    }

    pub fn with_topology(mut self, topology: Arc<dyn NetTopologySource>) -> Self {
        self.topology = Some(topology);
        self
    }
}

impl Collector for LanClientsCollector {
    fn meta(&self) -> CollectorMeta {
        CollectorMeta {
            module_id: "lan_clients",
            min_interval_ms: 1_000,
            default_interval_ms: self.default_interval_ms,
            supports_details: false,
            required_caps: 0,
        }
    }

    fn init(&mut self, ctx: &InitContext) -> ModuleCapability {
        if self.topology.is_none() {
            self.topology = Some(ctx.sources.topology.clone());
        }
        if !self.allow_ebpf_tc {
            return ModuleCapability {
                module_id: "lan_clients".into(),
                state: ModuleState::Unauthorized as i32,
                min_interval_ms: 1_000,
                supports_details: false,
                reason: "本地策略未授权流量计量（allow_ebpf_tc=false）".into(),
            };
        }
        let reason = if !self.allow_dhcp_leases {
            "仅通过邻居表识别设备（allow_dhcp_leases=false）"
        } else {
            "通过内网接口计量流量，结合邻居表和 DHCP 租约识别设备"
        };
        ModuleCapability {
            module_id: "lan_clients".into(),
            state: ModuleState::Ok as i32,
            min_interval_ms: 1_000,
            supports_details: false,
            reason: reason.into(),
        }
    }

    fn reconfigure(&mut self, cfg: &EffectiveModuleConfig) -> Result<(), CollectorError> {
        let enabled = cfg.enabled && self.allow_ebpf_tc;
        if enabled != self.enabled {
            if let Ok(mut queue) = self.obs_queue.lock() {
                *queue = Default::default();
                queue.disabled = !enabled;
            }
        }
        self.enabled = enabled;
        Ok(())
    }

    fn collect(&mut self, ctx: &CollectContext) -> Result<CollectOutput, CollectorError> {
        if !self.allow_ebpf_tc {
            return Ok(CollectOutput {
                peer_windows: Vec::new(),
                samples: Vec::new(),
                topologies: Vec::new(),
                state: ModuleState::Unauthorized,
                coverage: CoverageState::Unavailable,
                reason: "本地策略未授权流量计量（allow_ebpf_tc=false）".into(),
                map_entries_used: 0,
                map_entries_max: 0,
                map_evictions: 0,
                kernel_ring_drops: 0,
            });
        }
        if !self.enabled {
            return Ok(CollectOutput {
                peer_windows: Vec::new(),
                samples: Vec::new(),
                topologies: Vec::new(),
                state: ModuleState::Disabled,
                coverage: CoverageState::Unavailable,
                reason: "内网设备统计已停用".into(),
                map_entries_used: 0,
                map_entries_max: 0,
                map_evictions: 0,
                kernel_ring_drops: 0,
            });
        }

        let pending = {
            let mut q = self
                .obs_queue
                .lock()
                .map_err(|_| CollectorError::Failed("lan_clients queue poisoned".into()))?;
            std::mem::take(&mut *q)
        };

        let mut issues = Vec::new();
        if pending.dropped {
            issues.push("内网流量采集队列已满，部分数据缺失".into());
        }
        let neighbors = match self.topology.as_ref() {
            Some(topo) => match topo.read_neighbors(&HashMap::new()) {
                Ok(n) => n,
                Err(e) => {
                    issues.push(format!("无法读取邻居表，{e}"));
                    Vec::new()
                }
            },
            None => Vec::new(),
        };

        let now_secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        let leases = match read_dhcp_leases_if_authorized(
            self.allow_dhcp_leases,
            self.dhcp_lease_file.as_deref(),
            &self.lan_scope,
            now_secs,
        ) {
            LeaseReadResult::Authorized(list) => list,
            LeaseReadResult::Unauthorized => {
                issues.push("未授权读取 DHCP 租约（allow_dhcp_leases=false）".into());
                Vec::new()
            }
            LeaseReadResult::Failed(e) => {
                issues.push(e);
                Vec::new()
            }
        };

        let bound = bind_observations(&pending.observations, &neighbors, &leases);
        let mut samples = Vec::with_capacity(bound.len());
        let any_unknown_identity = bound.iter().any(|r| r.identity_evidence == "unknown");

        let mut peer_windows = pending.windows;
        let indices: HashMap<_, _> = peer_windows
            .iter()
            .enumerate()
            .map(|(i, w)| ((w.collected_at_ms, w.scope.clone()), i))
            .collect();
        let local = if self.allow_peers && !bound.is_empty() {
            crate::source::lan_clients::local_addresses()
        } else {
            Default::default()
        };
        let mut pairs = HashMap::new();
        for rec in bound {
            let mut duration = ctx.expected_interval_ms;
            if let Some(&i) = indices.get(&(rec.collected_at_ms, rec.scope.clone())) {
                let w = &mut peer_windows[i];
                duration = w.duration_ms;
                if self.allow_peers {
                    let index = *pairs
                        .entry((i, rec.ip.clone(), rec.mac.clone(), rec.peer.clone()))
                        .or_insert_with(|| {
                            w.rows.push(pilotd_proto::v1::LanPeerDelta {
                                ip: rec.ip.clone(),
                                mac: rec.mac.clone(),
                                hostname: rec.hostname.clone(),
                                peer: rec.peer.clone(),
                                ..Default::default()
                            });
                            w.rows.len() - 1
                        });
                    let row = &mut w.rows[index];
                    let mut paths = rec.paths;
                    if paths.is_empty() && local.contains(&rec.peer) {
                        let mut path = pilotd_proto::v1::LanPathDelta {
                            iface: ":local".into(),
                            ..Default::default()
                        };
                        if rec.direction == "upload" {
                            path.upload = rec.bytes_delta
                        } else {
                            path.download = rec.bytes_delta
                        }
                        paths.push(path);
                    }
                    crate::source::lan_clients::merge_paths(row, paths);
                    if rec.direction == "upload" {
                        row.upload = row.upload.saturating_add(rec.bytes_delta);
                    } else {
                        row.download = row.download.saturating_add(rec.bytes_delta);
                    }
                }
            }
            let metric_id = if rec.direction == "upload" {
                metrics::LAN_CLIENTS_UPLOAD_BYTES_DELTA
            } else {
                metrics::LAN_CLIENTS_DOWNLOAD_BYTES_DELTA
            };
            samples.push(make_sample(
                rec.collected_at_ms,
                metric_id,
                MetricUnit::Bytes,
                MetricKind::CounterDelta,
                vec![
                    label("scope", &rec.scope),
                    label("ip", &rec.ip),
                    label("mac", &rec.mac),
                    label("hostname", &rec.hostname),
                    label("evidence", rec.identity_evidence),
                    label("policy", &rec.policy),
                    label("source", "ebpf_tc_lan"),
                ],
                Some(duration),
                DataQuality::Ok,
                if rec.identity_evidence == "unknown" || rec.policy == "unknown" {
                    CoverageState::Partial
                } else {
                    CoverageState::Full
                },
                Some(Value::CounterDelta(rec.bytes_delta)),
            ));
        }

        if any_unknown_identity {
            issues.push("部分设备身份未知".into());
        }

        let (state, coverage) = if issues.is_empty() {
            (ModuleState::Ok, CoverageState::Full)
        } else {
            (ModuleState::Degraded, CoverageState::Partial)
        };
        Ok(CollectOutput {
            peer_windows: if self.allow_peers {
                peer_windows
            } else {
                Vec::new()
            },
            samples,
            topologies: Vec::new(),
            state,
            coverage,
            reason: issues.join("。"),
            map_entries_used: 0,
            map_entries_max: 0,
            map_evictions: 0,
            kernel_ring_drops: 0,
        })
    }

    fn shutdown(&mut self) {}
}
