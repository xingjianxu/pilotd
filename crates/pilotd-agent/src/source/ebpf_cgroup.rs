use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use pilotd_ebpf_common::{CgroupFlowKey, CgroupMetaStats, FlowStats};

use crate::source::SourceError;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CgroupFlowMapKey {
    pub cgroup_path: String,
    pub direction: u8,
    pub ip_version: u8,
    pub proto: u8,
}

impl CgroupFlowMapKey {
    pub fn from_raw(cgroup_path: String, k: CgroupFlowKey) -> Self {
        Self {
            cgroup_path,
            direction: k.direction,
            ip_version: k.ip_version,
            proto: k.proto,
        }
    }
}

#[derive(Debug, Clone)]
pub struct CgroupAttachPlan {
    pub obj_path: Option<PathBuf>,
    pub cgroup_paths: Vec<String>,
    pub max_entries_per_cgroup: u32,
}

#[derive(Debug, Clone)]
pub struct CgroupMapSnapshot {
    pub generations: HashMap<String, u64>,
    pub entries_max: u64,
    pub flows: Vec<(CgroupFlowMapKey, FlowStats)>,
    pub meta: CgroupMetaStats,
    pub target_errors: HashMap<String, String>,
    pub attached_targets: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CgroupFlowDelta {
    pub key: CgroupFlowMapKey,
    pub packets_delta: u64,
    pub bytes_delta: u64,
    pub counter_reset: bool,
}

#[derive(Debug, Clone)]
pub struct CgroupDeltaComputation {
    pub deltas: Vec<CgroupFlowDelta>,
    pub entries_used: u64,
    pub entries_max: u64,
    pub insert_failed_delta: u64,
    pub disappeared_keys: u64,
    pub counter_resets: u64,
    pub rebuilt_cgroups: Vec<String>,
}

pub struct CgroupDeltaEngine {
    generations: HashMap<String, u64>,
    prev_flows: HashMap<CgroupFlowMapKey, FlowStats>,
    prev_insert_failed: u64,
}

impl Default for CgroupDeltaEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl CgroupDeltaEngine {
    pub fn new() -> Self {
        Self {
            generations: HashMap::new(),
            prev_flows: HashMap::new(),
            prev_insert_failed: 0,
        }
    }

    pub fn reset(&mut self) {
        self.generations.clear();
        self.prev_flows.clear();
        self.prev_insert_failed = 0;
    }

