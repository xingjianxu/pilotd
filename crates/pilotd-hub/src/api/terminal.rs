//! Interactive PTY only. The browser has no SSH forwarding or exec API.
use super::*;
use crate::api::dto::{ShellLoginDto, TerminalInfoDto, TerminalLoginDto, TerminalResizeDto};
use crate::terminal::Target;
use futures_util::{SinkExt, StreamExt};
use pilotd_proto::shell::{self, valid_size};
use russh::keys::{HashAlg, PublicKeyOrCertificate};
use russh::{client, Channel, ChannelMsg};
use std::sync::Arc;
use tokio::time::{timeout, Instant};
use tokio_util::codec::{Framed, LengthDelimitedCodec};

const WRITE_TIMEOUT: Duration = Duration::from_secs(10);
const IDLE: Duration = Duration::from_secs(900);
type ResultCode<T> = Result<T, &'static str>;

fn target<C>(
    state: &WebState,
    node: &str,
    endpoint: Option<Arc<Target<C>>>,
    supports: impl Fn(&crate::node::NodeRecord) -> bool,
) -> Result<(Arc<Target<C>>, String), Response> {
    let Some(target) = endpoint else {
        return Err(json_error(StatusCode::FORBIDDEN, "disabled"));
    };
    let Some(conn) = state
        .nodes
        .get(node)
        .filter(|n| supports(n) && n.online)
        .and_then(|n| n.conn_id)
    else {
        return Err(json_error(StatusCode::SERVICE_UNAVAILABLE, "unavailable"));
    };
    Ok((target, conn))
}

fn shell_target(state: &WebState, node: &str) -> Result<(Arc<Target<()>>, String), Response> {
    if !state.nodes.shell_allowed(node) {
        return Err(json_error(StatusCode::FORBIDDEN, "disabled"));
    }
    state
        .nodes
        .get(node)
        .filter(|n| n.supports_shell && n.online)
        .and_then(|n| n.shell.zip(n.conn_id))
        .ok_or_else(|| json_error(StatusCode::SERVICE_UNAVAILABLE, "unavailable"))
}

pub(super) async fn info(
    State(state): State<WebState>,
    AxumPath(node): AxumPath<String>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    require_session(&state, &headers)?;
    let (target, _) = target(&state, &node, state.nodes.terminals.get(&node), |n| {
        n.supports_terminal
    })?;
    Ok((
        [(axum::http::header::CACHE_CONTROL, "no-store")],
        Json(TerminalInfoDto {
            user: target.config.user.clone(),
        }),
    )
        .into_response())
}

pub(super) async fn shell_info(
    State(state): State<WebState>,
    AxumPath(node): AxumPath<String>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    require_session(&state, &headers)?;
    shell_target(&state, &node)?;
    Ok((
        [(axum::http::header::CACHE_CONTROL, "no-store")],
        Json(json!({"session":"pilotd"})),
    )
        .into_response())
}

enum Endpoint {
    Ssh(Arc<Target>),
    Shell(Arc<Target<()>>),
}

impl Endpoint {
    async fn open(
        self,
        conn: &str,
        login: TerminalLoginDto,
    ) -> ResultCode<(
        tokio_util::sync::DropGuard,
        Option<client::Handle<PinnedHost>>,
        Pty,
        String,
    )> {
        match self {
            Self::Shell(target) => {
                // Wait only for publication of the next one-shot transport.
                // Once claimed, an open or input frame is never retried.
                let (stream, guard) = target.connect_shell(conn).await?;
                let mut io = Framed::new(stream, shell::codec());
                send_size(&mut io, shell::OPEN, login.cols, login.rows).await?;
                let frame = read_shell(&mut io).await?;
                let [shell::READY, name @ ..] = frame.as_slice() else {
                    return Err("invalid");
                };
                if name.is_empty()
                    || name.len() > 64
                    || !name
                        .iter()
                        .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(b))
                {
                    return Err("invalid");
                }
                let user = String::from_utf8(name.to_vec()).map_err(|_| "invalid")?;
                Ok((guard, None, Pty::Shell(io), user))
            }
            Self::Ssh(target) => {
                let (stream, guard) = target.connect(conn)?;
                let (session, channel) = open_pty(stream, &target, login).await?;
                Ok((
                    guard,
                    Some(session),
                    Pty::Ssh(channel),
                    target.config.user.clone(),
                ))
            }
        }
    }
}

