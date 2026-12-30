pub mod buffer;
mod cpu_detail;
mod process;
pub mod runner;
mod snapshot;
mod systemd;
mod terminal;

use std::fs;
use std::time::Duration;

use hyper_util::rt::TokioIo;
use pilotd_proto::dhcp_limits::MAX_RESPONSE_BYTES;
use pilotd_proto::v1::pilotd_service_client::PilotdServiceClient;
use pilotd_proto::v1::{
    AgentControl, CpuDetailSnapshot, CpuDetailStreamAck, DaeRequest, DaeResponse, DhcpRequest,
    DhcpResponse, DiskRequest, DiskResponse, FirewallRequest, FirewallResponse, FlowSnapshot,
    FlowStreamAck, HardwareAssetsRequest, HardwareAssetsResponse, HubControl, MetricAck,
    PackagesRequest, PackagesResponse, PortsRequest, PortsResponse, ProcessRequest,
    ProcessResponse, SystemdRequest, SystemdResponse, TelemetryFrame, UsersRequest, UsersResponse,
};
use pilotd_proto::{META_AUTHORIZATION, META_CONN_ID, META_NODE_ID};
use thiserror::Error;
use tokio::net::UnixStream;
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;
use tonic::metadata::MetadataValue;
use tonic::transport::{Certificate, Channel, ClientTlsConfig, Endpoint, Uri};
use tonic::{Request, Status, Streaming};
use tower::service_fn;

use crate::config::HubLinkConfig;

pub use runner::{TransportRunner, TransportStatus};

