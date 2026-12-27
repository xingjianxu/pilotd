use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use pilotd_ebpf_common::{
    compute_max_entries_for_budget, estimate_per_cpu_map_bytes, FlowKey, FlowStats, TcMetaStats,
    HOOK_LAN_EGRESS, HOOK_LAN_INGRESS, HOOK_WAN_EGRESS, HOOK_WAN_INGRESS,
};

use crate::source::SourceError;

pub const CAP_NET_ADMIN_BIT: u64 = 12;
pub const CAP_PERFMON_BIT: u64 = 38;
pub const CAP_BPF_BIT: u64 = 39;

pub fn parse_cpu_range_list(spec: &str) -> usize {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return 1;
    }
    let mut count = 0usize;
    for part in trimmed.split(',') {
        let p = part.trim();
        if p.is_empty() {
            continue;
        }
        if let Some((a, b)) = p.split_once('-') {
            if let (Ok(start), Ok(end)) = (a.trim().parse::<usize>(), b.trim().parse::<usize>()) {
                if end >= start {
                    count = count.saturating_add(end - start + 1);
                }
            }
        } else if p.parse::<usize>().is_ok() {
            count = count.saturating_add(1);
        }
    }
    count.max(1)
}

pub fn read_possible_cpus() -> usize {
    fs::read_to_string("/sys/devices/system/cpu/possible")
        .map(|s| parse_cpu_range_list(&s))
        .unwrap_or_else(|_| {
            std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(1)
        })
}

pub fn btf_available() -> bool {
    Path::new("/sys/kernel/btf/vmlinux").is_file()
}

