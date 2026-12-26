//! Local policy selects the SSH loopback port and the Shell Unix socket.
//! A fresh RPC carries one terminal attachment. Never replay buffered bytes.
use std::{net::Ipv4Addr, num::NonZeroU16, time::Duration};

use pilotd_proto::MAX_SSH_CHUNK;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;
use tonic::{Request, Status};

use super::AgentGrpcClient;

pub(super) async fn run_shell(client: AgentGrpcClient, conn: String, path: std::path::PathBuf) {
    loop {
        if let Err(status) = shell_session(&client, &conn, &path).await {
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
async fn shell_session(
    client: &AgentGrpcClient,
    conn: &str,
    path: &std::path::Path,
) -> Result<(), Status> {
    let (tx, rx) = mpsc::channel(4);
    let req = client.attach_metadata(Request::new(ReceiverStream::new(rx)), Some(conn))?;
    let inbound = client
        .inner
        .clone()
        .max_decoding_message_size(MAX_SSH_CHUNK + 8)
        .max_encoding_message_size(MAX_SSH_CHUNK + 8)
        .shell_stream(req)
        .await?
        .into_inner();
    relay(inbound, tx, tokio::net::UnixStream::connect(path)).await
}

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
    let inbound = client
        .inner
        .clone()
        .max_decoding_message_size(MAX_SSH_CHUNK + 8)
        .max_encoding_message_size(MAX_SSH_CHUNK + 8)
        .terminal_stream(req)
        .await?
        .into_inner();
    relay(inbound, tx, async {
        let stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port.get())).await?;
        let _ = stream.set_nodelay(true);
        Ok(stream)
    })
    .await
}

// No local connection until the first frame from an authenticated browser.
#[allow(clippy::result_large_err)]
async fn relay<F, S>(
    mut inbound: tonic::Streaming<F>,
    tx: mpsc::Sender<F>,
    connect: impl std::future::Future<Output = std::io::Result<S>>,
) -> Result<(), Status>
where
    F: prost::Message + Default + From<Vec<u8>> + Into<Vec<u8>>,
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let Some(first) = inbound.message().await? else {
        return Ok(());
    };
    let first: Vec<u8> = first.into();
    if first.is_empty() || first.len() > MAX_SSH_CHUNK {
        return Ok(());
    }
    let Ok(Ok(stream)) = tokio::time::timeout(Duration::from_secs(5), connect).await else {
        return Ok(());
    };
    let (mut reader, mut writer) = tokio::io::split(stream);
    tokio::select! {
        _ = tx.closed() => return Ok(()),
        _ = async {
            let mut data = first;
            while tokio::time::timeout(Duration::from_secs(15), writer.write_all(&data)).await.is_ok_and(|r| r.is_ok()) {
                let Ok(Some(next)) = inbound.message().await else { break };
                data = next.into();
                if data.is_empty() || data.len() > MAX_SSH_CHUNK { break; }
            }
        } => return Ok(()),
        _ = async {
            let mut buf = vec![0; MAX_SSH_CHUNK];
            while let Ok(n) = reader.read(&mut buf).await {
                if n == 0 || tx.send(buf[..n].to_vec().into()).await.is_err() { break; }
            }
        } => (),
    }
    // Half-close the request before dropping the gRPC response. Otherwise
    // a reset can race the final PTY status still queued in the sender.
    drop(tx);
    let _ = tokio::time::timeout(Duration::from_secs(2), inbound.message()).await;
    Ok(())
}
