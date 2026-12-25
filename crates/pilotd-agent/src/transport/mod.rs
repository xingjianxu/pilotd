use pilotd_proto::v1::pilotd_service_client::PilotdServiceClient;
use pilotd_proto::v1::{
    AgentControl, FlowSnapshot, FlowStreamAck, HubControl, MetricAck, TelemetryFrame,
};
use pilotd_proto::{META_AUTHORIZATION, META_CONN_ID, META_NODE_ID};
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;
use tonic::metadata::MetadataValue;
use tonic::transport::Channel;
use tonic::{Request, Status, Streaming};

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
}