pub fn has_tc_capabilities(cap_eff_mask: u64) -> bool {
    let need_net_admin = (cap_eff_mask & (1u64 << CAP_NET_ADMIN_BIT)) != 0;
    let need_bpf = (cap_eff_mask & (1u64 << CAP_BPF_BIT)) != 0;
    need_net_admin && need_bpf
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EbpfMapBudget {
    pub possible_cpus: usize,
    pub max_entries: u32,
    pub estimated_bytes: u64,
    pub budget_bytes: u64,
}

impl EbpfMapBudget {
    pub fn compute(budget_bytes: u64, hard_cap: u32, possible_cpus: usize) -> Self {
        let cpus = possible_cpus.max(1);
        let max_entries = compute_max_entries_for_budget(
            budget_bytes,
            core::mem::size_of::<FlowKey>(),
            core::mem::size_of::<FlowStats>(),
            cpus,
            hard_cap.max(1),
        );
        let estimated_bytes = estimate_per_cpu_map_bytes(
            max_entries,
            core::mem::size_of::<FlowKey>(),
            core::mem::size_of::<FlowStats>(),
            cpus,
        );
        Self {
            possible_cpus: cpus,
            max_entries,
            estimated_bytes,
            budget_bytes,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct FlowMapKey {
    pub hook_id: u8,
    pub ip_version: u8,
    pub proto: u8,
    pub vlan_tagged: u8,
    pub mark: u32,
    pub ifindex: u32,
    pub transport: u32,
    pub path_ifindex: u32,
    pub src_ip: [u8; 16],
    pub dst_ip: [u8; 16],
}

impl From<FlowKey> for FlowMapKey {
    fn from(k: FlowKey) -> Self {
        Self {
            hook_id: k.hook_id,
            ip_version: k.ip_version,
            proto: k.proto,
            vlan_tagged: k.vlan_tagged,
            mark: k.mark,
            ifindex: k.ifindex,
            transport: k.transport,
            path_ifindex: k.path_ifindex,
            src_ip: k.src_ip,
            dst_ip: k.dst_ip,
        }
    }
}

pub(crate) fn interface_name(index: u32) -> Option<String> {
    let mut name = [0; libc::IF_NAMESIZE];
    // if_indextoname writes a NUL-terminated name into an IF_NAMESIZE buffer on success.
    unsafe {
        if libc::if_indextoname(index, name.as_mut_ptr()).is_null() {
            return None;
        }
        std::ffi::CStr::from_ptr(name.as_ptr())
            .to_str()
            .ok()
            .map(str::to_owned)
    }
}

impl FlowMapKey {
    pub fn client_ip_bytes(&self) -> Vec<u8> {
        let raw = match self.hook_id {
            HOOK_LAN_INGRESS | HOOK_WAN_EGRESS | HOOK_WAN_INGRESS => &self.src_ip,
            HOOK_LAN_EGRESS => &self.dst_ip,
            _ => &self.src_ip,
        };
        if self.ip_version == 4 {
            raw[12..16].to_vec()
        } else {
            raw.to_vec()
        }
    }

    pub fn iface_for<'a>(&self, lan_iface: &'a str, wan_iface: &'a str) -> &'a str {
        match self.hook_id {
            HOOK_LAN_INGRESS | HOOK_LAN_EGRESS => lan_iface,
            HOOK_WAN_INGRESS | HOOK_WAN_EGRESS => wan_iface,
            _ => "",
        }
    }
}

#[derive(Debug, Clone)]
pub struct TcMapSnapshot {
    pub generation: u64,
    pub entries_max: u32,
    pub flows: Vec<(FlowMapKey, FlowStats)>,
    pub meta: TcMetaStats,
    pub lan_iface: String,
    pub wan_iface: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TcFlowDelta {
    pub key: FlowMapKey,
    pub iface: String,
    pub packets_delta: u64,
    pub bytes_delta: u64,
    pub counter_reset: bool,
}

#[derive(Debug, Clone)]
pub struct DeltaComputation {
    pub deltas: Vec<TcFlowDelta>,
    pub entries_used: u64,
    pub entries_max: u64,
    pub insert_failed_delta: u64,
    pub disappeared_keys: u64,
    pub counter_resets: u64,
    pub generation_rebuilt: bool,
    pub baseline_established: bool,
    pub unmarked_egress_bytes: u64,
    pub total_egress_bytes: u64,
    pub parse_errors_delta: u64,
}

/// Computes strictly monotonic per-key deltas without ever clearing kernel maps.
pub struct FlowDeltaEngine {
    generation: Option<u64>,
    prev_flows: HashMap<FlowMapKey, FlowStats>,
    prev_insert_failed: u64,
    prev_parse_errors: u64,
}

impl Default for FlowDeltaEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl FlowDeltaEngine {
    pub fn new() -> Self {
        Self {
            generation: None,
            prev_flows: HashMap::new(),
            prev_insert_failed: 0,
            prev_parse_errors: 0,
        }
    }

    pub fn reset(&mut self) {
        self.generation = None;
        self.prev_flows.clear();
        self.prev_insert_failed = 0;
        self.prev_parse_errors = 0;
    }

    pub fn process(&mut self, snap: &TcMapSnapshot) -> DeltaComputation {
        let mut generation_rebuilt = false;
        let mut baseline_established = false;

        match self.generation {
            None => {
                self.generation = Some(snap.generation);
                self.prev_flows.clear();
                for (k, v) in &snap.flows {
                    self.prev_flows.insert(k.clone(), *v);
                }
                self.prev_insert_failed = snap.meta.insert_failed;
                self.prev_parse_errors = snap.meta.parse_errors;
                baseline_established = true;
                return DeltaComputation {
                    deltas: Vec::new(),
                    entries_used: snap.flows.len() as u64,
                    entries_max: snap.entries_max as u64,
                    insert_failed_delta: 0,
                    disappeared_keys: 0,
                    counter_resets: 0,
                    generation_rebuilt: false,
                    baseline_established,
                    unmarked_egress_bytes: 0,
                    total_egress_bytes: 0,
                    parse_errors_delta: 0,
                };
            }
            Some(prev_gen) if prev_gen != snap.generation => {
                generation_rebuilt = true;
                self.generation = Some(snap.generation);
                self.prev_flows.clear();
                for (k, v) in &snap.flows {
                    self.prev_flows.insert(k.clone(), *v);
                }
                self.prev_insert_failed = snap.meta.insert_failed;
                self.prev_parse_errors = snap.meta.parse_errors;
                return DeltaComputation {
                    deltas: Vec::new(),
                    entries_used: snap.flows.len() as u64,
                    entries_max: snap.entries_max as u64,
                    insert_failed_delta: 0,
                    disappeared_keys: 0,
                    counter_resets: 0,
                    generation_rebuilt,
                    baseline_established: true,
                    unmarked_egress_bytes: 0,
                    total_egress_bytes: 0,
                    parse_errors_delta: 0,
                };
            }
            Some(_) => {}
        }

        let insert_failed_delta = snap
            .meta
            .insert_failed
            .saturating_sub(self.prev_insert_failed);
        self.prev_insert_failed = snap.meta.insert_failed;

        let parse_errors_delta = snap
            .meta
            .parse_errors
            .saturating_sub(self.prev_parse_errors);
        self.prev_parse_errors = snap.meta.parse_errors;

        let mut seen: HashSet<FlowMapKey> = HashSet::with_capacity(snap.flows.len());
        let mut deltas = Vec::new();
        let mut counter_resets = 0u64;
        let mut unmarked_egress_bytes = 0u64;
        let mut total_egress_bytes = 0u64;

        let mut interfaces = HashMap::new();
        for (key, cur) in &snap.flows {
            seen.insert(key.clone());
            let iface = if key.ifindex == 0 {
                key.iface_for(&snap.lan_iface, &snap.wan_iface).to_string()
            } else {
                interfaces
                    .entry(key.ifindex)
                    .or_insert_with(|| {
                        interface_name(key.ifindex).unwrap_or_else(|| format!("if#{}", key.ifindex))
                    })
                    .clone()
            };
            match self.prev_flows.get(key).copied() {
                Some(prev) => {
                    if cur.bytes < prev.bytes || cur.packets < prev.packets {
                        counter_resets = counter_resets.saturating_add(1);
                        deltas.push(TcFlowDelta {
                            key: key.clone(),
                            iface,
                            packets_delta: 0,
                            bytes_delta: 0,
                            counter_reset: true,
                        });
                    } else {
                        let bd = cur.bytes - prev.bytes;
                        let pd = cur.packets - prev.packets;
                        if bd > 0 || pd > 0 {
                            if key.hook_id == HOOK_WAN_EGRESS {
                                total_egress_bytes = total_egress_bytes.saturating_add(bd);
                                if key.mark == 0 {
                                    unmarked_egress_bytes =
                                        unmarked_egress_bytes.saturating_add(bd);
                                }
                            }
                            deltas.push(TcFlowDelta {
                                key: key.clone(),
                                iface,
                                packets_delta: pd,
                                bytes_delta: bd,
                                counter_reset: false,
                            });
                        }
                    }
                }
                None => {
                    if cur.bytes > 0 || cur.packets > 0 {
                        if key.hook_id == HOOK_WAN_EGRESS {
                            total_egress_bytes = total_egress_bytes.saturating_add(cur.bytes);
                            if key.mark == 0 {
                                unmarked_egress_bytes =
                                    unmarked_egress_bytes.saturating_add(cur.bytes);
                            }
                        }
                        deltas.push(TcFlowDelta {
                            key: key.clone(),
                            iface,
                            packets_delta: cur.packets,
                            bytes_delta: cur.bytes,
                            counter_reset: false,
                        });
                    }
                }
            }
            self.prev_flows.insert(key.clone(), *cur);
        }

        let mut disappeared_keys = 0u64;
        self.prev_flows.retain(|k, _| {
            if seen.contains(k) {
                true
            } else {
                disappeared_keys = disappeared_keys.saturating_add(1);
                false
            }
        });

        DeltaComputation {
            deltas,
            entries_used: snap.flows.len() as u64,
            entries_max: snap.entries_max as u64,
            insert_failed_delta,
            disappeared_keys,
            counter_resets,
            generation_rebuilt,
            baseline_established,
            unmarked_egress_bytes,
            total_egress_bytes,
            parse_errors_delta,
        }
    }
}

#[derive(Debug, Clone)]
pub struct TcAttachPlan {
    pub obj_path: Option<PathBuf>,
    pub lan_ifaces: Vec<String>,
    pub wan_ifaces: Vec<String>,
    pub max_map_entries: u32,
    pub max_map_bytes: u64,
}

pub trait TcAttachmentBackend: Send + 'static {
    fn attach(&mut self, plan: &TcAttachPlan, budget: &EbpfMapBudget) -> Result<(), SourceError>;
    fn read_snapshot(&mut self) -> Result<TcMapSnapshot, SourceError>;
    fn detach(&mut self);
    fn is_attached(&self) -> bool;
    /// True for hooks which see IP packets without a link-layer header.
    fn is_layer3(&self, _ifindex: u32) -> bool {
        false
    }
}

pub struct UnavailableTcBackend {
    reason: String,
}

impl UnavailableTcBackend {
    pub fn new(reason: impl Into<String>) -> Self {
        Self {
            reason: reason.into(),
        }
    }
}

impl TcAttachmentBackend for UnavailableTcBackend {
    fn attach(&mut self, _plan: &TcAttachPlan, _budget: &EbpfMapBudget) -> Result<(), SourceError> {
        Err(SourceError::Unavailable(self.reason.clone()))
    }

    fn read_snapshot(&mut self) -> Result<TcMapSnapshot, SourceError> {
        Err(SourceError::Unavailable(self.reason.clone()))
    }

    fn detach(&mut self) {}

    fn is_attached(&self) -> bool {
        false
    }
}

pub(crate) fn default_tc_backend(
    _host: bool,
    _peers: bool,
    _domains: crate::source::domain_live::SharedFeed,
) -> Box<dyn TcAttachmentBackend> {
    #[cfg(feature = "ebpf")]
    {
        Box::new(aya_backend::AyaTcBackend::with_domains(
            _host, _peers, _domains,
        ))
    }
    #[cfg(not(feature = "ebpf"))]
    {
        Box::new(UnavailableTcBackend::new(
            "binary built without optional 'ebpf' feature",
        ))
    }
}

#[cfg(feature = "ebpf")]
pub mod aya_backend {
    use std::fs;
    use std::sync::atomic::{AtomicU64, Ordering};

    use aya::maps::{PerCpuArray, PerCpuHashMap};
    use aya::programs::tc::{self, SchedClassifierLink};
    use aya::programs::{SchedClassifier, TcAttachType};
    use aya::{Ebpf, EbpfLoader, Pod};
    use pilotd_ebpf_common::{FlowKey, FlowStats, TcMetaStats};

    use super::{EbpfMapBudget, FlowMapKey, TcAttachPlan, TcAttachmentBackend, TcMapSnapshot};
    use crate::source::SourceError;

    static GENERATION_SEQ: AtomicU64 = AtomicU64::new(1);

    #[derive(Clone, Copy)]
    #[repr(transparent)]
    struct PodFlowKey(FlowKey);
    unsafe impl Pod for PodFlowKey {}

    #[derive(Clone, Copy)]
    #[repr(transparent)]
    struct PodFlowStats(FlowStats);
    unsafe impl Pod for PodFlowStats {}

    #[derive(Clone, Copy)]
    #[repr(transparent)]
    struct PodTcMetaStats(TcMetaStats);
    unsafe impl Pod for PodTcMetaStats {}

    pub struct AyaTcBackend {
        host: bool,
        paths: bool,
        domains: Option<crate::source::domain_live::SharedFeed>,
        bpf: Option<Ebpf>,
        links: Vec<SchedClassifierLink>,
        ppp_ifindices: Vec<u32>,
        generation: u64,
        entries_max: u32,
        lan_iface: String,
        wan_iface: String,
    }

    impl Default for AyaTcBackend {
        fn default() -> Self {
            Self::new()
        }
    }

    impl AyaTcBackend {
        pub fn new() -> Self {
            Self {
                host: false,
                paths: false,
                domains: None,
                bpf: None,
                links: Vec::new(),
                ppp_ifindices: Vec::new(),
                generation: 0,
                entries_max: 0,
                lan_iface: String::new(),
                wan_iface: String::new(),
            }
        }

        pub(super) fn with_domains(
            host: bool,
            peers: bool,
            domains: crate::source::domain_live::SharedFeed,
        ) -> Self {
            let mut backend = Self::new();
            backend.host = host;
            backend.paths = peers && !host;
            backend.domains = Some(domains);
            backend
        }

        fn map_aya_err(action: &str, err: impl std::fmt::Display) -> SourceError {
            let msg = format!("{action}: {err}");
            let lower = msg.to_lowercase();
            if lower.contains("operation not permitted")
                || lower.contains("permission denied")
                || lower.contains("os error 1")
                || lower.contains("os error 13")
                || lower.contains("code -1")
                || lower.contains("code -13")
            {
                SourceError::PermissionDenied(msg)
            } else {
                SourceError::Unavailable(msg)
            }
        }
    }

    impl TcAttachmentBackend for AyaTcBackend {
        fn attach(
            &mut self,
            plan: &TcAttachPlan,
            budget: &EbpfMapBudget,
        ) -> Result<(), SourceError> {
            self.detach();

            if plan.lan_ifaces.is_empty() && plan.wan_ifaces.is_empty() {
                return Err(SourceError::Unavailable(
                    "tc_interfaces_unresolved: set tc_lan_ifaces and tc_wan_ifaces in [ebpf]"
                        .into(),
                ));
            }

            let obj_path = plan.obj_path.as_deref().ok_or_else(|| {
                SourceError::Unavailable("ebpf.obj_path is not configured".to_string())
            })?;
            let obj_bytes = fs::read(obj_path).map_err(|e| {
                SourceError::Unavailable(format!(
                    "failed to read eBPF object {}: {e}",
                    obj_path.display()
                ))
            })?;

            let paths = u32::from(self.paths);
            let mut bpf = EbpfLoader::new()
                .set_global("PILOTD_PATHS", &paths, true)
                .set_max_entries("FLOW_MAP", budget.max_entries)
                .load(&obj_bytes)
                .map_err(|e| Self::map_aya_err("failed to load eBPF ELF", e))?;

            let mut links = Vec::new();
            let mut loaded = std::collections::HashSet::new();

            for iface in &plan.lan_ifaces {
                let _ = tc::qdisc_add_clsact(iface);
                for (prog_name, dir) in [
                    (
                        "pilotd_tc_lan_ingress",
                        if self.host {
                            TcAttachType::Egress
                        } else {
                            TcAttachType::Ingress
                        },
                    ),
                    (
                        "pilotd_tc_lan_egress",
                        if self.host {
                            TcAttachType::Ingress
                        } else {
                            TcAttachType::Egress
                        },
                    ),
                ] {
                    let prog: &mut SchedClassifier = bpf
                        .program_mut(prog_name)
                        .ok_or_else(|| {
                            SourceError::Unavailable(format!("missing BPF program {prog_name}"))
                        })?
                        .try_into()
                        .map_err(|e| Self::map_aya_err(prog_name, e))?;
                    if loaded.insert(prog_name) {
                        prog.load().map_err(|e| Self::map_aya_err(prog_name, e))?;
                    }
                    let link_id = prog.attach(iface, dir).map_err(|e| {
                        Self::map_aya_err(&format!("attach {prog_name} on {iface}"), e)
                    })?;
                    let link = prog
                        .take_link(link_id)
                        .map_err(|e| Self::map_aya_err(&format!("take_link {prog_name}"), e))?;
                    links.push(link);
                }
            }

            // Inspect the actual link type for both manual and automatic WANs.
            // Names can be changed and different WANs can use different framing.
            let interfaces = if plan.wan_ifaces.is_empty() {
                Vec::new()
            } else {
                crate::source::NetlinkNetSource::new().read_via_netlink()?
            };
            for iface in &plan.wan_ifaces {
                let _ = tc::qdisc_add_clsact(iface);
                let ppp = interfaces
                    .iter()
                    .find(|d| d.name == *iface && d.hardware_type == libc::ARPHRD_PPP);
                let (ingress, egress) = if let Some(link) = ppp {
                    self.ppp_ifindices.push(link.ifindex);
                    ("pilotd_tc_ppp_ingress", "pilotd_tc_ppp_egress")
                } else {
                    ("pilotd_tc_wan_ingress", "pilotd_tc_wan_egress")
                };
                for (prog_name, dir) in [
                    (ingress, TcAttachType::Ingress),
                    (egress, TcAttachType::Egress),
                ] {
                    let prog: &mut SchedClassifier = bpf
                        .program_mut(prog_name)
                        .ok_or_else(|| {
                            SourceError::Unavailable(format!("missing BPF program {prog_name}"))
                        })?
                        .try_into()
                        .map_err(|e| Self::map_aya_err(prog_name, e))?;
                    if loaded.insert(prog_name) {
                        prog.load().map_err(|e| Self::map_aya_err(prog_name, e))?;
                    }
                    let link_id = prog.attach(iface, dir).map_err(|e| {
                        Self::map_aya_err(&format!("attach {prog_name} on {iface}"), e)
                    })?;
                    let link = prog
                        .take_link(link_id)
                        .map_err(|e| Self::map_aya_err(&format!("take_link {prog_name}"), e))?;
                    links.push(link);
                }
            }

            if let Some(feed) = &self.domains {
                feed.lock().unwrap().attach(&mut bpf);
            }
            self.generation = GENERATION_SEQ.fetch_add(1, Ordering::Relaxed);
            self.entries_max = budget.max_entries;
            self.lan_iface = plan.lan_ifaces.first().cloned().unwrap_or_default();
            self.wan_iface = plan.wan_ifaces.first().cloned().unwrap_or_default();
            self.links = links;
            self.bpf = Some(bpf);
            Ok(())
        }

        fn read_snapshot(&mut self) -> Result<TcMapSnapshot, SourceError> {
            let bpf = self
                .bpf
                .as_ref()
                .ok_or_else(|| SourceError::Unavailable("TC eBPF backend not attached".into()))?;

            let flow_map: PerCpuHashMap<_, PodFlowKey, PodFlowStats> =
                PerCpuHashMap::try_from(bpf.map("FLOW_MAP").ok_or_else(|| {
                    SourceError::Unavailable("FLOW_MAP missing in loaded BPF object".into())
                })?)
                .map_err(|e| Self::map_aya_err("open FLOW_MAP", e))?;

            let mut flows = Vec::new();
            // LRU eviction can restart get_next_key while walking a busy map.
            // Bound work even when packet traffic continuously replaces keys.
            for item in flow_map.iter().take(self.entries_max as usize) {
                let (k, per_cpu) = item.map_err(|e| Self::map_aya_err("iterate FLOW_MAP", e))?;
                let mut total = FlowStats::default();
                for val in per_cpu.iter() {
                    total.packets = total.packets.saturating_add(val.0.packets);
                    total.bytes = total.bytes.saturating_add(val.0.bytes);
                }
                flows.push((FlowMapKey::from(k.0), total));
            }

            let mut meta = TcMetaStats::default();
            if let Some(raw_meta) = bpf.map("TC_META") {
                if let Ok(meta_arr) = PerCpuArray::<_, PodTcMetaStats>::try_from(raw_meta) {
                    if let Ok(per_cpu) = meta_arr.get(&0, 0) {
                        for val in per_cpu.iter() {
                            meta.evidence_drops =
                                meta.evidence_drops.saturating_add(val.0.evidence_drops);
                            meta.insert_failed =
                                meta.insert_failed.saturating_add(val.0.insert_failed);
                            meta.non_ip_packets =
                                meta.non_ip_packets.saturating_add(val.0.non_ip_packets);
                            meta.parse_errors =
                                meta.parse_errors.saturating_add(val.0.parse_errors);
                            meta.vlan_packets =
                                meta.vlan_packets.saturating_add(val.0.vlan_packets);
                        }
                    }
                }
            }

            Ok(TcMapSnapshot {
                generation: self.generation,
                entries_max: self.entries_max,
                flows,
                meta,
                lan_iface: self.lan_iface.clone(),
                wan_iface: self.wan_iface.clone(),
            })
        }

        fn detach(&mut self) {
            // Drop only our own SchedClassifierLink handles; third-party filters stay untouched.
            if let Some(feed) = &self.domains {
                feed.lock().unwrap().detach();
            }
            self.links.clear();
            self.ppp_ifindices.clear();
            self.bpf.take();
        }

        fn is_layer3(&self, ifindex: u32) -> bool {
            self.ppp_ifindices.contains(&ifindex)
        }

        fn is_attached(&self) -> bool {
            self.bpf.is_some()
        }
    }

    impl Drop for AyaTcBackend {
        fn drop(&mut self) {
            self.detach();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_key(hook_id: u8, mark: u32, src_last: u8) -> FlowMapKey {
        let mut src_ip = [0u8; 16];
        src_ip[12] = 10;
        src_ip[13] = 202;
        src_ip[14] = 1;
        src_ip[15] = src_last;
        let mut dst_ip = [0u8; 16];
        dst_ip[12] = 192;
        dst_ip[13] = 0;
        dst_ip[14] = 2;
        dst_ip[15] = 2;
        FlowMapKey {
            hook_id,
            ip_version: 4,
            proto: 17,
            vlan_tagged: 0,
            mark,
            ifindex: 0,
            transport: 0,
            path_ifindex: 0,
            src_ip,
            dst_ip,
        }
    }

    #[test]
    fn parses_cpu_possible_range_lists() {
        assert_eq!(parse_cpu_range_list("0-127\n"), 128);
        assert_eq!(parse_cpu_range_list("0-3"), 4);
        assert_eq!(parse_cpu_range_list("0,2-3,7"), 4);
        assert_eq!(parse_cpu_range_list(""), 1);
    }

    #[test]
    fn delta_engine_handles_monotonic_reset_eviction_and_generation_rebuild() {
        let mut eng = FlowDeltaEngine::new();
        let k_lan = mk_key(HOOK_LAN_INGRESS, 0, 2);
        let k_wan = mk_key(HOOK_WAN_EGRESS, 0x1234, 2);
        let k_wan_unmarked = mk_key(HOOK_WAN_EGRESS, 0, 3);

        // Baseline read establishes state without emitting fake deltas.
        let s0 = TcMapSnapshot {
            generation: 1,
            entries_max: 64,
            flows: vec![
                (
                    k_lan.clone(),
                    FlowStats {
                        packets: 10,
                        bytes: 10420,
                    },
                ),
                (
                    k_wan.clone(),
                    FlowStats {
                        packets: 10,
                        bytes: 10420,
                    },
                ),
            ],
            meta: TcMetaStats::default(),
            lan_iface: "veth-lan".into(),
            wan_iface: "veth-wan".into(),
        };
        let r0 = eng.process(&s0);
        assert!(r0.baseline_established);
        assert!(r0.deltas.is_empty());

        // Normal monotonic increment + new unmarked flow (flowtable bypass).
        let s1 = TcMapSnapshot {
            generation: 1,
            entries_max: 64,
            flows: vec![
                (
                    k_lan.clone(),
                    FlowStats {
                        packets: 15,
                        bytes: 15630,
                    },
                ),
                (
                    k_wan.clone(),
                    FlowStats {
                        packets: 12,
                        bytes: 12504,
                    },
                ),
                (
                    k_wan_unmarked.clone(),
                    FlowStats {
                        packets: 50,
                        bytes: 50000,
                    },
                ),
            ],
            meta: TcMetaStats {
                insert_failed: 2,
                ..Default::default()
            },
            lan_iface: "veth-lan".into(),
            wan_iface: "veth-wan".into(),
        };
        let r1 = eng.process(&s1);
        assert_eq!(r1.insert_failed_delta, 2);
        assert_eq!(r1.total_egress_bytes, 52084);
        assert_eq!(r1.unmarked_egress_bytes, 50000);
        assert_eq!(
            r1.deltas
                .iter()
                .find(|d| d.key == k_lan)
                .unwrap()
                .bytes_delta,
            5210
        );

        // Counter reset + key eviction (k_wan_unmarked gone).
        let s2 = TcMapSnapshot {
            generation: 1,
            entries_max: 64,
            flows: vec![(
                k_lan.clone(),
                FlowStats {
                    packets: 1,
                    bytes: 100,
                },
            )],
            meta: TcMetaStats {
                insert_failed: 2,
                ..Default::default()
            },
            lan_iface: "veth-lan".into(),
            wan_iface: "veth-wan".into(),
        };
        let r2 = eng.process(&s2);
        assert_eq!(r2.counter_resets, 1);
        assert_eq!(r2.disappeared_keys, 2);
        assert!(r2.deltas.iter().any(|d| d.counter_reset));

        // Map generation rebuild clears baseline cleanly.
        let s3 = TcMapSnapshot {
            generation: 2,
            entries_max: 64,
            flows: vec![(
                k_lan,
                FlowStats {
                    packets: 5,
                    bytes: 500,
                },
            )],
            meta: TcMetaStats::default(),
            lan_iface: "veth-lan".into(),
            wan_iface: "veth-wan".into(),
        };
        let r3 = eng.process(&s3);
        assert!(r3.generation_rebuilt);
        assert!(r3.deltas.is_empty());
    }
}
