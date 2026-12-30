use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    fmt::{self, Write},
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    str::FromStr,
};

use super::INVALID;

#[derive(Clone, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct Config {
    pub rules: Vec<Rule>,
    pub forwards: Vec<Forward>,
    pub allowlist: Vec<Address>,
    pub denylist: Vec<Address>,
}

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct Rule {
    chain: Chain,
    action: Verdict,
    protocol: Protocol,
    source: Option<Address>,
    destination: Option<Address>,
    port: Option<u16>,
}

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct Forward {
    ingress: String,
    protocol: Protocol,
    listen_port: u16,
    destination: IpAddr,
    destination_port: u16,
}

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Chain {
    Input,
    Forward,
    Output,
}

impl Chain {
    fn name(self) -> &'static str {
        match self {
            Self::Input => "input",
            Self::Forward => "forward",
            Self::Output => "output",
        }
    }
}

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Verdict {
    Accept,
    Drop,
    Reject,
}

impl Verdict {
    fn name(self) -> &'static str {
        match self {
            Self::Accept => "accept",
            Self::Drop => "drop",
            Self::Reject => "reject",
        }
    }
}

#[derive(Clone, Copy, Deserialize, Serialize, PartialOrd, Ord, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Protocol {
    Any,
    Tcp,
    Udp,
}

impl Protocol {
    fn name(self) -> &'static str {
        match self {
            Self::Any => "any",
            Self::Tcp => "tcp",
            Self::Udp => "udp",
        }
    }
}

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(try_from = "String", into = "String")]
pub(super) struct Address {
    ip: IpAddr,
    prefix: u8,
}

impl TryFrom<String> for Address {
    type Error = &'static str;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        let (literal, prefix) = match value.split_once('/') {
            Some((ip, prefix)) => (ip, Some(prefix.parse::<u8>().map_err(|_| INVALID)?)),
            None => (value.as_str(), None),
        };
        let ip = IpAddr::from_str(literal).map_err(|_| INVALID)?;
        let prefix = prefix.unwrap_or(if ip.is_ipv4() { 32 } else { 128 });
        let ip = match ip {
            IpAddr::V4(ip) if prefix <= 32 => {
                let mask = u32::MAX.checked_shl(u32::from(32 - prefix)).unwrap_or(0);
                IpAddr::V4(Ipv4Addr::from(u32::from(ip) & mask))
            }
            IpAddr::V6(ip) if prefix <= 128 => {
                let mask = u128::MAX.checked_shl(u32::from(128 - prefix)).unwrap_or(0);
                IpAddr::V6(Ipv6Addr::from(u128::from(ip) & mask))
            }
            _ => return Err(INVALID),
        };
        Ok(Self { ip, prefix })
    }
}

impl fmt::Display for Address {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.ip.fmt(f)?;
        if self.prefix < if self.ip.is_ipv4() { 32 } else { 128 } {
            write!(f, "/{}", self.prefix)?;
        }
        Ok(())
    }
}

impl From<Address> for String {
    fn from(value: Address) -> Self {
        value.to_string()
    }
}

