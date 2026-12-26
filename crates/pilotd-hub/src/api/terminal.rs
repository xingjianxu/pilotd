//! Interactive PTY only. The browser has no SSH forwarding or exec API.
use super::*;
use crate::api::dto::{TerminalInfoDto, TerminalLoginDto, TerminalResizeDto};
use crate::terminal::Target;
use russh::keys::{HashAlg, PublicKeyOrCertificate};
use russh::{client, Channel, ChannelMsg};
use std::sync::Arc;
use tokio::time::{timeout, Instant};

const WRITE_TIMEOUT: Duration = Duration::from_secs(10);
const IDLE: Duration = Duration::from_secs(900);
type ResultCode<T> = Result<T, &'static str>;

fn target(state: &WebState, node: &str) -> Result<(Arc<Target>, String), Response> {
    let Some(target) = state.nodes.terminals.get(node) else {
        return Err(json_error(StatusCode::FORBIDDEN, "disabled"));
    };
    let Some(conn) = state
        .nodes
        .get(node)
        .filter(|n| n.supports_terminal && n.online)
        .and_then(|n| n.conn_id)
    else {
        return Err(json_error(StatusCode::SERVICE_UNAVAILABLE, "unavailable"));
    };
    Ok((target, conn))
}

pub(super) async fn info(
    State(state): State<WebState>,
    AxumPath(node): AxumPath<String>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    require_session(&state, &headers)?;
    let (target, _) = target(&state, &node)?;
    Ok((
        [(axum::http::header::CACHE_CONTROL, "no-store")],
        Json(TerminalInfoDto {
            user: target.config.user.clone(),
        }),
    )
        .into_response())
}

pub(super) async fn upgrade(
    State(state): State<WebState>,
    AxumPath(node): AxumPath<String>,
    headers: HeaderMap,
    uri: Uri,
    peer: Option<Extension<PeerAddr>>,
    ws: WebSocketUpgrade,
) -> Result<Response, Response> {
    let (sid, _) = require_session(&state, &headers)?;
    if !is_origin_allowed(&headers, &uri, &state.trusted_origins) {
        return Err(json_error(StatusCode::FORBIDDEN, "untrusted origin"));
    }
    let (target, conn) = target(&state, &node)?;
    let ip = peer_ip(peer);
    let permit = target
        .handshakes
        .clone()
        .try_acquire_owned()
        .map_err(|_| json_error(StatusCode::TOO_MANY_REQUESTS, "busy"))?;
    let ws = ws.max_message_size(16384).max_frame_size(16384);
    Ok(ws.on_upgrade(move |mut socket| async move {
        let Some(cancel) = state.sessions.register_ws(&sid) else {
            return;
        };
        let run = async {
            let login = timeout(WRITE_TIMEOUT, read_login(&mut socket))
                .await
                .map_err(|_| "timeout")??;
            if state
                .sessions
                .verify_csrf(&sid, &login.csrf_token)
                .is_none()
            {
                return Err("denied");
            }
            drop(permit);
            let (stream, _guard) = target.connect(&conn)?;
            let (_session, channel) = tokio::select! {
                biased;
                _ = before_ready(&mut socket) => return Err("closed"),
                result = timeout(Duration::from_secs(20), open_pty(stream, &target, login)) =>
                    result.map_err(|_| "timeout")??,
            };
            info!(%node, %ip, user=%target.config.user, "terminal opened");
            interact(&mut socket, channel).await
        };
        let result = tokio::select! {
            biased;
            _ = cancel.cancelled() => Err("expired"),
            result = run => result,
        };
        state.sessions.release_ws(&sid, &cancel);
        let status = result.err().unwrap_or("closed");
        info!(%node, %ip, user=%target.config.user, status, "terminal ended");
        let _ = timeout(WRITE_TIMEOUT, socket.send(WsMessage::Text(status.into()))).await;
    }))
}

// A browser can leave while SSH authentication is still pending. Do not
// complete the login or queue input received before the PTY is ready.
async fn before_ready(socket: &mut WebSocket) {
    while let Some(Ok(WsMessage::Ping(_) | WsMessage::Pong(_))) = socket.recv().await {}
}

fn valid_size(cols: u32, rows: u32) -> bool {
    (2..=1000).contains(&cols) && (1..=500).contains(&rows)
}

async fn read_login(socket: &mut WebSocket) -> ResultCode<TerminalLoginDto> {
    let Some(Ok(WsMessage::Text(text))) = socket.recv().await else {
        return Err("invalid");
    };
    let login: TerminalLoginDto = serde_json::from_str(&text).map_err(|_| "invalid")?;
    if login.password.is_empty()
        || login.password.len() > 1024
        || !valid_size(login.cols, login.rows)
    {
        return Err("invalid");
    }
    Ok(login)
}

