pub mod api;
pub mod auth;
pub mod config;
pub mod grpc;
pub mod ingest;
pub mod node;
pub mod realtime;
pub mod server;
mod snapshot;
pub mod storage;
mod systemd;
mod terminal;
pub mod version;

use std::fs;
use std::io::Write;
use std::net::SocketAddr;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use hyper_util::rt::{TokioExecutor, TokioIo, TokioTimer};
use hyper_util::server::conn::auto::Builder as AutoBuilder;
use hyper_util::service::TowerToHyperService;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::version::TLS13;
use rustls::ServerConfig as TlsServerConfig;
use serde::Serialize;
use thiserror::Error;
use tokio::net::{TcpListener, UnixListener};
use tokio::sync::watch;
use tokio_rustls::TlsAcceptor;
use tokio_stream::wrappers::UnixListenerStream;
use tonic::service::Routes;
use tracing::{info, warn};

use crate::api::{build_router, WebState};
use crate::auth::{LoginRateLimiter, SessionStore, StreamRegistry, TokenStore};
use crate::config::HubConfig;
use crate::grpc::PilotdGrpcService;
use crate::ingest::{IngestConfig, IngestService};
use crate::node::NodeRegistry;
use crate::realtime::{LeaseConfig, LeaseManager, RealtimeStore};
use crate::server::ConnMuxService;
use crate::storage::{HubDb, StorageError};
use crate::version::BuildInfo;

#[derive(Debug, Error)]
pub enum HubError {
    #[error(transparent)]
    Config(#[from] config::ConfigError),
    #[error(transparent)]
    Storage(#[from] StorageError),
    #[error("TLS configuration failed (refusing plaintext fallback): {0}")]
    Tls(String),
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
    #[error("serialization error: {0}")]
    Json(#[from] serde_json::Error),
}

#[derive(Clone)]
pub struct HubHandles {
    pub listen_addr: SocketAddr,
    pub uds_path: Option<PathBuf>,
    pub db: HubDb,
    pub tokens: TokenStore,
    pub sessions: SessionStore,
    pub ingest: IngestService,
    pub realtime: RealtimeStore,
    pub leases: LeaseManager,
    pub nodes: NodeRegistry,
    pub shutdown_tx: watch::Sender<bool>,
}

#[derive(Serialize)]
struct StatusSnapshot<'a> {
    pid: u32,
    service: &'static str,
    version: &'static str,
    git_sha: &'static str,
    dirty: bool,
    build_time: &'static str,
    protocol_version: u32,
    state: &'static str,
    data_dir: &'a Path,
    listen: &'a str,
    uds_path: Option<&'a Path>,
}

pub fn load_tls_config(cert_path: &Path, key_path: &Path) -> Result<TlsServerConfig, HubError> {
    let cert_bytes = fs::read(cert_path)
        .map_err(|e| HubError::Tls(format!("cannot read cert {}: {e}", cert_path.display())))?;
    let key_bytes = fs::read(key_path)
        .map_err(|e| HubError::Tls(format!("cannot read key {}: {e}", key_path.display())))?;

    let certs: Vec<CertificateDer<'static>> = rustls_pemfile::certs(&mut cert_bytes.as_slice())
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| HubError::Tls(format!("invalid cert PEM: {e}")))?;
    if certs.is_empty() {
        return Err(HubError::Tls(format!(
            "no certificates found in {}",
            cert_path.display()
        )));
    }
    let key: PrivateKeyDer<'static> = rustls_pemfile::private_key(&mut key_bytes.as_slice())
        .map_err(|e| HubError::Tls(format!("invalid private key PEM: {e}")))?
        .ok_or_else(|| HubError::Tls(format!("no private key found in {}", key_path.display())))?;

    // Keep `ring` as the crypto provider to avoid pulling `aws-lc-sys` into embedded router/VM builds.
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut cfg = TlsServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&TLS13])
        .map_err(|e| HubError::Tls(format!("TLS 1.3 setup failed: {e}")))?
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .map_err(|e| HubError::Tls(format!("certificate/key mismatch: {e}")))?;
    cfg.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    Ok(cfg)
}

fn ensure_dir_0750(dir: &Path) -> Result<(), HubError> {
    fs::create_dir_all(dir)?;
    fs::set_permissions(dir, fs::Permissions::from_mode(0o750))?;
    Ok(())
}

fn write_atomic(path: &Path, content: &[u8], mode: u32) -> Result<(), HubError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
    {
        let mut f = fs::File::create(&tmp)?;
        f.write_all(content)?;
        f.sync_all()?;
    }
    fs::set_permissions(&tmp, fs::Permissions::from_mode(mode))?;
    fs::rename(&tmp, path)?;
    Ok(())
}

