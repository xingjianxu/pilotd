use thiserror::Error;
use tonic::metadata::MetadataMap;
use tonic::Status;

use crate::v1::{
    metric_sample, telemetry_frame, DataQuality, FlowEntry, FlowSnapshot, HelloReq, MetricSample,
    NeighborEntry, RouteEntry, TelemetryFrame, TopologySnapshot, WireGuardPeer,
};
use crate::{
    MAX_LOSS_PPM, MAX_SUPPORTED_PROTOCOL_VERSION, META_CONN_ID, META_NODE_ID,
    MIN_SUPPORTED_PROTOCOL_VERSION, SESSION_ID_LEN,
};

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ProtocolError {
    #[error("unsupported protocol version {got} (supported {min}..={max})")]
    UnsupportedProtocolVersion { got: u32, min: u32, max: u32 },
    #[error("invalid field '{field}': {reason}")]
    InvalidField { field: &'static str, reason: String },
    #[error("missing required metadata '{0}'")]
    MissingMetadata(&'static str),
}

impl crate::v1::SystemLogFilter {
    pub fn valid(&self) -> bool {
        matches!(
            self.category.as_str(),
            "" | "alert" | "host" | "login" | "oom" | "service"
        ) && self.max_priority.is_none_or(|p| p <= 7)
    }

    pub fn accepts(&self, category: &str, priority: u32) -> bool {
        (self.category.is_empty()
            || self.category == category
            || (self.category == "alert" && priority <= 4))
            && priority <= self.max_priority.unwrap_or(7)
    }
}

/// Accept only a complete system service name, with optional escaped bytes.
/// Uninstantiated templates are for listing only.
pub fn valid_systemd_service_name(name: &str, allow_template: bool) -> bool {
    let Some(stem) = name.strip_suffix(".service") else {
        return false;
    };
    if name.len() > 255 || stem.is_empty() || stem.starts_with('@') {
        return false;
    }
    if let Some((_, instance)) = stem.split_once('@') {
        if instance.contains('@') || (!allow_template && instance.is_empty()) {
            return false;
        }
    }

    let mut bytes = stem.as_bytes().iter().copied();
    while let Some(byte) = bytes.next() {
        match byte {
            b'\\' => {
                if bytes.next() != Some(b'x')
                    || !bytes.next().is_some_and(|b| b.is_ascii_hexdigit())
                    || !bytes.next().is_some_and(|b| b.is_ascii_hexdigit())
                {
                    return false;
                }
            }
            b if b.is_ascii_alphanumeric() || b":_.-@".contains(&b) => {}
            _ => return false,
        }
    }
    true
}

impl ProtocolError {
    pub fn into_status(self) -> Status {
        match self {
            ProtocolError::UnsupportedProtocolVersion { .. } => {
                Status::failed_precondition(self.to_string())
            }
            ProtocolError::InvalidField { .. } => Status::invalid_argument(self.to_string()),
            ProtocolError::MissingMetadata(_) => Status::unauthenticated(self.to_string()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamBinding {
    pub node_id: String,
    pub conn_id: String,
}

pub fn validate_protocol_version(version: u32) -> Result<(), ProtocolError> {
    if !(MIN_SUPPORTED_PROTOCOL_VERSION..=MAX_SUPPORTED_PROTOCOL_VERSION).contains(&version) {
        return Err(ProtocolError::UnsupportedProtocolVersion {
            got: version,
            min: MIN_SUPPORTED_PROTOCOL_VERSION,
            max: MAX_SUPPORTED_PROTOCOL_VERSION,
        });
    }
    Ok(())
}

pub fn validate_session_id(field: &'static str, session_id: &[u8]) -> Result<(), ProtocolError> {
    if session_id.len() != SESSION_ID_LEN {
        return Err(ProtocolError::InvalidField {
            field,
            reason: format!("expected {SESSION_ID_LEN} bytes, got {}", session_id.len()),
        });
    }
    Ok(())
}

pub fn validate_compact_ip(
    field: &'static str,
    ip: &[u8],
    allow_empty: bool,
) -> Result<(), ProtocolError> {
    match ip.len() {
        0 if allow_empty => Ok(()),
        4 | 16 => Ok(()),
        n => Err(ProtocolError::InvalidField {
            field,
            reason: format!("compact IP must be 4 or 16 bytes, got {n}"),
        }),
    }
}

pub fn validate_mac(
    field: &'static str,
    mac: &[u8],
    allow_empty: bool,
) -> Result<(), ProtocolError> {
    match mac.len() {
        0 if allow_empty => Ok(()),
        6 => Ok(()),
        n => Err(ProtocolError::InvalidField {
            field,
            reason: format!("MAC must be 6 bytes, got {n}"),
        }),
    }
}

pub fn validate_wg_pubkey(field: &'static str, key: &[u8]) -> Result<(), ProtocolError> {
    if key.len() != 32 {
        return Err(ProtocolError::InvalidField {
            field,
            reason: format!("WireGuard public key must be 32 bytes, got {}", key.len()),
        });
    }
    Ok(())
}

pub fn validate_stream_binding(metadata: &MetadataMap) -> Result<StreamBinding, ProtocolError> {
    let node_id = metadata
        .get(META_NODE_ID)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or(ProtocolError::MissingMetadata(META_NODE_ID))?
        .to_string();
    let conn_id = metadata
        .get(META_CONN_ID)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or(ProtocolError::MissingMetadata(META_CONN_ID))?
        .to_string();
    Ok(StreamBinding { node_id, conn_id })
}

pub fn validate_hello_req(req: &HelloReq) -> Result<(), ProtocolError> {
    validate_protocol_version(req.protocol_version)?;
    let trimmed = req.node_id.trim();
    if trimmed.is_empty() || trimmed != req.node_id {
        return Err(ProtocolError::InvalidField {
            field: "hello.node_id",
            reason: "must be non-empty with no leading/trailing whitespace".into(),
        });
    }
    validate_session_id("hello.session_id", &req.session_id)?;
    if req.local_first_seq == 0 && req.local_last_seq > 0 {
        return Err(ProtocolError::InvalidField {
            field: "hello.local_first_seq",
            reason: "must be >= 1 when local_last_seq > 0".into(),
        });
    }
    if req.local_first_seq > 0 && req.local_last_seq < req.local_first_seq {
        return Err(ProtocolError::InvalidField {
            field: "hello.local_last_seq",
            reason: "must be >= local_first_seq when local_first_seq > 0".into(),
        });
    }
    if req.local_last_seq > 0 && req.local_last_seq > req.last_assigned_seq {
        return Err(ProtocolError::InvalidField {
            field: "hello.local_last_seq",
            reason: "must be <= last_assigned_seq".into(),
        });
    }
    Ok(())
}

pub fn validate_metric_sample(sample: &MetricSample) -> Result<(), ProtocolError> {
    if sample.metric_id.trim().is_empty() {
        return Err(ProtocolError::InvalidField {
            field: "sample.metric_id",
            reason: "must be non-empty".into(),
        });
    }
    let quality =
        DataQuality::try_from(sample.quality).map_err(|_| ProtocolError::InvalidField {
            field: "sample.quality",
            reason: format!("unknown DataQuality discriminant: {}", sample.quality),
        })?;
    if quality == DataQuality::NoData && sample.value.is_some() {
        return Err(ProtocolError::InvalidField {
            field: "sample.value",
            reason: "must be unset when quality is DATA_QUALITY_NO_DATA".into(),
        });
    }
    if quality == DataQuality::Ok && sample.value.is_none() {
        return Err(ProtocolError::InvalidField {
            field: "sample.value",
            reason: "must be set when quality is DATA_QUALITY_OK".into(),
        });
    }
    match sample.value.as_ref() {
        Some(metric_sample::Value::GaugeValue(v)) if !v.is_finite() => {
            return Err(ProtocolError::InvalidField {
                field: "sample.gauge_value",
                reason: "must be finite".into(),
            });
        }
        Some(metric_sample::Value::RateValue(r))
            if !r.value_per_sec.is_finite() || !r.peak_per_sec.is_finite() =>
        {
            return Err(ProtocolError::InvalidField {
                field: "sample.rate_value",
                reason: "rate fields must be finite".into(),
            });
        }
        Some(metric_sample::Value::RatioValue(r)) => {
            if let Some(ppm) = r.loss_ppm {
                if ppm > MAX_LOSS_PPM {
                    return Err(ProtocolError::InvalidField {
                        field: "sample.ratio_value.loss_ppm",
                        reason: format!("exceeds {MAX_LOSS_PPM}: {ppm}"),
                    });
                }
                if r.denominator == 0 {
                    return Err(ProtocolError::InvalidField {
                        field: "sample.ratio_value.loss_ppm",
                        reason: "must be unset when denominator is 0".into(),
                    });
                }
            }
        }
        Some(metric_sample::Value::TrafficDelta(td)) => {
            validate_compact_ip("sample.traffic_delta.client_ip", &td.client_ip, true)?;
            validate_mac("sample.traffic_delta.client_mac", &td.client_mac, true)?;
        }
        _ => {}
    }
    Ok(())
}

pub fn validate_topology_snapshot(topo: &TopologySnapshot) -> Result<(), ProtocolError> {
    if topo.chunk_total > 0 && topo.chunk_index >= topo.chunk_total {
        return Err(ProtocolError::InvalidField {
            field: "topology.chunk_index",
            reason: format!(
                "chunk_index {} must be < chunk_total {}",
                topo.chunk_index, topo.chunk_total
            ),
        });
    }
    for iface in &topo.interfaces {
        validate_mac("interface.mac", &iface.mac, true)?;
    }
    for r in &topo.routes {
        validate_route(r)?;
    }
    for n in &topo.neighbors {
        validate_neighbor(n)?;
    }
    for wg in &topo.wg_peers {
        validate_wg_peer(wg)?;
    }
    Ok(())
}

fn validate_route(r: &RouteEntry) -> Result<(), ProtocolError> {
    validate_compact_ip("route.dst_ip", &r.dst_ip, false)?;
    validate_compact_ip("route.gateway_ip", &r.gateway_ip, true)?;
    let max_prefix = if r.dst_ip.len() == 4 { 32 } else { 128 };
    if r.prefix_len > max_prefix {
        return Err(ProtocolError::InvalidField {
            field: "route.prefix_len",
            reason: format!("exceeds {max_prefix}: {}", r.prefix_len),
        });
    }
    Ok(())
}

fn validate_neighbor(n: &NeighborEntry) -> Result<(), ProtocolError> {
    validate_compact_ip("neighbor.ip", &n.ip, false)?;
    validate_mac("neighbor.mac", &n.mac, true)?;
    Ok(())
}

fn validate_wg_peer(wg: &WireGuardPeer) -> Result<(), ProtocolError> {
    validate_wg_pubkey("wg_peer.public_key", &wg.public_key)?;
    validate_compact_ip("wg_peer.endpoint_ip", &wg.endpoint_ip, true)?;
    Ok(())
}

pub fn validate_telemetry_frame(frame: &TelemetryFrame) -> Result<(), ProtocolError> {
    validate_session_id("telemetry.session_id", &frame.session_id)?;
    match frame.body.as_ref() {
        Some(telemetry_frame::Body::Batch(batch_frame)) => {
            if batch_frame.seq == 0 {
                return Err(ProtocolError::InvalidField {
                    field: "telemetry.batch.seq",
                    reason: "must be >= 1".into(),
                });
            }
            let batch = batch_frame
                .batch
                .as_ref()
                .ok_or(ProtocolError::InvalidField {
                    field: "telemetry.batch.batch",
                    reason: "must be present".into(),
                })?;
            for s in &batch.samples {
                validate_metric_sample(s)?;
            }
            for topo in &batch.topologies {
                validate_topology_snapshot(topo)?;
            }
            Ok(())
        }
        Some(telemetry_frame::Body::Realtime(batch)) => {
            if !batch.topologies.is_empty() {
                return Err(ProtocolError::InvalidField {
                    field: "telemetry.realtime",
                    reason: "topology requires regular telemetry".into(),
                });
            }
            batch.samples.iter().try_for_each(validate_metric_sample)
        }
        Some(telemetry_frame::Body::Gap(gap)) => {
            if gap.first_seq == 0 || gap.last_seq < gap.first_seq {
                return Err(ProtocolError::InvalidField {
                    field: "telemetry.gap",
                    reason: "gap range must satisfy 1 <= first_seq <= last_seq".into(),
                });
            }
            Ok(())
        }
        None => Err(ProtocolError::InvalidField {
            field: "telemetry.body",
            reason: "must contain batch or gap".into(),
        }),
    }
}

pub fn validate_flow_snapshot(snap: &FlowSnapshot) -> Result<(), ProtocolError> {
    validate_session_id("flow.session_id", &snap.session_id)?;
    for entry in &snap.entries {
        validate_flow_entry(entry)?;
    }
    for c in &snap.client_active_flows {
        validate_compact_ip("flow.client_active_flows.client_ip", &c.client_ip, false)?;
    }
    Ok(())
}

fn validate_flow_entry(entry: &FlowEntry) -> Result<(), ProtocolError> {
    validate_compact_ip("flow.entry.src_ip", &entry.src_ip, false)?;
    validate_compact_ip("flow.entry.dst_ip", &entry.dst_ip, false)?;
    validate_compact_ip("flow.entry.nat_src_ip", &entry.nat_src_ip, true)?;
    validate_compact_ip("flow.entry.nat_dst_ip", &entry.nat_dst_ip, true)?;
    for (field, port) in [
        ("flow.entry.src_port", entry.src_port),
        ("flow.entry.dst_port", entry.dst_port),
        ("flow.entry.nat_src_port", entry.nat_src_port),
        ("flow.entry.nat_dst_port", entry.nat_dst_port),
    ] {
        if port > u16::MAX as u32 {
            return Err(ProtocolError::InvalidField {
                field,
                reason: format!("port exceeds {}: {port}", u16::MAX),
            });
        }
    }
    if entry.proto > u8::MAX as u32 {
        return Err(ProtocolError::InvalidField {
            field: "flow.entry.proto",
            reason: format!("IP protocol exceeds {}: {}", u8::MAX, entry.proto),
        });
    }
    Ok(())
}