pub(super) async fn upgrade<const SHELL: bool>(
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
    let (endpoint, conn, handshakes) = if SHELL {
        let (t, c) = shell_target(&state, &node)?;
        (Endpoint::Shell(t.clone()), c, t.handshakes.clone())
    } else {
        let (t, c) = target(&state, &node, state.nodes.terminals.get(&node), |n| {
            n.supports_terminal
        })?;
        (Endpoint::Ssh(t.clone()), c, t.handshakes.clone())
    };
    let ip = peer_ip(peer);
    let permit = handshakes
        .try_acquire_owned()
        .map_err(|_| json_error(StatusCode::TOO_MANY_REQUESTS, "busy"))?;
    let ws = ws.max_message_size(16384).max_frame_size(16384);
    Ok(ws.on_upgrade(move |mut socket| async move {
        let Some(cancel) = state.sessions.register_ws(&sid) else {
            return;
        };
        let mut account = None;
        let run = async {
            let login = timeout(WRITE_TIMEOUT, read_login(&mut socket, SHELL))
                .await
                .map_err(|_| "timeout")??;
            if state
                .sessions
                .verify_csrf(&sid, &login.csrf_token)
                .is_none()
            {
                return Err("denied");
            }
            let (_guard, _session, channel, user) = tokio::select! {
                biased;
                _ = before_ready(&mut socket) => return Err("closed"),
                result = timeout(Duration::from_secs(20), endpoint.open(&conn, login)) =>
                    result.map_err(|_| "timeout")??,
            };
            drop(permit);
            account = Some(user.clone());
            info!(%node, %ip, %user, shell=SHELL, "terminal opened");
            let ready = if SHELL {
                format!("ready:{user}")
            } else {
                "ready".into()
            };
            interact(&mut socket, channel, ready).await
        };
        let result = tokio::select! {
            biased;
            _ = cancel.cancelled() => Err("expired"),
            result = run => result,
        };
        state.sessions.release_ws(&sid, &cancel);
        let status = result.err().unwrap_or("closed");
        info!(%node, %ip, user=account.as_deref(), shell=SHELL, status, "terminal ended");
        let _ = timeout(WRITE_TIMEOUT, socket.send(WsMessage::Text(status.into()))).await;
    }))
}

// A browser can leave while terminal setup is still pending. Do not
// complete the login or queue input received before the PTY is ready.
async fn before_ready(socket: &mut WebSocket) {
    while let Some(Ok(WsMessage::Ping(_) | WsMessage::Pong(_))) = socket.recv().await {}
}