#[derive(Debug, Error)]
pub enum TransportError {
    #[error("configuration error: {0}")]
    Config(String),
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
    #[error("gRPC transport error: {0}")]
    Tonic(#[from] tonic::transport::Error),
    #[error("gRPC status: {0}")]
    Status(String),
}

pub fn read_token_file(cfg: &HubLinkConfig) -> Option<String> {
    let path = cfg.token_file.as_deref()?;
    let raw = fs::read_to_string(path).ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

pub async fn connect_hub_channel(cfg: &HubLinkConfig) -> Result<Channel, TransportError> {
    let ka = Duration::from_secs(cfg.http2_keepalive_secs.max(1));
    let ka_to = Duration::from_secs(cfg.http2_keepalive_timeout_secs.max(1));

    match cfg.transport.as_str() {
        "uds" => {
            let uds_path = cfg
                .uds_path
                .clone()
                .ok_or_else(|| TransportError::Config("hub.uds_path missing".into()))?;
            let endpoint = Endpoint::try_from("http://[::]:50051")?
                .connect_timeout(Duration::from_secs(5))
                .http2_keep_alive_interval(ka)
                .keep_alive_timeout(ka_to)
                .keep_alive_while_idle(true);
            let channel = endpoint
                .connect_with_connector(service_fn(move |_: Uri| {
                    let p = uds_path.clone();
                    async move {
                        let stream = UnixStream::connect(p).await?;
                        Ok::<_, std::io::Error>(TokioIo::new(stream))
                    }
                }))
                .await?;
            Ok(channel)
        }
        "http" | "tls" => {
            let uri = cfg.remote_uri().map_err(TransportError::Config)?;
            let mut endpoint = Endpoint::from(uri);
            if cfg.transport == "tls" {
                let mut tls = ClientTlsConfig::new();
                if let Some(domain) = &cfg.server_name {
                    tls = tls.domain_name(domain.clone());
                }
                if let Some(ca_path) = cfg.ca_cert.as_deref() {
                    tls = tls.ca_certificate(Certificate::from_pem(fs::read(ca_path)?));
                } else {
                    tls = tls.with_enabled_roots();
                }
                endpoint = endpoint.tls_config(tls)?;
            }
            let endpoint = endpoint
                .connect_timeout(Duration::from_secs(5))
                .http2_keep_alive_interval(ka)
                .keep_alive_timeout(ka_to)
                .keep_alive_while_idle(true);
            let channel = endpoint.connect().await?;
            Ok(channel)
        }
        other => Err(TransportError::Config(format!(
            "unsupported hub.transport '{other}'"
        ))),
    }
}

#[derive(Clone)]
pub struct AgentGrpcClient {
    inner: PilotdServiceClient<Channel>,
    node_id: String,
    token: Option<String>,
}

#[allow(clippy::result_large_err)]
impl AgentGrpcClient {
    pub fn new(channel: Channel, node_id: impl Into<String>, token: Option<String>) -> Self {
        Self {
            inner: PilotdServiceClient::new(channel),
            node_id: node_id.into(),
            token,
        }
    }

    fn attach_metadata<T>(
        &self,
        mut req: Request<T>,
        conn_id: Option<&str>,
    ) -> Result<Request<T>, Status> {
        let node = MetadataValue::try_from(self.node_id.as_str())
            .map_err(|_| Status::invalid_argument("invalid x-node-id metadata"))?;
        req.metadata_mut().insert(META_NODE_ID, node);
        if let Some(cid) = conn_id {
            let val = MetadataValue::try_from(cid)
                .map_err(|_| Status::invalid_argument("invalid x-conn-id metadata"))?;
            req.metadata_mut().insert(META_CONN_ID, val);
        }
        if let Some(tok) = self.token.as_deref() {
            let auth = MetadataValue::try_from(format!("Bearer {tok}"))
                .map_err(|_| Status::invalid_argument("invalid authorization metadata"))?;
            req.metadata_mut().insert(META_AUTHORIZATION, auth);
        }
        Ok(req)
    }

    pub async fn open_control_stream(
        &mut self,
        rx: mpsc::Receiver<AgentControl>,
    ) -> Result<Streaming<HubControl>, Status> {
        let req = self.attach_metadata(Request::new(ReceiverStream::new(rx)), None)?;
        Ok(self.inner.control_stream(req).await?.into_inner())
    }

    pub async fn open_process_stream(
        &self,
        conn_id: &str,
        rx: mpsc::Receiver<ProcessResponse>,
    ) -> Result<Streaming<ProcessRequest>, Status> {
        let req = self.attach_metadata(Request::new(ReceiverStream::new(rx)), Some(conn_id))?;
        Ok(self
            .inner
            .clone()
            .max_decoding_message_size(4096)
            .max_encoding_message_size(pilotd_proto::MAX_PROCESS_FRAME)
            .process_stream(req)
            .await?
            .into_inner())
    }

    pub async fn open_dhcp_stream(
        &self,
        conn_id: &str,
        rx: mpsc::Receiver<DhcpResponse>,
    ) -> Result<Streaming<DhcpRequest>, Status> {
        let req = self.attach_metadata(Request::new(ReceiverStream::new(rx)), Some(conn_id))?;
        Ok(self
            .inner
            .clone()
            .max_decoding_message_size(4096)
            .max_encoding_message_size(MAX_RESPONSE_BYTES)
            .dhcp_stream(req)
            .await?
            .into_inner())
    }

    pub async fn open_disk_stream(
        &self,
        conn_id: &str,
        rx: mpsc::Receiver<DiskResponse>,
    ) -> Result<Streaming<DiskRequest>, Status> {
        let req = self.attach_metadata(Request::new(ReceiverStream::new(rx)), Some(conn_id))?;
        Ok(self
            .inner
            .clone()
            .max_decoding_message_size(4096)
            .max_encoding_message_size(pilotd_proto::disk_limits::MAX_RESPONSE_BYTES)
            .disk_stream(req)
            .await?
            .into_inner())
    }

    pub async fn open_hardware_assets_stream(
        &self,
        conn_id: &str,
        rx: mpsc::Receiver<HardwareAssetsResponse>,
    ) -> Result<Streaming<HardwareAssetsRequest>, Status> {
        let req = self.attach_metadata(Request::new(ReceiverStream::new(rx)), Some(conn_id))?;
        Ok(self
            .inner
            .clone()
            .max_decoding_message_size(4096)
            .max_encoding_message_size(pilotd_proto::hardware_limits::MAX_RESPONSE_BYTES)
            .hardware_assets_stream(req)
            .await?
            .into_inner())
    }

    pub async fn open_ports_stream(
        &self,
        conn_id: &str,
        rx: mpsc::Receiver<PortsResponse>,
    ) -> Result<Streaming<PortsRequest>, Status> {
        let req = self.attach_metadata(Request::new(ReceiverStream::new(rx)), Some(conn_id))?;
        Ok(self
            .inner
            .clone()
            .max_decoding_message_size(4096)
            .max_encoding_message_size(pilotd_proto::ports_limits::MAX_RESPONSE_BYTES)
            .ports_stream(req)
            .await?
            .into_inner())
    }

    pub async fn open_packages_stream(
        &self,
        conn_id: &str,
        rx: mpsc::Receiver<PackagesResponse>,
    ) -> Result<Streaming<PackagesRequest>, Status> {
        let req = self.attach_metadata(Request::new(ReceiverStream::new(rx)), Some(conn_id))?;
        Ok(self
            .inner
            .clone()
            .max_decoding_message_size(8192)
            .max_encoding_message_size(pilotd_packages::LIMIT + 1024)
            .packages_stream(req)
            .await?
            .into_inner())
    }

    pub async fn open_firewall_stream(
        &self,
        conn_id: &str,
        rx: mpsc::Receiver<FirewallResponse>,
    ) -> Result<Streaming<FirewallRequest>, Status> {
        let req = self.attach_metadata(Request::new(ReceiverStream::new(rx)), Some(conn_id))?;
        Ok(self
            .inner
            .clone()
            .max_decoding_message_size(pilotd_proto::firewall_limits::MAX_REQUEST_FRAME)
            .max_encoding_message_size(pilotd_proto::firewall_limits::MAX_RESPONSE_FRAME)
            .firewall_stream(req)
            .await?
            .into_inner())
    }

    pub async fn open_dae_stream(
        &self,
        conn_id: &str,
        rx: mpsc::Receiver<DaeResponse>,
    ) -> Result<Streaming<DaeRequest>, Status> {
        let req = self.attach_metadata(Request::new(ReceiverStream::new(rx)), Some(conn_id))?;
        Ok(self
            .inner
            .clone()
            .max_decoding_message_size(256)
            .max_encoding_message_size(pilotd_proto::dae::MAX_BYTES + 1024)
            .dae_stream(req)
            .await?
            .into_inner())
    }

    pub async fn open_users_stream(
        &self,
        conn_id: &str,
        rx: mpsc::Receiver<UsersResponse>,
    ) -> Result<Streaming<UsersRequest>, Status> {
        let req = self.attach_metadata(Request::new(ReceiverStream::new(rx)), Some(conn_id))?;
        Ok(self
            .inner
            .clone()
            .max_decoding_message_size(4096)
            .max_encoding_message_size(pilotd_proto::MAX_USERS_BYTES)
            .users_stream(req)
            .await?
            .into_inner())
    }

    pub async fn open_systemd_stream(
        &mut self,
        conn_id: &str,
        rx: mpsc::Receiver<SystemdResponse>,
    ) -> Result<Streaming<SystemdRequest>, Status> {
        let req = self.attach_metadata(Request::new(ReceiverStream::new(rx)), Some(conn_id))?;
        Ok(self
            .inner
            .clone()
            .max_decoding_message_size(4096)
            .systemd_stream(req)
            .await?
            .into_inner())
    }

    pub async fn open_telemetry_stream(
        &mut self,
        conn_id: &str,
        rx: mpsc::Receiver<TelemetryFrame>,
    ) -> Result<Streaming<MetricAck>, Status> {
        let req = self.attach_metadata(Request::new(ReceiverStream::new(rx)), Some(conn_id))?;
        Ok(self.inner.telemetry_stream(req).await?.into_inner())
    }

    pub async fn send_flow_stream(
        &mut self,
        conn_id: &str,
        rx: mpsc::Receiver<FlowSnapshot>,
    ) -> Result<FlowStreamAck, Status> {
        let req = self.attach_metadata(Request::new(ReceiverStream::new(rx)), Some(conn_id))?;
        Ok(self.inner.flow_stream(req).await?.into_inner())
    }

    pub async fn send_cpu_detail_stream(
        &mut self,
        conn_id: &str,
        snapshots: impl tokio_stream::Stream<Item = CpuDetailSnapshot> + Send + 'static,
    ) -> Result<CpuDetailStreamAck, Status> {
        let request = self.attach_metadata(Request::new(snapshots), Some(conn_id))?;
        Ok(self.inner.cpu_detail_stream(request).await?.into_inner())
    }
}
