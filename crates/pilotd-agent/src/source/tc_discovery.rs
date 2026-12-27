//! Resolve the TC observation points once at startup, in the Agent's network namespace.
use std::collections::HashSet;
use std::fs;

use super::{query_rtnetlink_routes, NetIfCounterReading as Link, NetlinkNetSource, RouteReading};
use crate::config::EbpfConfig;

pub(crate) fn detect(config: &mut EbpfConfig) -> bool {
    let links = NetlinkNetSource::new()
        .read_via_netlink()
        .unwrap_or_default();
    let names = links.iter().map(|d| (d.ifindex, d.name.clone())).collect();
    let routes = query_rtnetlink_routes(&names).unwrap_or_default();
    let forwarding = [
        "/proc/sys/net/ipv4/ip_forward",
        "/proc/sys/net/ipv6/conf/all/forwarding",
    ]
    .iter()
    .any(|path| fs::read_to_string(path).is_ok_and(|s| s.trim() == "1"));
    let sessions = fs::read_to_string("/proc/net/pppoe").unwrap_or_default();
    choose(config, &links, &routes, forwarding, &sessions)
}

fn active(link: &Link) -> bool {
    link.master_ifindex == 0 && matches!(link.operstate.as_str(), "up" | "unknown")
}

fn ethernet(link: &Link) -> bool {
    link.hardware_type == libc::ARPHRD_ETHER && link.mac.len() == 6
}

fn named_lan(link: &Link) -> bool {
    link.name.starts_with("br-lan") || link.name.starts_with("lan")
}

// Ignore link-local prefixes and host routes on otherwise unnumbered ports.
fn directly_connected(route: &RouteReading) -> bool {
    if route.table_id != 254 || !route.gateway_ip.is_empty() || route.prefix_len == 0 {
        return false;
    }
    match route.dst_ip.as_slice() {
        [169, 254, _, _] => false,
        [_, _, _, _] => route.prefix_len < 32,
        [0xfe, 0x80..=0xbf, ..] => false,
        addr => addr.len() == 16 && route.prefix_len < 128,
    }
}

fn unique<'a>(mut links: impl Iterator<Item = &'a Link>) -> Option<&'a Link> {
    let first = links.next()?;
    links.next().is_none().then_some(first)
}

