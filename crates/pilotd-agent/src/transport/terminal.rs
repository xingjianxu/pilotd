//! Only a local administrator can select the loopback SSH endpoint.
//! A fresh RPC carries exactly one SSH transport. Never replay buffered bytes.
use std::{net::Ipv4Addr, num::NonZeroU16, time::Duration};

use pilotd_proto::{v1::SshFrame, MAX_SSH_CHUNK};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;
use tonic::{Request, Status};

use super::AgentGrpcClient;

pub(super) async fn run(client: AgentGrpcClient, conn: String, port: NonZeroU16) {
    loop {
        if let Err(status) = session(&client, &conn, port).await {
            if matches!(
                status.code(),
                tonic::Code::Unimplemented | tonic::Code::PermissionDenied
            ) {
                return;
            }
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

#[allow(clippy::result_large_err)]
async fn session(client: &AgentGrpcClient, conn: &str, port: NonZeroU16) -> Result<(), Status> {
    let (tx, rx) = mpsc::channel(4);
    let req = client.attach_metadata(Request::new(ReceiverStream::new(rx)), Some(conn))?;
    let mut inbound = client
        .inner
        .clone()
        .max_decoding_message_size(MAX_SSH_CHUNK + 8)
        .max_encoding_message_size(MAX_SSH_CHUNK + 8)
        .terminal_stream(req)
        .await?
        .into_inner();
    // No local socket until the Hub actually starts an SSH handshake.
    let Some(first) = inbound.message().await? else {
        return Ok(());
    };
    if first.data.is_empty() || first.data.len() > MAX_SSH_CHUNK {
        return Ok(());
    }
    let Ok(Ok(mut ssh)) = tokio::time::timeout(
        Duration::from_secs(5),
        TcpStream::connect((Ipv4Addr::LOCALHOST, port.get())),
    )
    .await
    else {
        return Ok(());
    };
    let _ = ssh.set_nodelay(true);
    let (mut reader, mut writer) = ssh.split();
    tokio::select! {
        _ = tx.closed() => (),
        _ = async {
            let mut data = first.data;
            while tokio::time::timeout(Duration::from_secs(15), writer.write_all(&data)).await.is_ok_and(|r| r.is_ok()) {
                let Ok(Some(next)) = inbound.message().await else { break };
                if next.data.is_empty() || next.data.len() > MAX_SSH_CHUNK { break; }
                data = next.data;
            }
        } => (),
        _ = async {
            let mut buf = vec![0; MAX_SSH_CHUNK];
            while let Ok(n) = reader.read(&mut buf).await {
                if n == 0 || tx.send(SshFrame {data:buf[..n].to_vec()}).await.is_err() { break; }
            }
        } => (),
    }
    Ok(())
}