fn remove_if_exists(path: &Path) {
    let _ = fs::remove_file(path);
}

fn bind_uds(path: &Path, mode: u32) -> Result<UnixListener, HubError> {
    if fs::symlink_metadata(path).is_ok() {
        fs::remove_file(path)?;
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let listener = UnixListener::bind(path)?;
    fs::set_permissions(path, fs::Permissions::from_mode(mode))?;
    Ok(listener)
}

pub async fn start_server(
    cfg: HubConfig,
) -> Result<(HubHandles, tokio::task::JoinHandle<Result<(), HubError>>), HubError> {
    let build = BuildInfo::current();
    let listen_addr = cfg.listen_addr()?;
    let uds_mode = cfg.uds_mode_octal()?;
    let retention = cfg.storage.history_retention()?;
    let tls_cfg = load_tls_config(&cfg.server.tls_cert, &cfg.server.tls_key)?;
    ensure_dir_0750(&cfg.storage.data_dir)?;

    let db = HubDb::open(&cfg.effective_db_path(), &cfg.storage.sqlite_synchronous)?;
    let streams = StreamRegistry::default();
    let tokens = TokenStore::new(db.clone(), streams);
    let sessions = SessionStore::new(cfg.auth.session_ttl_secs);
    let rate_limiter = LoginRateLimiter::new(cfg.auth.login_rate_limit_per_min);
    let realtime = RealtimeStore::with_budget(
        crate::realtime::DEFAULT_MAX_POINTS_PER_SERIES,
        crate::realtime::DEFAULT_MAX_TOTAL_POINTS,
        cfg.ws.global_memory_budget_bytes,
    );
    let mut nodes = NodeRegistry::default();
    nodes.terminals = terminal::Terminals::new(cfg.auth.terminals);
    let leases = LeaseManager::new(
        LeaseConfig {
            default_ttl_ms: cfg.ws.lease_ttl_ms,
            renew_interval_ms: cfg.ws.lease_renew_interval_ms,
            max_ttl_ms: cfg.ws.max_lease_ttl_ms,
        },
        nodes.clone(),
        realtime.clone(),
    );
    let ingest_cfg = IngestConfig {
        flush_interval_ms: cfg.storage.commit_interval_ms.max(10),
        retention,
        ..IngestConfig::default()
    };
    let ingest = IngestService::start(db.clone(), realtime.clone(), nodes.clone(), ingest_cfg);

    let acceptor = TlsAcceptor::from(Arc::new(tls_cfg));
    let tcp = TcpListener::bind(listen_addr).await?;
    let bound_addr = tcp.local_addr()?;

    let uds_listener = match cfg.server.uds_path.as_deref() {
        Some(path) => Some((path.to_path_buf(), bind_uds(path, uds_mode)?)),
        None => None,
    };

    if listen_addr.ip().is_unspecified() {
        warn!(
            listen = %bound_addr,
            "binding on unspecified address exposes management surface; restrict access via firewall or network ACL (see docs/SECURITY.md)"
        );
    }

    if let Some(pid_file) = cfg.runtime.pid_file.as_deref() {
        write_atomic(
            pid_file,
            format!("{}\n", std::process::id()).as_bytes(),
            0o640,
        )?;
    }
    if let Some(status_file) = cfg.runtime.status_file.as_deref() {
        let snap = StatusSnapshot {
            pid: std::process::id(),
            service: build.service,
            version: build.version,
            git_sha: build.git_sha,
            dirty: build.dirty,
            build_time: build.build_time,
            protocol_version: build.protocol_version,
            state: "ready",
            data_dir: &cfg.storage.data_dir,
            listen: &bound_addr.to_string(),
            uds_path: cfg.server.uds_path.as_deref(),
        };
        write_atomic(status_file, serde_json::to_string(&snap)?.as_bytes(), 0o640)?;
    }

    info!(
        version = build.version,
        git_sha = build.git_sha,
        listen = %bound_addr,
        uds = ?cfg.server.uds_path,
        data_dir = %cfg.storage.data_dir.display(),
        "pilotd-hub ready"
    );

    let http_router = build_router(WebState {
        build,
        db: db.clone(),
        sessions: sessions.clone(),
        rate_limiter,
        tokens: tokens.clone(),
        ingest: ingest.clone(),
        realtime: realtime.clone(),
        leases: leases.clone(),
        nodes: nodes.clone(),
        trusted_origins: cfg.auth.trusted_origins.clone(),
        ws_max_pending_bytes: cfg.ws.max_client_pending_bytes,
        ws_slow_timeout: Duration::from_millis(cfg.ws.slow_client_write_timeout_ms),
    });
    let grpc_svc = PilotdGrpcService::with_services_and_leases(
        tokens.clone(),
        ingest.clone(),
        realtime.clone(),
        nodes.clone(),
        leases.clone(),
    )
    .into_server();
    let grpc_router = Routes::new(grpc_svc.clone()).into_axum_router();

    let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
    let ka = Duration::from_secs(cfg.server.http2_keepalive_secs);
    let ka_to = Duration::from_secs(cfg.server.http2_keepalive_timeout_secs);

    let handles = HubHandles {
        listen_addr: bound_addr,
        uds_path: cfg.server.uds_path.clone(),
        db,
        tokens,
        sessions: sessions.clone(),
        ingest: ingest.clone(),
        realtime,
        leases: leases.clone(),
        nodes,
        shutdown_tx: shutdown_tx.clone(),
    };

    let mut sweep_rx = shutdown_rx.clone();
    let sweep_sessions = sessions.clone();
    let sweep_leases = leases;
    let sweep_task = tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_millis(250));
        let mut lease_interval = tokio::time::interval(Duration::from_millis(500));
        loop {
            tokio::select! {
                _ = interval.tick() => sweep_sessions.sweep_expired(),
                _ = lease_interval.tick() => sweep_leases.renew_all(),
                _ = sweep_rx.changed() => break,
            }
        }
    });

    let uds_path_cleanup: Option<PathBuf> = uds_listener.as_ref().map(|(p, _)| p.clone());
    let uds_task = uds_listener.map(|(_, listener)| {
        let mut rx = shutdown_rx.clone();
        let uds_svc = grpc_svc.clone();
        tokio::spawn(async move {
            let _ = tonic::transport::Server::builder()
                .http2_keepalive_interval(Some(ka))
                .http2_keepalive_timeout(Some(ka_to))
                .add_service(uds_svc)
                .serve_with_incoming_shutdown(UnixListenerStream::new(listener), async move {
                    let _ = rx.changed().await;
                })
                .await;
        })
    });

    let task = tokio::spawn(async move {
        loop {
            tokio::select! {
                accepted = tcp.accept() => {
                    let (stream, peer) = match accepted {
                        Ok(pair) => pair,
                        Err(e) => {
                            warn!(error = %e, "tcp accept failed");
                            continue;
                        }
                    };
                    let _ = stream.set_nodelay(true);
                    let acceptor = acceptor.clone();
                    let mux = ConnMuxService::new(http_router.clone(), grpc_router.clone(), peer);
                    tokio::spawn(async move {
                        let tls_stream = match tokio::time::timeout(
                            Duration::from_secs(10),
                            acceptor.accept(stream),
                        )
                        .await
                        {
                            Ok(Ok(s)) => s,
                            _ => return,
                        };
                        let io = TokioIo::new(tls_stream);
                        let mut builder = AutoBuilder::new(TokioExecutor::new());
                        builder
                            .http2()
                            .timer(TokioTimer::new())
                            .keep_alive_interval(Some(ka))
                            .keep_alive_timeout(ka_to);
                        let _ = builder
                            .serve_connection_with_upgrades(io, TowerToHyperService::new(mux))
                            .await;
                    });
                }
                _ = shutdown_rx.changed() => break,
            }
        }

        sessions.close_all();
        sweep_task.abort();
        if let Some(t) = uds_task {
            let _ = t.await;
        }
        ingest.shutdown().await;
        if let Some(p) = uds_path_cleanup {
            remove_if_exists(&p);
        }
        if let Some(status_file) = cfg.runtime.status_file.as_deref() {
            remove_if_exists(status_file);
        }
        if let Some(pid_file) = cfg.runtime.pid_file.as_deref() {
            remove_if_exists(pid_file);
        }
        info!("pilotd-hub stopped cleanly");
        Ok(())
    });

    Ok((handles, task))
}

pub async fn run(cfg: HubConfig) -> Result<(), HubError> {
    let (handles, task) = start_server(cfg).await?;
    let mut sigterm =
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = async {
            if let Some(ref mut s) = sigterm {
                s.recv().await;
            } else {
                std::future::pending::<()>().await;
            }
        } => {}
    }
    let _ = handles.shutdown_tx.send(true);
    match task.await {
        Ok(r) => r,
        Err(e) => Err(HubError::Io(std::io::Error::other(e.to_string()))),
    }
}
