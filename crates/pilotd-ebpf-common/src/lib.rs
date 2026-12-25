#![no_std]

pub const HOOK_LAN_INGRESS: u8 = 1;
pub const HOOK_LAN_EGRESS: u8 = 2;
pub const HOOK_WAN_INGRESS: u8 = 3;
pub const HOOK_WAN_EGRESS: u8 = 4;

pub const MAX_FLOW_KEYS: u32 = 4096;

#[repr(C)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FlowKey {
    pub hook_id: u8,
    pub ip_version: u8,
    pub proto: u8,
    pub vlan_tagged: u8,
    pub mark: u32,
    pub src_ip: [u8; 16],
    pub dst_ip: [u8; 16],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct FlowStats {
    pub packets: u64,
    pub bytes: u64,
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::mem::{align_of, size_of};

    #[test]
    fn shared_layout_is_stable() {
        assert_eq!(size_of::<FlowKey>(), 40);
        assert_eq!(align_of::<FlowKey>(), 4);
        assert_eq!(size_of::<FlowStats>(), 16);
        assert_eq!(align_of::<FlowStats>(), 8);
    }
}
