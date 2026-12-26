use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::{Arc, Mutex};

use pilotd_proto::v1::{CoverageState, TrafficDirection};

pub const DEFAULT_MAX_EVIDENCE_TTL_SECS: u32 = 300;
pub const DEFAULT_MAX_TOTAL_EVIDENCE_ENTRIES: usize = 4_096;
pub const DEFAULT_MAX_ENTRIES_PER_SCOPE: usize = 512;
pub const DEFAULT_TOP_N_DOMAINS: usize = 50;

const MAX_DNS_NAME_LEN: usize = 253;
const MAX_DNS_PTR_HOPS: usize = 16;
const MAX_CNAME_HOPS: usize = 8;
const TLS_EXT_SERVER_NAME: u16 = 0x0000;
const TLS_EXT_ENCRYPTED_CLIENT_HELLO: u16 = 0xfe0d;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum EvidenceSource {
    None,
    DnsAnswer,
    TlsSni,
}

impl EvidenceSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::DnsAnswer => "dns_answer",
            Self::TlsSni => "tls_sni",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnattributedReason {
    None,
    NoEvidence,
    Expired,
    SharedIp,
    EncryptedDns,
    Ech,
    Quic,
    ProxyReuse,
}

impl UnattributedReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::NoEvidence => "no_evidence",
            Self::Expired => "expired",
            Self::SharedIp => "shared_ip",
            Self::EncryptedDns => "encrypted_dns",
            Self::Ech => "ech",
            Self::Quic => "quic",
            Self::ProxyReuse => "proxy_reuse",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DnsAnswerEvidence {
    pub query_domain: String,
    pub answers: Vec<(IpAddr, u32)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TlsHelloOutcome {
    Sni(String),
    EncryptedClientHello,
    NotApplicable,
}

pub fn normalize_domain(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_end_matches('.');
    if trimmed.is_empty() || trimmed.len() > MAX_DNS_NAME_LEN {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    for label in lower.split('.') {
        if label.is_empty() || label.len() > 63 {
            return None;
        }
        if label.starts_with('-') || label.ends_with('-') {
            return None;
        }
        if !label
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        {
            return None;
        }
    }
    Some(lower)
}

fn read_dns_name(packet: &[u8], start: usize) -> Option<(String, usize)> {
    let mut pos = start;
    let mut end_pos = None;
    let mut hops = 0usize;
    let mut labels: Vec<String> = Vec::new();
    let mut total_len = 0usize;

    loop {
        if pos >= packet.len() {
            return None;
        }
        let len = packet[pos];
        if (len & 0xC0) == 0xC0 {
            if pos + 1 >= packet.len() || hops >= MAX_DNS_PTR_HOPS {
                return None;
            }
            let offset = (((len & 0x3F) as usize) << 8) | (packet[pos + 1] as usize);
            if offset >= packet.len() {
                return None;
            }
            if end_pos.is_none() {
                end_pos = Some(pos + 2);
            }
            pos = offset;
            hops += 1;
            continue;
        }
        if (len & 0xC0) != 0 {
            return None;
        }
        if len == 0 {
            if end_pos.is_none() {
                end_pos = Some(pos + 1);
            }
            break;
        }
        let l = len as usize;
        pos += 1;
        if pos + l > packet.len() {
            return None;
        }
        total_len += l + usize::from(!labels.is_empty());
        if total_len > MAX_DNS_NAME_LEN {
            return None;
        }
        let seg = std::str::from_utf8(&packet[pos..pos + l]).ok()?;
        labels.push(seg.to_ascii_lowercase());
        pos += l;
    }

    let name = labels.join(".");
    Some((name, end_pos?))
}

/// Parses a DNS response wire packet and returns sanitized `(domain, [(ip, ttl)])` evidence.
/// Raw wire bytes are never formatted or logged.
pub fn parse_dns_response(packet: &[u8]) -> Option<DnsAnswerEvidence> {
    if packet.len() < 12 {
        return None;
    }
    let flags = u16::from_be_bytes([packet[2], packet[3]]);
    let qr = (flags & 0x8000) != 0;
    let rcode = flags & 0x000F;
    if !qr || rcode != 0 {
        return None;
    }
    let qdcount = u16::from_be_bytes([packet[4], packet[5]]) as usize;
    let ancount = u16::from_be_bytes([packet[6], packet[7]]) as usize;
    if qdcount == 0 || ancount == 0 {
        return None;
    }

    let mut pos = 12usize;
    let (qname_raw, next_pos) = read_dns_name(packet, pos)?;
    pos = next_pos;
    if pos + 4 > packet.len() {
        return None;
    }
    pos += 4; // qtype + qclass
    for _ in 1..qdcount {
        let (_, np) = read_dns_name(packet, pos)?;
        if np + 4 > packet.len() {
            return None;
        }
        pos = np + 4;
    }

    let query_domain = normalize_domain(&qname_raw)?;
    let mut cname_edges: HashMap<String, String> = HashMap::new();
    let mut raw_addrs: Vec<(String, IpAddr, u32)> = Vec::new();

    for _ in 0..ancount {
        let (owner_raw, np) = read_dns_name(packet, pos)?;
        pos = np;
        if pos + 10 > packet.len() {
            return None;
        }
        let rtype = u16::from_be_bytes([packet[pos], packet[pos + 1]]);
        let rclass = u16::from_be_bytes([packet[pos + 2], packet[pos + 3]]);
        let ttl = u32::from_be_bytes([
            packet[pos + 4],
            packet[pos + 5],
            packet[pos + 6],
            packet[pos + 7],
        ]);
        let rdlen = u16::from_be_bytes([packet[pos + 8], packet[pos + 9]]) as usize;
        pos += 10;
        if pos + rdlen > packet.len() {
            return None;
        }
        if rclass == 1 {
            if let Some(owner) = normalize_domain(&owner_raw) {
                match rtype {
                    1 if rdlen == 4 => {
                        let ip = Ipv4Addr::new(
                            packet[pos],
                            packet[pos + 1],
                            packet[pos + 2],
                            packet[pos + 3],
                        );
                        raw_addrs.push((owner, IpAddr::V4(ip), ttl));
                    }
                    28 if rdlen == 16 => {
                        let octets: [u8; 16] = packet[pos..pos + 16].try_into().ok()?;
                        raw_addrs.push((owner, IpAddr::V6(Ipv6Addr::from(octets)), ttl));
                    }
                    5 => {
                        if let Some((target_raw, _)) = read_dns_name(packet, pos) {
                            if let Some(target) = normalize_domain(&target_raw) {
                                cname_edges.insert(owner, target);
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        pos += rdlen;
    }

    let mut allowed_owners = BTreeSet::new();
    let mut cur = query_domain.clone();
    allowed_owners.insert(cur.clone());
    for _ in 0..MAX_CNAME_HOPS {
        if let Some(next) = cname_edges.get(&cur) {
            if !allowed_owners.insert(next.clone()) {
                break;
            }
            cur = next.clone();
        } else {
            break;
        }
    }

    let answers: Vec<(IpAddr, u32)> = raw_addrs
        .into_iter()
        .filter(|(owner, _, _)| allowed_owners.contains(owner))
        .map(|(_, ip, ttl)| (ip, ttl))
        .collect();

    if answers.is_empty() {
        return None;
    }
    Some(DnsAnswerEvidence {
        query_domain,
        answers,
    })
}

/// Parses a TLS ClientHello record to extract SNI or detect ECH (RFC 9849).
/// When ECH is present, inner domain MUST NOT be inferred.
pub fn parse_tls_client_hello(record: &[u8]) -> TlsHelloOutcome {
    if record.len() < 9 || record[0] != 0x16 {
        return TlsHelloOutcome::NotApplicable;
    }
    let rec_len = u16::from_be_bytes([record[3], record[4]]) as usize;
    if 5 + rec_len > record.len() {
        return TlsHelloOutcome::NotApplicable;
    }
    let hs = &record[5..5 + rec_len];
    if hs.len() < 4 || hs[0] != 0x01 {
        return TlsHelloOutcome::NotApplicable;
    }
    let hs_len = ((hs[1] as usize) << 16) | ((hs[2] as usize) << 8) | (hs[3] as usize);
    if 4 + hs_len > hs.len() {
        return TlsHelloOutcome::NotApplicable;
    }
    let body = &hs[4..4 + hs_len];
    if body.len() < 35 {
        return TlsHelloOutcome::NotApplicable;
    }
    let mut pos = 34usize; // legacy_version (2) + random (32)
    let sid_len = body[pos] as usize;
    pos += 1 + sid_len;
    if pos + 2 > body.len() {
        return TlsHelloOutcome::NotApplicable;
    }
    let cs_len = u16::from_be_bytes([body[pos], body[pos + 1]]) as usize;
    pos += 2 + cs_len;
    if pos + 1 > body.len() {
        return TlsHelloOutcome::NotApplicable;
    }
    let comp_len = body[pos] as usize;
    pos += 1 + comp_len;
    if pos + 2 > body.len() {
        return TlsHelloOutcome::NotApplicable;
    }
    let ext_total = u16::from_be_bytes([body[pos], body[pos + 1]]) as usize;
    pos += 2;
    if pos + ext_total > body.len() {
        return TlsHelloOutcome::NotApplicable;
    }
    let ext_end = pos + ext_total;
    let mut sni: Option<String> = None;

    while pos + 4 <= ext_end {
        let ext_type = u16::from_be_bytes([body[pos], body[pos + 1]]);
        let ext_len = u16::from_be_bytes([body[pos + 2], body[pos + 3]]) as usize;
        pos += 4;
        if pos + ext_len > ext_end {
            return TlsHelloOutcome::NotApplicable;
        }
        let ext_data = &body[pos..pos + ext_len];
        if ext_type == TLS_EXT_ENCRYPTED_CLIENT_HELLO {
            return TlsHelloOutcome::EncryptedClientHello;
        }
        if ext_type == TLS_EXT_SERVER_NAME && ext_data.len() >= 5 {
            let list_len = u16::from_be_bytes([ext_data[0], ext_data[1]]) as usize;
            if 2 + list_len <= ext_data.len() {
                let mut sp = 2usize;
                while sp + 3 <= 2 + list_len {
                    let name_type = ext_data[sp];
                    let name_len =
                        u16::from_be_bytes([ext_data[sp + 1], ext_data[sp + 2]]) as usize;
                    sp += 3;
                    if sp + name_len > 2 + list_len {
                        break;
                    }
                    if name_type == 0 {
                        if let Ok(raw) = std::str::from_utf8(&ext_data[sp..sp + name_len]) {
                            if let Some(norm) = normalize_domain(raw) {
                                sni = Some(norm);
                            }
                        }
                    }
                    sp += name_len;
                }
            }
        }
        pos += ext_len;
    }

    match sni {
        Some(d) => TlsHelloOutcome::Sni(d),
        None => TlsHelloOutcome::NotApplicable,
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct EvidenceScope {
    pub node_id: String,
    pub network_scope: String,
    pub client_ip: String,
    pub observation_point: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DomainEvidenceEntry {
    pub domain: String,
    pub source: EvidenceSource,
    pub observed_at_ms: i64,
    pub expires_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttributionDecision {
    pub domain: String,
    pub source: EvidenceSource,
    pub unattributed: UnattributedReason,
}

pub struct DomainEvidenceCache {
    max_ttl_ms: i64,
    max_entries_per_scope: usize,
    max_total_entries: usize,
    entries: HashMap<(EvidenceScope, IpAddr), Vec<DomainEvidenceEntry>>,
    total_entries: usize,
    pub evictions: u64,
}

impl DomainEvidenceCache {
    pub fn new(max_ttl_secs: u32, max_entries_per_scope: usize, max_total_entries: usize) -> Self {
        Self {
            max_ttl_ms: (max_ttl_secs.max(1) as i64) * 1_000,
            max_entries_per_scope: max_entries_per_scope.max(1),
            max_total_entries: max_total_entries.max(1),
            entries: HashMap::new(),
            total_entries: 0,
            evictions: 0,
        }
    }

    pub fn len(&self) -> usize {
        self.total_entries
    }

    pub fn is_empty(&self) -> bool {
        self.total_entries == 0
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.total_entries = 0;
    }

    pub fn record_dns_response(
        &mut self,
        scope: &EvidenceScope,
        ev: &DnsAnswerEvidence,
        observed_at_ms: i64,
    ) {
        for (ip, ttl_secs) in &ev.answers {
            let ttl_ms = ((*ttl_secs).max(1) as i64 * 1_000).min(self.max_ttl_ms);
            self.insert(
                scope.clone(),
                *ip,
                DomainEvidenceEntry {
                    domain: ev.query_domain.clone(),
                    source: EvidenceSource::DnsAnswer,
                    observed_at_ms,
                    expires_at_ms: observed_at_ms.saturating_add(ttl_ms),
                },
                observed_at_ms,
            );
        }
    }

    #[cfg(feature = "ebpf")]
    pub(crate) fn record_ech(&mut self, scope: EvidenceScope, peer: IpAddr, observed_at_ms: i64) {
        self.insert(
            scope,
            peer,
            DomainEvidenceEntry {
                domain: String::new(),
                source: EvidenceSource::None,
                observed_at_ms,
                expires_at_ms: observed_at_ms.saturating_add(self.max_ttl_ms),
            },
            observed_at_ms,
        );
    }

    pub fn record_tls_sni(
        &mut self,
        scope: &EvidenceScope,
        dst_ip: IpAddr,
        domain: &str,
        observed_at_ms: i64,
        ttl_secs: u32,
    ) {
        let Some(norm) = normalize_domain(domain) else {
            return;
        };
        let ttl_ms = (ttl_secs.max(1) as i64 * 1_000).min(self.max_ttl_ms);
        self.insert(
            scope.clone(),
            dst_ip,
            DomainEvidenceEntry {
                domain: norm,
                source: EvidenceSource::TlsSni,
                observed_at_ms,
                expires_at_ms: observed_at_ms.saturating_add(ttl_ms),
            },
            observed_at_ms,
        );
    }

    fn insert(
        &mut self,
        scope: EvidenceScope,
        ip: IpAddr,
        entry: DomainEvidenceEntry,
        now_ms: i64,
    ) {
        self.prune_expired(now_ms);
        let scope_count: usize = self
            .entries
            .iter()
            .filter(|((s, _), _)| s == &scope)
            .map(|(_, v)| v.len())
            .sum();
        if scope_count >= self.max_entries_per_scope {
            self.evict_oldest(Some(&scope));
        }
        while self.total_entries >= self.max_total_entries {
            self.evict_oldest(None);
        }

        let bucket = self.entries.entry((scope, ip)).or_default();
        if let Some(existing) = bucket
            .iter_mut()
            .find(|e| e.domain == entry.domain && e.source == entry.source)
        {
            existing.observed_at_ms = entry.observed_at_ms;
            existing.expires_at_ms = entry.expires_at_ms;
        } else {
            bucket.push(entry);
            self.total_entries += 1;
        }
    }

    fn prune_expired(&mut self, now_ms: i64) {
        let mut removed = 0usize;
        self.entries.retain(|_, list| {
            let before = list.len();
            list.retain(|e| e.expires_at_ms > now_ms);
            removed += before - list.len();
            !list.is_empty()
        });
        self.total_entries = self.total_entries.saturating_sub(removed);
    }

    fn evict_oldest(&mut self, only_scope: Option<&EvidenceScope>) {
        let target = self
            .entries
            .iter()
            .filter(|((s, _), _)| only_scope.is_none_or(|want| s == want))
            .flat_map(|(k, list)| {
                list.iter()
                    .enumerate()
                    .map(move |(idx, e)| (k.clone(), idx, e.observed_at_ms))
            })
            .min_by_key(|(_, _, ts)| *ts)
            .map(|(k, idx, _)| (k, idx));

        if let Some((key, idx)) = target {
            if let Some(list) = self.entries.get_mut(&key) {
                list.remove(idx);
                self.total_entries = self.total_entries.saturating_sub(1);
                self.evictions += 1;
                if list.is_empty() {
                    self.entries.remove(&key);
                }
            }
        }
    }

    pub fn attribute(
        &self,
        scope: &EvidenceScope,
        dst_ip: IpAddr,
        now_ms: i64,
        flags: InsufficientEvidenceFlags,
    ) -> AttributionDecision {
        if flags.encrypted_dns {
            return AttributionDecision {
                domain: "unknown".to_string(),
                source: EvidenceSource::None,
                unattributed: UnattributedReason::EncryptedDns,
            };
        }
        if flags.ech_detected {
            return AttributionDecision {
                domain: "unknown".to_string(),
                source: EvidenceSource::None,
                unattributed: UnattributedReason::Ech,
            };
        }
        if flags.quic_unobservable {
            return AttributionDecision {
                domain: "unknown".to_string(),
                source: EvidenceSource::None,
                unattributed: UnattributedReason::Quic,
            };
        }
        if flags.proxy_reuse {
            return AttributionDecision {
                domain: "unknown".to_string(),
                source: EvidenceSource::None,
                unattributed: UnattributedReason::ProxyReuse,
            };
        }

        let Some(list) = self.entries.get(&(scope.clone(), dst_ip)) else {
            return AttributionDecision {
                domain: "unknown".to_string(),
                source: EvidenceSource::None,
                unattributed: UnattributedReason::NoEvidence,
            };
        };

        let valid: Vec<&DomainEvidenceEntry> = list
            .iter()
            .filter(|e| e.observed_at_ms <= now_ms && e.expires_at_ms > now_ms)
            .collect();
        if valid.is_empty() {
            return AttributionDecision {
                domain: "unknown".to_string(),
                source: EvidenceSource::None,
                unattributed: UnattributedReason::Expired,
            };
        }

        if valid.iter().any(|e| e.source == EvidenceSource::None) {
            return AttributionDecision {
                domain: "unknown".into(),
                source: EvidenceSource::None,
                unattributed: UnattributedReason::Ech,
            };
        }
        let tls_domains: BTreeSet<&str> = valid
            .iter()
            .filter(|e| e.source == EvidenceSource::TlsSni)
            .map(|e| e.domain.as_str())
            .collect();
        if tls_domains.len() == 1 {
            return AttributionDecision {
                domain: tls_domains.into_iter().next().unwrap().to_string(),
                source: EvidenceSource::TlsSni,
                unattributed: UnattributedReason::None,
            };
        }
        if tls_domains.len() > 1 {
            return AttributionDecision {
                domain: "unknown".to_string(),
                source: EvidenceSource::None,
                unattributed: UnattributedReason::SharedIp,
            };
        }

        let dns_domains: BTreeSet<&str> = valid
            .iter()
            .filter(|e| e.source == EvidenceSource::DnsAnswer)
            .map(|e| e.domain.as_str())
            .collect();
        if dns_domains.len() == 1 {
            return AttributionDecision {
                domain: dns_domains.into_iter().next().unwrap().to_string(),
                source: EvidenceSource::DnsAnswer,
                unattributed: UnattributedReason::None,
            };
        }
        AttributionDecision {
            domain: "unknown".to_string(),
            source: EvidenceSource::None,
            unattributed: UnattributedReason::SharedIp,
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct InsufficientEvidenceFlags {
    pub encrypted_dns: bool,
    pub ech_detected: bool,
    pub quic_unobservable: bool,
    pub proxy_reuse: bool,
}

#[derive(Debug, Clone)]
pub struct DomainTrafficObservation {
    pub collected_at_ms: i64,
    pub scope: EvidenceScope,
    pub dst_ip: IpAddr,
    pub direction: TrafficDirection,
    pub bytes_delta: u64,
    pub metering_coverage: CoverageState,
    pub flags: InsufficientEvidenceFlags,
}

pub type SharedDomainObsQueue = Arc<Mutex<Vec<DomainTrafficObservation>>>;

pub fn new_shared_domain_obs_queue() -> SharedDomainObsQueue {
    Arc::new(Mutex::new(Vec::new()))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DomainRollupEntry {
    pub scope: String,
    pub observation_point: String,
    pub direction: String,
    pub domain: String,
    pub evidence: String,
    pub metering_coverage: String,
    pub bytes_delta: u64,
    pub estimated: bool,
}

/// Folds recognized domains beyond `top_n` into `other` (marked `estimated = true`).
/// `unknown` entries are kept strictly separate and never merged into `other`.
pub fn apply_top_n_other(rows: Vec<DomainRollupEntry>, top_n: usize) -> Vec<DomainRollupEntry> {
    let keep = top_n.max(1);
    let mut by_domain: BTreeMap<String, u64> = BTreeMap::new();
    for r in &rows {
        if r.domain != "unknown" && r.domain != "other" {
            *by_domain.entry(r.domain.clone()).or_insert(0) += r.bytes_delta;
        }
    }
    if by_domain.len() <= keep {
        return rows;
    }

    let mut ranked: Vec<(String, u64)> = by_domain.into_iter().collect();
    ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let kept: BTreeSet<String> = ranked.into_iter().take(keep).map(|(d, _)| d).collect();

    type RollupKey = (String, String, String, String, String, String);
    let mut out_map: BTreeMap<RollupKey, (u64, bool)> = BTreeMap::new();
    for r in rows {
        let is_tail = r.domain != "unknown" && r.domain != "other" && !kept.contains(&r.domain);
        let domain = if is_tail {
            "other".to_string()
        } else {
            r.domain
        };
        let evidence = if is_tail {
            "merged".to_string()
        } else {
            r.evidence
        };
        let estimated = r.estimated || is_tail;
        let key = (
            r.scope,
            r.observation_point,
            r.direction,
            domain,
            evidence,
            r.metering_coverage,
        );
        let entry = out_map.entry(key).or_insert((0, false));
        entry.0 = entry.0.saturating_add(r.bytes_delta);
        entry.1 |= estimated;
    }

    out_map
        .into_iter()
        .map(
            |(
                (scope, observation_point, direction, domain, evidence, metering_coverage),
                (bytes_delta, estimated),
            )| DomainRollupEntry {
                scope,
                observation_point,
                direction,
                domain,
                evidence,
                metering_coverage,
                bytes_delta,
                estimated,
            },
        )
        .collect()
}