struct PinnedHost(String);

impl client::Handler for PinnedHost {
    type Error = russh::Error;
    async fn check_server_key(
        &mut self,
        key: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        Ok(matches!(key, PublicKeyOrCertificate::PublicKey { key, .. }
            if key.fingerprint(HashAlg::Sha256).to_string() == self.0))
    }
}

async fn accepted(channel: &mut Channel<client::Msg>) -> ResultCode<()> {
    loop {
        match channel.wait().await {
            Some(ChannelMsg::Success) => return Ok(()),
            Some(ChannelMsg::WindowAdjusted { .. } | ChannelMsg::XonXoff { .. }) => continue,
            _ => return Err("pty"),
        }
    }
}

async fn open_pty(
    stream: tokio::io::DuplexStream,
    target: &Target,
    login: TerminalLoginDto,
) -> ResultCode<(client::Handle<PinnedHost>, Channel<client::Msg>)> {
    let mut config = client::Config::default();
    config.channel_buffer_size = 8;
    config.window_size = 256 * 1024;
    config.maximum_packet_size = 32768;
    config.inactivity_timeout = Some(IDLE);
    let mut session = client::connect_stream(
        Arc::new(config),
        stream,
        PinnedHost(target.config.host_key_sha256.clone()),
    )
    .await
    .map_err(|err| match err {
        russh::Error::UnknownKey => "host_key",
        _ => "ssh",
    })?;
    if !session
        .authenticate_password(target.config.user.clone(), login.password)
        .await
        .map_err(|_| "auth")?
        .success()
    {
        return Err("auth");
    }
    let mut channel = session.channel_open_session().await.map_err(|_| "pty")?;
    channel
        .request_pty(true, "xterm-256color", login.cols, login.rows, 0, 0, &[])
        .await
        .map_err(|_| "pty")?;
    accepted(&mut channel).await?;
    channel.request_shell(true).await.map_err(|_| "pty")?;
    accepted(&mut channel).await?;
    Ok((session, channel))
}

async fn interact(socket: &mut WebSocket, mut channel: Channel<client::Msg>) -> ResultCode<()> {
    timeout(WRITE_TIMEOUT, socket.send(WsMessage::Text("ready".into())))
        .await
        .map_err(|_| "slow")?
        .map_err(|_| "closed")?;
    let mut deadline = Instant::now() + IDLE;
    // xterm acknowledges writes after parsing. Bound outstanding browser work.
    let mut pending = 0;
    let mut ack_deadline = Instant::now();
    loop {
        tokio::select! {
            _ = tokio::time::sleep_until(deadline) => return Err("idle"),
            _ = tokio::time::sleep_until(ack_deadline), if pending > 0 => return Err("slow"),
            message = socket.recv() => match message {
                Some(Ok(WsMessage::Binary(data))) if !data.is_empty() => {
                    deadline = Instant::now() + IDLE;
                    timeout(WRITE_TIMEOUT, channel.data_bytes(data))
                        .await.map_err(|_| "slow")?.map_err(|_| "ssh")?;
                }
                Some(Ok(WsMessage::Text(text))) if text == "ack" && pending > 0 => {
                    pending -= 1;
                    ack_deadline = Instant::now() + WRITE_TIMEOUT;
                }
                Some(Ok(WsMessage::Text(text))) => {
                    let size: TerminalResizeDto = serde_json::from_str(&text).map_err(|_| "invalid")?;
                    if !valid_size(size.cols, size.rows) { return Err("invalid"); }
                    timeout(WRITE_TIMEOUT, channel.window_change(size.cols, size.rows, 0, 0))
                        .await.map_err(|_| "slow")?.map_err(|_| "ssh")?;
                }
                Some(Ok(WsMessage::Ping(_) | WsMessage::Pong(_))) => (),
                _ => return Ok(()),
            },
            message = channel.wait(), if pending < 8 => match message {
                Some(ChannelMsg::Data { data } | ChannelMsg::ExtendedData { data, .. }) => {
                    timeout(WRITE_TIMEOUT, socket.send(WsMessage::Binary(data)))
                        .await.map_err(|_| "slow")?.map_err(|_| "closed")?;
                    if pending == 0 { ack_deadline = Instant::now() + WRITE_TIMEOUT; }
                    pending += 1;
                }
                Some(ChannelMsg::Eof | ChannelMsg::Close) => return Err("exited"),
                None => return Ok(()),
                _ => (),
            }
        }
    }
}
