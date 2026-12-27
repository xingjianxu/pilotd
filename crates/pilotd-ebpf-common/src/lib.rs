#![no_std]

// Auxiliary evidence only. Never a second source of LAN traffic.
pub const HOOK_FORWARD_UPLOAD: u8 = 7;
pub const HOOK_LAN_INGRESS: u8 = 1;
pub const HOOK_LAN_EGRESS: u8 = 2;
pub const HOOK_WAN_INGRESS: u8 = 3;
pub const HOOK_WAN_EGRESS: u8 = 4;
pub const HOOK_CGROUP_INGRESS: u8 = 5;
pub const HOOK_CGROUP_EGRESS: u8 = 6;

pub const QUIC: u32 = 1;
pub const ENCRYPTED_DNS: u32 = 2;
pub const MAX_EVIDENCE_BYTES: usize = 2048;

// Fixed layout shared by the kernel ring and Agent. Only the first len bytes are valid.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct DomainEvent {
    pub key: FlowKey,
    pub time_ns: u64,
    pub len: u32,
    pub payload: [u8; MAX_EVIDENCE_BYTES],
}

pub const MAX_FLOW_KEYS: u32 = 4096;
pub const MAX_CGROUP_KEYS: u32 = 2048;
pub const MIN_FLOW_KEYS: u32 = 64;
pub const PER_CPU_MAP_ENTRY_OVERHEAD_BYTES: usize = 32;

#[repr(C)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FlowKey {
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

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct FlowStats {
    pub packets: u64,
    pub bytes: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct TcMetaStats {
    pub insert_failed: u64,
    pub non_ip_packets: u64,
    pub parse_errors: u64,
    pub vlan_packets: u64,
    pub evidence_drops: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct CgroupFlowKey {
    pub cgroup_id: u64,
    pub direction: u8,
    pub ip_version: u8,
    pub proto: u8,
    pub _pad: [u8; 5],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct CgroupMetaStats {
    pub insert_failed: u64,
    pub parse_errors: u64,
}

/// Estimates kernel memory footprint of a PerCpuHashMap across `possible_cpus`.
pub const fn estimate_per_cpu_map_bytes(
    max_entries: u32,
    key_size: usize,
    val_size: usize,
    possible_cpus: usize,
) -> u64 {
    let cpus = if possible_cpus == 0 { 1 } else { possible_cpus };
    let per_entry = key_size
        .saturating_add(val_size.saturating_mul(cpus))
        .saturating_add(PER_CPU_MAP_ENTRY_OVERHEAD_BYTES);
    (max_entries as u64).saturating_mul(per_entry as u64)
}

/// Computes the largest safe `max_entries` fitting within `budget_bytes` for `possible_cpus`.
pub const fn compute_max_entries_for_budget(
    budget_bytes: u64,
    key_size: usize,
    val_size: usize,
    possible_cpus: usize,
    hard_cap: u32,
) -> u32 {
    let cpus = if possible_cpus == 0 { 1 } else { possible_cpus };
    let per_entry = key_size
        .saturating_add(val_size.saturating_mul(cpus))
        .saturating_add(PER_CPU_MAP_ENTRY_OVERHEAD_BYTES) as u64;
    if per_entry == 0 {
        return hard_cap;
    }
    let max_by_budget = budget_bytes / per_entry;
    let clamped = if max_by_budget > hard_cap as u64 {
        hard_cap
    } else {
        max_by_budget as u32
    };
    if clamped < MIN_FLOW_KEYS {
        if hard_cap < MIN_FLOW_KEYS {
            hard_cap
        } else {
            MIN_FLOW_KEYS
        }
    } else {
        clamped
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::mem::{align_of, size_of};

    #[test]
    fn shared_layout_is_stable() {
        assert_eq!(size_of::<FlowKey>(), 52);
        assert_eq!(align_of::<FlowKey>(), 4);
        assert_eq!(size_of::<FlowStats>(), 16);
        assert_eq!(align_of::<FlowStats>(), 8);
        assert_eq!(size_of::<TcMetaStats>(), 40);
        assert_eq!(align_of::<TcMetaStats>(), 8);
        assert_eq!(size_of::<CgroupFlowKey>(), 16);
        assert_eq!(align_of::<CgroupFlowKey>(), 8);
        assert_eq!(size_of::<CgroupMetaStats>(), 16);
        assert_eq!(align_of::<CgroupMetaStats>(), 8);
    }

    #[test]
    fn per_cpu_budget_scales_with_possible_cpus() {
        let b4 = estimate_per_cpu_map_bytes(4096, 40, 16, 4);
        let b128 = estimate_per_cpu_map_bytes(4096, 40, 16, 128);
        assert_eq!(b4, 4096 * (40 + 16 * 4 + 32));
        assert_eq!(b128, 4096 * (40 + 16 * 128 + 32));
        let e4 = compute_max_entries_for_budget(2 * 1024 * 1024, 40, 16, 4, 4096);
        let e128 = compute_max_entries_for_budget(2 * 1024 * 1024, 40, 16, 128, 4096);
        assert_eq!(e4, 4096);
        assert!((MIN_FLOW_KEYS..1024).contains(&e128));
    }
}
