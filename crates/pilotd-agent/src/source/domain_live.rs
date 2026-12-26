//! The TC worker and the domain worker tick independently. Keep the evidence
//! switch, bounded traffic queue and attachment lifetime under one lock.
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::{Arc, Mutex};

use pilotd_ebpf_common::{ENCRYPTED_DNS, HOOK_LAN_EGRESS, HOOK_LAN_INGRESS, QUIC};
use pilotd_proto::v1::{CoverageState, TrafficDirection};

use super::domain_attr::{DomainTrafficObservation, EvidenceScope, InsufficientEvidenceFlags};
use super::ebpf::{FlowMapKey, TcFlowDelta};

pub(crate) type SharedFeed = Arc<Mutex<DomainFeed>>;

#[derive(Default)]
pub(crate) struct DomainFeed {
    pub enabled: bool,
    pub attached: bool,
    pub reset: bool,
    pub dropped: u64,
    pub observations: Vec<DomainTrafficObservation>,
    #[cfg(feature = "ebpf")]
    reader: Option<live::Reader>,
}

fn endpoints(
    key: &FlowMapKey,
    iface: &str,
    node: &str,
) -> Option<(EvidenceScope, IpAddr, TrafficDirection)> {
    let ip = |raw: [u8; 16]| match key.ip_version {
        4 => Some(IpAddr::V4(Ipv4Addr::new(
            raw[12], raw[13], raw[14], raw[15],
        ))),
        6 => Some(IpAddr::V6(Ipv6Addr::from(raw))),
        _ => None,
    };
    let (client, peer, dir) = match key.hook_id {
        HOOK_LAN_INGRESS => (ip(key.src_ip)?, ip(key.dst_ip)?, TrafficDirection::Upload),
        HOOK_LAN_EGRESS => (ip(key.dst_ip)?, ip(key.src_ip)?, TrafficDirection::Download),
        _ => return None,
    };
    // Both directions at the same LAN point share DNS answers and ClientHello.
    Some((
        EvidenceScope {
            node_id: node.into(),
            network_scope: iface.into(),
            client_ip: client.to_string(),
            observation_point: "lan".into(),
        },
        peer,
        dir,
    ))
}

impl DomainFeed {
    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
        if !enabled {
            self.observations.clear();
            self.reset = true;
        }
        #[cfg(feature = "ebpf")]
        if let Some(reader) = &mut self.reader {
            if !reader.switch(enabled) {
                self.reader = None;
            }
        }
    }

    pub fn publish(
        &mut self,
        node: &str,
        now: i64,
        deltas: &[TcFlowDelta],
        coverage: CoverageState,
        drops: u64,
    ) {
        if !self.enabled {
            return;
        }
        self.dropped = self.dropped.max(drops);
        for d in deltas {
            if d.counter_reset || d.bytes_delta == 0 {
                continue;
            }
            let Some((scope, dst_ip, direction)) = endpoints(&d.key, &d.iface, node) else {
                continue;
            };
            if self.observations.len() >= 8192 {
                self.dropped = self.dropped.saturating_add(1);
                continue;
            }
            self.observations.push(DomainTrafficObservation {
                scope,
                dst_ip,
                direction,
                collected_at_ms: now,
                bytes_delta: d.bytes_delta,
                metering_coverage: coverage,
                flags: InsufficientEvidenceFlags {
                    encrypted_dns: d.key.transport == ENCRYPTED_DNS,
                    quic_unobservable: d.key.transport == QUIC,
                    ..Default::default()
                },
            });
        }
    }
}

#[cfg(feature = "ebpf")]
mod live {
    use super::*;
    use crate::source::domain_attr::{
        parse_dns_response, parse_tls_client_hello, DomainEvidenceCache, TlsHelloOutcome,
        DEFAULT_MAX_EVIDENCE_TTL_SECS,
    };
    use crate::source::ebpf::interface_name;
    use aya::maps::{Array, MapData, RingBuf};
    use pilotd_ebpf_common::DomainEvent;

    pub(super) struct Reader {
        switch: Array<MapData, u32>,
        ring: RingBuf<MapData>,
    }

    impl Reader {
        pub(super) fn switch(&mut self, enabled: bool) -> bool {
            if self.switch.set(0, u32::from(enabled), 0).is_err() {
                return false;
            }
            if !enabled {
                while self.ring.next().is_some() {}
            }
            true
        }
    }

    impl DomainFeed {
        pub fn attach(&mut self, bpf: &mut aya::Ebpf) {
            self.attached = true;
            self.reader = (|| {
                let switch = Array::try_from(bpf.take_map("DOMAIN_ENABLED")?).ok()?;
                let ring = RingBuf::try_from(bpf.take_map("DOMAIN_EVENTS")?).ok()?;
                Some(Reader { switch, ring })
            })();
            self.set_enabled(self.enabled);
        }

        pub fn detach(&mut self) {
            self.reader = None;
            self.attached = false;
            self.observations.clear();
            self.reset = true;
        }

        pub fn drain_evidence(
            &mut self,
            node: &str,
            now_ms: i64,
            cache: &mut DomainEvidenceCache,
        ) -> bool {
            let Some(reader) = &mut self.reader else {
                return false;
            };
            let mut ts = libc::timespec {
                tv_sec: 0,
                tv_nsec: 0,
            };
            // bpf_ktime_get_ns and CLOCK_MONOTONIC exclude time spent suspended.
            if unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) } != 0 {
                return false;
            }
            let mono_ms = ts.tv_sec * 1000 + ts.tv_nsec / 1_000_000;
            // One ring's worth per cycle, even under sustained input.
            for _ in 0..256 {
                let Some(item) = reader.ring.next() else {
                    break;
                };
                if item.len() != std::mem::size_of::<DomainEvent>() {
                    continue;
                }
                // repr(C), integer-only fields; never read past the advertised record.
                let event = unsafe { &*item.as_ptr().cast::<DomainEvent>() };
                let Some(bytes) = event.payload.get(..event.len as usize) else {
                    continue;
                };
                let Some(iface) = interface_name(event.key.ifindex) else {
                    continue;
                };
                let Some((scope, peer, dir)) = endpoints(&event.key.into(), &iface, node) else {
                    continue;
                };
                let observed =
                    now_ms.saturating_sub((mono_ms - (event.time_ns / 1_000_000) as i64).max(0));
                match dir {
                    TrafficDirection::Download => {
                        if let Some(ev) = parse_dns_response(bytes) {
                            cache.record_dns_response(&scope, &ev, observed);
                        }
                    }
                    TrafficDirection::Upload => match parse_tls_client_hello(bytes) {
                        TlsHelloOutcome::Sni(name) => cache.record_tls_sni(
                            &scope,
                            peer,
                            &name,
                            observed,
                            DEFAULT_MAX_EVIDENCE_TTL_SECS,
                        ),
                        TlsHelloOutcome::EncryptedClientHello => {
                            cache.record_ech(scope, peer, observed)
                        }
                        _ => {}
                    },
                    _ => {}
                }
            }
            true
        }
    }
}