async fn read_login(socket: &mut WebSocket, shell: bool) -> ResultCode<TerminalLoginDto> {
    let Some(Ok(WsMessage::Text(text))) = socket.recv().await else {
        return Err("invalid");
    };
    if shell {
        let login: ShellLoginDto = serde_json::from_str(&text).map_err(|_| "invalid")?;
        if !valid_size(login.cols, login.rows) {
            return Err("invalid");
        }
        return Ok(TerminalLoginDto {
            csrf_token: login.csrf_token,
            password: String::new(),
            cols: login.cols,
            rows: login.rows,
        });
    }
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

type LocalPty = Framed<tokio::io::DuplexStream, LengthDelimitedCodec>;
enum Pty {
    Ssh(Channel<client::Msg>),
    Shell(LocalPty),
}

async fn read_shell(io: &mut LocalPty) -> ResultCode<Vec<u8>> {
    let frame = io
        .next()
        .await
        .ok_or("unavailable")?
        .map_err(|_| "unavailable")?;
    if let [shell::STATUS, code @ ..] = &frame[..] {
        return Err(match code {
            b"missing" => "missing",
            b"account" => "account",
            b"busy" => "busy",
            b"exited" => "exited",
            b"ended" => "ended",
            b"end_failed" => "end_failed",
            _ => "pty",
        });
    }
    Ok(frame.to_vec())
}
async fn send_size(io: &mut LocalPty, tag: u8, cols: u32, rows: u32) -> ResultCode<()> {
    let mut payload = vec![tag];
    payload.extend_from_slice(&(cols as u16).to_be_bytes());
    payload.extend_from_slice(&(rows as u16).to_be_bytes());
    io.send(payload.as_slice()).await.map_err(|_| "unavailable")
}
impl Pty {
    async fn end(&mut self) -> ResultCode<()> {
        let Self::Shell(io) = self else {
            return Err("invalid");
        };
        io.send(&[shell::END][..])
            .await
            .map_err(|_| "unavailable")?;
        // Terminal output already in flight can precede the final status.
        loop {
            read_shell(io).await?;
        }
    }

    async fn write(&mut self, data: axum::body::Bytes) -> ResultCode<()> {
        match self {
            Self::Ssh(channel) => channel.data_bytes(data).await.map_err(|_| "ssh"),
            Self::Shell(io) => io
                .send(shell::packet(shell::INPUT, &data).as_slice())
                .await
                .map_err(|_| "unavailable"),
        }
    }
    async fn resize(&mut self, size: TerminalResizeDto) -> ResultCode<()> {
        match self {
            Self::Ssh(channel) => channel
                .window_change(size.cols, size.rows, 0, 0)
                .await
                .map_err(|_| "ssh"),
            Self::Shell(io) => send_size(io, shell::RESIZE, size.cols, size.rows).await,
        }
    }
    async fn read(&mut self) -> ResultCode<axum::body::Bytes> {
        match self {
            Self::Ssh(channel) => loop {
                match channel.wait().await {
                    Some(ChannelMsg::Data { data } | ChannelMsg::ExtendedData { data, .. }) => {
                        return Ok(data)
                    }
                    Some(ChannelMsg::Eof | ChannelMsg::Close) | None => return Err("exited"),
                    _ => (),
                }
            },
            Self::Shell(io) => {
                let frame = read_shell(io).await?;
                if frame.first() != Some(&shell::OUTPUT) || frame.len() < 2 {
                    return Err("invalid");
                }
                Ok(axum::body::Bytes::from(frame).slice(1..))
            }
        }
    }
}
async fn interact(socket: &mut WebSocket, mut channel: Pty, ready: String) -> ResultCode<()> {
    timeout(WRITE_TIMEOUT, socket.send(WsMessage::Text(ready.into())))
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
                    timeout(WRITE_TIMEOUT, channel.write(data)).await.map_err(|_| "slow")??;
                }
                Some(Ok(WsMessage::Text(text))) if text == "ack" && pending > 0 => {
                    pending -= 1;
                    ack_deadline = Instant::now() + WRITE_TIMEOUT;
                }
                Some(Ok(WsMessage::Text(text))) if text == "end" => {
                    return timeout(WRITE_TIMEOUT, channel.end()).await.map_err(|_| "timeout")?;
                }
                Some(Ok(WsMessage::Text(text))) => {
                    let size: TerminalResizeDto = serde_json::from_str(&text).map_err(|_| "invalid")?;
                    if !valid_size(size.cols, size.rows) { return Err("invalid"); }
                    timeout(WRITE_TIMEOUT, channel.resize(size)).await.map_err(|_| "slow")??;
                }
                Some(Ok(WsMessage::Ping(_) | WsMessage::Pong(_))) => (),
                _ => return Ok(()),
            },
            message = channel.read(), if pending < 8 => {
                timeout(WRITE_TIMEOUT, socket.send(WsMessage::Binary(message?)))
                    .await.map_err(|_| "slow")?.map_err(|_| "closed")?;
                if pending == 0 { ack_deadline = Instant::now() + WRITE_TIMEOUT; }
                pending += 1;
            }
        }
    }
}