// True means ordinary host (reverse the LAN hooks). An unresolved router must
// never fall back to collecting its own NAT addresses as client identities.
fn choose(
    config: &mut EbpfConfig,
    links: &[Link],
    routes: &[RouteReading],
    forwarding: bool,
    sessions: &str,
) -> bool {
    let defaults = routes
        .iter()
        .filter(|r| r.table_id == 254 && r.prefix_len == 0 && !r.out_iface.is_empty());
    let default = defaults.clone().min_by_key(|r| r.metric);
    let uplink = default.and_then(|r| links.iter().find(|d| d.name == r.out_iface && active(d)));
    // /proc/net/pppoe contains session ID, peer MAC and underlying device.
    // This port can have its own directly connected modem management subnet.
    let excluded: HashSet<_> = defaults
        .map(|r| r.out_iface.as_str())
        .chain(
            sessions
                .lines()
                .skip(1)
                .filter_map(|line| line.split_whitespace().nth(2)),
        )
        .collect();
    let eligible = links.iter().filter(|d| {
        active(d)
            && ethernet(d)
            && !excluded.contains(d.name.as_str())
            && (matches!(d.kind.as_str(), "" | "bridge" | "bond" | "team" | "vlan")
                || (d.kind == "veth" && named_lan(d)))
    });
    // A single-homed namespace can inherit ip_forward=1 from its parent.
    // Only use the host direction when there is no other non-loopback link,
    // including a currently down LAN. Never use a Netkit proxy as a host NIC.
    let single_uplink = uplink.is_some_and(|wan| {
        links
            .iter()
            .all(|d| d.hardware_type == libc::ARPHRD_LOOPBACK || d.name == wan.name)
    });
    if !forwarding || single_uplink {
        let host = match default {
            Some(_) => uplink.filter(|d| ethernet(d) && d.kind != "netkit"),
            None => unique(eligible),
        };
        if let Some(host) = host {
            config.tc_lan_ifaces.push(host.name.clone());
            return true;
        }
        return false;
    }

    let mut named = eligible.clone().filter(|d| named_lan(d)).peekable();
    let lan = if named.peek().is_some() {
        unique(named)
    } else if uplink.is_some() {
        let connected: HashSet<_> = routes
            .iter()
            .filter(|r| directly_connected(r))
            .map(|r| r.out_iface.as_str())
            .collect();
        unique(eligible.filter(|d| connected.contains(d.name.as_str())))
    } else {
        None
    };
    if let Some(lan) = lan {
        config.tc_lan_ifaces.push(lan.name.clone());
        if let Some(wan) = uplink.filter(|d| ethernet(d) || d.hardware_type == libc::ARPHRD_PPP) {
            config.tc_wan_ifaces.push(wan.name.clone());
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn link(name: &str, kind: &str) -> Link {
        Link {
            name: name.into(),
            kind: kind.into(),
            hardware_type: libc::ARPHRD_ETHER,
            mac: vec![0; 6],
            operstate: "up".into(),
            ..Default::default()
        }
    }

    fn route(name: &str, prefix_len: u32) -> RouteReading {
        RouteReading {
            table_id: 254,
            out_iface: name.into(),
            dst_ip: vec![0; 4],
            prefix_len,
            ..Default::default()
        }
    }

    #[test]
    fn pppoe_skips_numbered_modem_proxy_tunnel_and_enslaved_ports() {
        let mut links = [
            link("dae0", "netkit"),
            link("veth0", "veth"),
            link("eno3", ""),
            link("eno4", ""),
            Link {
                master_ifindex: 7,
                ..link("lan0", "")
            },
            Link {
                hardware_type: libc::ARPHRD_PPP,
                mac: vec![],
                operstate: "unknown".into(),
                ..link("ppp0", "ppp")
            },
            link("tun0", "tun"),
        ];
        let routes = [
            route("ppp0", 0),
            route("eno3", 24),
            route("eno4", 24),
            route("dae0", 24),
            route("veth0", 24),
            route("tun0", 24),
        ];
        for _ in 0..2 {
            let mut config = EbpfConfig::default();
            assert!(!choose(
                &mut config,
                &links,
                &routes,
                true,
                "Id Address Device\n00007B00 02:00:00:00:00:02  eno4\n"
            ));
            assert_eq!(config.tc_lan_ifaces, ["eno3"]);
            assert_eq!(config.tc_wan_ifaces, ["ppp0"]);
            links.reverse();
        }
        let mut unresolved = EbpfConfig::default();
        assert!(!choose(&mut unresolved, &links, &routes, true, ""));
        assert!(unresolved.tc_lan_ifaces.is_empty() && unresolved.tc_wan_ifaces.is_empty());
    }

    #[test]
    fn router_does_not_fall_back_to_a_default_route_or_guess_between_lans() {
        let links = [
            link("wan0", ""),
            link("wan1", ""),
            link("lan0", ""),
            link("lan1", ""),
        ];
        let routes = [route("wan0", 0), route("wan1", 0), route("wan1", 24)];
        for size in [2, 4] {
            let mut config = EbpfConfig::default();
            assert!(!choose(&mut config, &links[..size], &routes, true, ""));
            assert!(config.tc_lan_ifaces.is_empty() && config.tc_wan_ifaces.is_empty());
        }
        let mut config = EbpfConfig::default();
        assert!(!choose(&mut config, &links[..3], &routes, true, ""));
        assert_eq!(config.tc_lan_ifaces, ["lan0"]);
        assert_eq!(config.tc_wan_ifaces, ["wan0"]);
    }

    #[test]
    fn single_homed_namespace_can_inherit_forwarding() {
        let mut links = [
            Link {
                hardware_type: libc::ARPHRD_LOOPBACK,
                ..link("lo", "")
            },
            link("eth0", "veth"),
        ];
        let routes = [route("eth0", 0)];
        let mut host = EbpfConfig::default();
        assert!(choose(&mut host, &links, &routes, true, ""));
        assert_eq!(host.tc_lan_ifaces, ["eth0"]);
        links[1].kind = "netkit".into();
        let mut proxy = EbpfConfig::default();
        assert!(!choose(&mut proxy, &links, &routes, true, ""));
        assert!(proxy.tc_lan_ifaces.is_empty());
    }

    #[test]
    fn connected_ipv6_lan_and_ordinary_host_use_opposite_directions() {
        let links = [link("eth0", ""), link("br0", "bridge"), link("eth1", "")];
        let routes = [
            route("eth0", 0),
            RouteReading {
                dst_ip: "2001:db8::"
                    .parse::<std::net::Ipv6Addr>()
                    .unwrap()
                    .octets()
                    .to_vec(),
                ..route("br0", 64)
            },
            RouteReading {
                dst_ip: "fe80::"
                    .parse::<std::net::Ipv6Addr>()
                    .unwrap()
                    .octets()
                    .to_vec(),
                ..route("eth1", 64)
            },
            route("eth1", 32),
        ];
        let mut router = EbpfConfig::default();
        assert!(!choose(&mut router, &links, &routes, true, ""));
        assert_eq!(router.tc_lan_ifaces, ["br0"]);
        assert_eq!(router.tc_wan_ifaces, ["eth0"]);
        let mut host = EbpfConfig::default();
        assert!(choose(&mut host, &links, &routes, false, ""));
        assert_eq!(host.tc_lan_ifaces, ["eth0"]);
        assert!(host.tc_wan_ifaces.is_empty());
    }
}