impl Config {
    pub(super) fn validate(&self) -> Result<(), &'static str> {
        if self.rules.len() > 128
            || self.forwards.len() > 32
            || self.allowlist.len() > 128
            || self.denylist.len() > 128
        {
            return Err(INVALID);
        }
        for rule in &self.rules {
            if rule.port == Some(0) || (rule.port.is_some() && rule.protocol == Protocol::Any) {
                return Err(INVALID);
            }
            if let (Some(src), Some(dst)) = (rule.source, rule.destination) {
                if src.ip.is_ipv4() != dst.ip.is_ipv4() {
                    return Err(INVALID);
                }
            }
        }
        let mut sockets = BTreeSet::new();
        for forward in &self.forwards {
            if forward.ingress.is_empty()
                || forward.ingress.len() >= libc::IFNAMSIZ
                || !forward
                    .ingress
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
                || forward.protocol == Protocol::Any
                || forward.listen_port == 0
                || forward.destination_port == 0
                || forward.destination.is_unspecified()
                || forward.destination.is_multicast()
                || !sockets.insert((
                    &forward.ingress,
                    forward.protocol,
                    forward.destination.is_ipv4(),
                    forward.listen_port,
                ))
            {
                return Err(INVALID);
            }
        }
        Ok(())
    }

    pub(super) fn render(&self, marker: &str) -> String {
        // marker is an internally generated hexadecimal identifier, never a request parameter.
        let mut text = format!("create table inet pilotd {{ comment \"pilotd:{marker}\"; }}\n");
        for verdict in [Verdict::Drop, Verdict::Reject] {
            if self.rules.iter().any(|rule| rule.action == verdict)
                || (verdict == Verdict::Drop && !self.denylist.is_empty())
            {
                writeln!(
                    text,
                    "add limit inet pilotd {}_log {{ rate 5/second burst 10 packets; }}",
                    verdict.name()
                )
                .expect("append to String");
            }
        }
        let sets = [
            ("allow4", "ip", &self.allowlist, Verdict::Accept),
            ("allow6", "ip6", &self.allowlist, Verdict::Accept),
            ("deny4", "ip", &self.denylist, Verdict::Drop),
            ("deny6", "ip6", &self.denylist, Verdict::Drop),
        ];
        let mut active_sets = Vec::new();
        for (set, family, addresses, verdict) in sets {
            let elements: BTreeSet<_> = addresses
                .iter()
                .filter(|address| address.ip.is_ipv4() == (family == "ip"))
                .map(ToString::to_string)
                .collect();
            if elements.is_empty() {
                continue;
            }
            let kind = if family == "ip" {
                "ipv4_addr"
            } else {
                "ipv6_addr"
            };
            let elements = elements.into_iter().collect::<Vec<_>>().join(", ");
            writeln!(
                text,
                "add set inet pilotd {set} {{ type {kind}; flags interval; auto-merge; elements = {{ {elements} }}; }}"
            )
            .expect("append to String");
            active_sets.push((set, family, verdict));
        }
        for chain in [Chain::Input, Chain::Forward, Chain::Output] {
            let apply_sets = chain != Chain::Output && !active_sets.is_empty();
            if !apply_sets && !self.rules.iter().any(|rule| rule.chain == chain) {
                continue;
            }
            let name = chain.name();
            writeln!(
                text,
                "add chain inet pilotd {name} {{ type filter hook {name} priority -5; policy accept; }}"
            )
            .expect("append to String");
            if apply_sets {
                for (set, family, verdict) in &active_sets {
                    append_verdict(
                        &mut text,
                        name,
                        &format!("{family} saddr @{set} "),
                        *verdict,
                    );
                }
            }
            for rule in self.rules.iter().filter(|rule| rule.chain == chain) {
                let mut matches = String::new();
                for (address, field) in [(rule.source, "saddr"), (rule.destination, "daddr")] {
                    if let Some(address) = address {
                        let family = if address.ip.is_ipv4() { "ip" } else { "ip6" };
                        write!(matches, "{family} {field} {address} ").expect("append to String");
                    }
                }
                let protocol = rule.protocol.name();
                if let Some(port) = rule.port {
                    write!(matches, "{protocol} dport {port} ").expect("append to String");
                } else if rule.protocol != Protocol::Any {
                    write!(matches, "meta l4proto {protocol} ").expect("append to String");
                }
                append_verdict(&mut text, name, &matches, rule.action);
            }
        }
        if !self.forwards.is_empty() {
            text.push_str("add chain inet pilotd prerouting { type nat hook prerouting priority -95; policy accept; }\n");
        }
        for forward in &self.forwards {
            let ingress = &forward.ingress;
            let protocol = forward.protocol.name();
            let port = forward.listen_port;
            let destination_port = forward.destination_port;
            let (network, family, destination) = match forward.destination {
                IpAddr::V4(ip) => ("ipv4", "ip", ip.to_string()),
                IpAddr::V6(ip) => ("ipv6", "ip6", format!("[{ip}]")),
            };
            writeln!(
                text,
                "add rule inet pilotd prerouting iifname \"{ingress}\" meta nfproto {network} fib daddr type local {protocol} dport {port} counter dnat {family} to {destination}:{destination_port}"
            )
            .expect("append to String");
        }
        text
    }
}

fn append_verdict(text: &mut String, chain: &str, matches: &str, verdict: Verdict) {
    let name = verdict.name();
    if verdict != Verdict::Accept {
        // A separate logging rule keeps the verdict in effect after the log limit is reached.
        writeln!(
            text,
            "add rule inet pilotd {chain} {matches}limit name \"{name}_log\" log prefix \"pilotd-{name} \""
        )
        .expect("append to String");
    }
    writeln!(text, "add rule inet pilotd {chain} {matches}counter {name}")
        .expect("append to String");
}