    pub fn process(&mut self, snap: &CgroupMapSnapshot) -> CgroupDeltaComputation {
        let mut rebuilt_cgroups = Vec::new();
        let mut skip_baseline: HashSet<String> = HashSet::new();

        for (cg_path, &cg_gen) in &snap.generations {
            match self.generations.get(cg_path).copied() {
                None => {
                    self.generations.insert(cg_path.clone(), cg_gen);
                    skip_baseline.insert(cg_path.clone());
                }
                Some(prev) if prev != cg_gen => {
                    self.generations.insert(cg_path.clone(), cg_gen);
                    self.prev_flows.retain(|k, _| &k.cgroup_path != cg_path);
                    rebuilt_cgroups.push(cg_path.clone());
                    skip_baseline.insert(cg_path.clone());
                }
                Some(_) => {}
            }
        }
        self.generations
            .retain(|path, _| snap.generations.contains_key(path));

        let insert_failed_delta = snap
            .meta
            .insert_failed
            .saturating_sub(self.prev_insert_failed);
        self.prev_insert_failed = snap.meta.insert_failed;

        let mut seen: HashSet<CgroupFlowMapKey> = HashSet::new();
        let mut deltas = Vec::new();
        let mut counter_resets = 0u64;

        for (key, cur) in &snap.flows {
            seen.insert(key.clone());
            if skip_baseline.contains(&key.cgroup_path) {
                self.prev_flows.insert(key.clone(), *cur);
                continue;
            }
            match self.prev_flows.get(key).copied() {
                Some(prev) => {
                    if cur.bytes < prev.bytes || cur.packets < prev.packets {
                        counter_resets = counter_resets.saturating_add(1);
                        deltas.push(CgroupFlowDelta {
                            key: key.clone(),
                            packets_delta: 0,
                            bytes_delta: 0,
                            counter_reset: true,
                        });
                    } else {
                        let bd = cur.bytes - prev.bytes;
                        let pd = cur.packets - prev.packets;
                        if bd > 0 || pd > 0 {
                            deltas.push(CgroupFlowDelta {
                                key: key.clone(),
                                packets_delta: pd,
                                bytes_delta: bd,
                                counter_reset: false,
                            });
                        }
                    }
                }
                None => {
                    if cur.bytes > 0 || cur.packets > 0 {
                        deltas.push(CgroupFlowDelta {
                            key: key.clone(),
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
            if seen.contains(k) || skip_baseline.contains(&k.cgroup_path) {
                true
            } else {
                disappeared_keys = disappeared_keys.saturating_add(1);
                false
            }
        });

        CgroupDeltaComputation {
            deltas,
            entries_used: snap.flows.len() as u64,
            entries_max: snap.entries_max,
            insert_failed_delta,
            disappeared_keys,
            counter_resets,
            rebuilt_cgroups,
        }
    }
}

pub trait CgroupAttachmentBackend: Send + 'static {
    fn sync_targets(&mut self, plan: &CgroupAttachPlan) -> HashMap<String, String>;
    fn read_snapshot(&mut self) -> Result<CgroupMapSnapshot, SourceError>;
    fn detach_all(&mut self);
    fn attached_count(&self) -> usize;
}

pub struct UnavailableCgroupBackend {
    reason: String,
}

impl UnavailableCgroupBackend {
    pub fn new(reason: impl Into<String>) -> Self {
        Self {
            reason: reason.into(),
        }
    }
}

impl CgroupAttachmentBackend for UnavailableCgroupBackend {
    fn sync_targets(&mut self, plan: &CgroupAttachPlan) -> HashMap<String, String> {
        plan.cgroup_paths
            .iter()
            .map(|p| (p.clone(), self.reason.clone()))
            .collect()
    }

    fn read_snapshot(&mut self) -> Result<CgroupMapSnapshot, SourceError> {
        Err(SourceError::Unavailable(self.reason.clone()))
    }

    fn detach_all(&mut self) {}

    fn attached_count(&self) -> usize {
        0
    }
}

pub fn default_cgroup_backend() -> Box<dyn CgroupAttachmentBackend> {
    #[cfg(feature = "ebpf")]
    {
        Box::new(aya_cgroup_backend::AyaCgroupBackend::new())
    }
    #[cfg(not(feature = "ebpf"))]
    {
        Box::new(UnavailableCgroupBackend::new(
            "binary built without optional 'ebpf' feature",
        ))
    }
}

#[cfg(feature = "ebpf")]
pub mod aya_cgroup_backend {
    use std::collections::{HashMap, HashSet};
    use std::fs::{self, File};
    use std::os::unix::fs::MetadataExt;
    use std::sync::atomic::{AtomicU64, Ordering};

    use aya::maps::{PerCpuArray, PerCpuHashMap};
    use aya::programs::cgroup_skb::CgroupSkbLink;
    use aya::programs::{CgroupAttachMode, CgroupSkb, CgroupSkbAttachType};
    use aya::{Ebpf, EbpfLoader, Pod};
    use pilotd_ebpf_common::{CgroupFlowKey, CgroupMetaStats, FlowStats};

    use super::{CgroupAttachPlan, CgroupAttachmentBackend, CgroupFlowMapKey, CgroupMapSnapshot};
    use crate::source::SourceError;

    static CG_GEN_SEQ: AtomicU64 = AtomicU64::new(1);

    #[derive(Clone, Copy)]
    #[repr(transparent)]
    struct PodCgKey(CgroupFlowKey);
    unsafe impl Pod for PodCgKey {}

    #[derive(Clone, Copy)]
    #[repr(transparent)]
    struct PodFlowStats(FlowStats);
    unsafe impl Pod for PodFlowStats {}

    #[derive(Clone, Copy)]
    #[repr(transparent)]
    struct PodCgMeta(CgroupMetaStats);
    unsafe impl Pod for PodCgMeta {}

    struct AttachedCgroup {
        bpf: Ebpf,
        links: Vec<CgroupSkbLink>,
        generation: u64,
        cgroup_id: u64,
        entries_max: u32,
    }

    pub struct AyaCgroupBackend {
        targets: HashMap<String, AttachedCgroup>,
        target_errors: HashMap<String, String>,
    }

    impl Default for AyaCgroupBackend {
        fn default() -> Self {
            Self::new()
        }
    }

    impl AyaCgroupBackend {
        pub fn new() -> Self {
            Self {
                targets: HashMap::new(),
                target_errors: HashMap::new(),
            }
        }

        fn attach_one(
            obj_bytes: &[u8],
            cgroup_path: &str,
            max_entries: u32,
        ) -> Result<AttachedCgroup, String> {
            let cg_file = File::open(cgroup_path)
                .map_err(|e| format!("failed to open cgroup {cgroup_path}: {e}"))?;
            let meta = cg_file
                .metadata()
                .map_err(|e| format!("failed to stat cgroup {cgroup_path}: {e}"))?;
            let cgroup_id = meta.ino();

            let mut bpf = EbpfLoader::new()
                .set_global("PILOTD_CGROUP_ID", &cgroup_id, true)
                .set_max_entries("CGROUP_FLOW_MAP", max_entries.max(64))
                .load(obj_bytes)
                .map_err(|e| format!("failed to load cgroup eBPF ELF for {cgroup_path}: {e}"))?;

            let mut links = Vec::with_capacity(2);
            for (prog_name, dir) in [
                ("pilotd_cgroup_ingress", CgroupSkbAttachType::Ingress),
                ("pilotd_cgroup_egress", CgroupSkbAttachType::Egress),
            ] {
                let prog: &mut CgroupSkb = bpf
                    .program_mut(prog_name)
                    .ok_or_else(|| format!("missing BPF program {prog_name}"))?
                    .try_into()
                    .map_err(|e| format!("{prog_name}: {e}"))?;
                prog.load()
                    .map_err(|e| format!("load {prog_name} failed: {e}"))?;
                // On Linux >= 5.7 bpf_link_create supports multiple independent links per cgroup
                // natively when attach_flags is 0 (Single); AllowMultiple is for legacy PROG_ATTACH.
                let link_id = prog
                    .attach(&cg_file, dir, CgroupAttachMode::Single)
                    .map_err(|e| format!("attach {prog_name} to {cgroup_path} failed: {e}"))?;
                let link = prog
                    .take_link(link_id)
                    .map_err(|e| format!("take_link {prog_name} failed: {e}"))?;
                links.push(link);
            }

            Ok(AttachedCgroup {
                bpf,
                links,
                generation: CG_GEN_SEQ.fetch_add(1, Ordering::Relaxed),
                cgroup_id,
                entries_max: max_entries.max(64),
            })
        }
    }

    impl CgroupAttachmentBackend for AyaCgroupBackend {
        fn sync_targets(&mut self, plan: &CgroupAttachPlan) -> HashMap<String, String> {
            let desired: HashSet<&String> = plan.cgroup_paths.iter().collect();
            self.targets.retain(|path, _| desired.contains(path));
            self.target_errors.clear();

            if plan.cgroup_paths.is_empty() {
                return HashMap::new();
            }

            let Some(obj_path) = plan.obj_path.as_deref() else {
                let msg = "ebpf.obj_path is not configured".to_string();
                for p in &plan.cgroup_paths {
                    self.target_errors.insert(p.clone(), msg.clone());
                }
                return self.target_errors.clone();
            };

            let obj_bytes = match fs::read(obj_path) {
                Ok(b) => b,
                Err(e) => {
                    let msg = format!("failed to read eBPF object {}: {e}", obj_path.display());
                    for p in &plan.cgroup_paths {
                        self.target_errors.insert(p.clone(), msg.clone());
                    }
                    return self.target_errors.clone();
                }
            };

            for path in &plan.cgroup_paths {
                // Re-verify existing attachment inode matches live path (detect cgroup recreate).
                if let Some(existing) = self.targets.get(path) {
                    let live_ino = fs::metadata(path).map(|m| m.ino()).ok();
                    if live_ino == Some(existing.cgroup_id) {
                        continue;
                    }
                    self.targets.remove(path);
                }

                match Self::attach_one(&obj_bytes, path, plan.max_entries_per_cgroup) {
                    Ok(att) => {
                        self.targets.insert(path.clone(), att);
                    }
                    Err(err) => {
                        self.target_errors.insert(path.clone(), err);
                    }
                }
            }

            self.target_errors.clone()
        }

        fn read_snapshot(&mut self) -> Result<CgroupMapSnapshot, SourceError> {
            let mut generations = HashMap::new();
            let mut flows = Vec::new();
            let mut meta = CgroupMetaStats::default();
            let mut entries_max = 0u64;
            let mut attached_targets = Vec::new();

            for (path, att) in &self.targets {
                attached_targets.push(path.clone());
                generations.insert(path.clone(), att.generation);
                entries_max = entries_max.saturating_add(att.entries_max as u64);

                if let Some(raw_map) = att.bpf.map("CGROUP_FLOW_MAP") {
                    if let Ok(cg_map) =
                        PerCpuHashMap::<_, PodCgKey, PodFlowStats>::try_from(raw_map)
                    {
                        for item in cg_map.iter().flatten() {
                            let (k, per_cpu) = item;
                            let mut total = FlowStats::default();
                            for val in per_cpu.iter() {
                                total.packets = total.packets.saturating_add(val.0.packets);
                                total.bytes = total.bytes.saturating_add(val.0.bytes);
                            }
                            flows.push((CgroupFlowMapKey::from_raw(path.clone(), k.0), total));
                        }
                    }
                }
                if let Some(raw_meta) = att.bpf.map("CGROUP_META") {
                    if let Ok(meta_arr) = PerCpuArray::<_, PodCgMeta>::try_from(raw_meta) {
                        if let Ok(per_cpu) = meta_arr.get(&0, 0) {
                            for val in per_cpu.iter() {
                                meta.insert_failed =
                                    meta.insert_failed.saturating_add(val.0.insert_failed);
                                meta.parse_errors =
                                    meta.parse_errors.saturating_add(val.0.parse_errors);
                            }
                        }
                    }
                }
            }

            Ok(CgroupMapSnapshot {
                generations,
                entries_max,
                flows,
                meta,
                target_errors: self.target_errors.clone(),
                attached_targets,
            })
        }

        fn detach_all(&mut self) {
            for (_, mut att) in self.targets.drain() {
                att.links.clear();
            }
            self.target_errors.clear();
        }

        fn attached_count(&self) -> usize {
            self.targets.len()
        }
    }

    impl Drop for AyaCgroupBackend {
        fn drop(&mut self) {
            self.detach_all();
        }
    }
}
