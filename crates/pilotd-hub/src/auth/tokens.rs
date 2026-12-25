use std::collections::HashMap;
use std::fmt;
use std::sync::atomic::{AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use ring::digest::{digest, SHA256};
use ring::rand::{SecureRandom, SystemRandom};
use rusqlite::{params, OptionalExtension};
use serde::Serialize;
use subtle::ConstantTimeEq;
use thiserror::Error;
use tokio_util::sync::CancellationToken;

use crate::storage::{HubDb, StorageError};

#[derive(Debug, Error)]
pub enum TokenError {
    #[error(transparent)]
    Storage(#[from] StorageError),
    #[error("SQLite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("random generation failed")]
    Random,
    #[error("invalid argument: {0}")]
    Invalid(String),
    #[error("token not found")]
    NotFound,
}

#[derive(Debug, Clone, Serialize)]
pub struct TokenMetadata {
    pub token_id: String,
    pub node_id: String,
    pub label: String,
    pub fingerprint_prefix: String,
    pub created_at_ms: i64,
    pub expires_at_ms: Option<i64>,
    pub revoked_at_ms: Option<i64>,
    pub status: &'static str,
}

#[derive(Clone, Serialize)]
pub struct IssuedToken {
    pub token: String,
    #[serde(flatten)]
    pub metadata: TokenMetadata,
}

impl fmt::Debug for IssuedToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IssuedToken")
            .field("token", &"[REDACTED]")
            .field("metadata", &self.metadata)
            .finish()
    }
}

#[derive(Debug, Clone)]
pub struct VerifiedToken {
    pub token_id: String,
    pub node_id: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct RevokeResult {
    pub token_id: String,
    pub revoked_at_ms: i64,
    pub closed_streams: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum CancelReason {
    None = 0,
    TokenRevoked = 1,
    SessionSuperseded = 2,
}

#[derive(Clone)]
pub struct StreamCancel {
    token: CancellationToken,
    reason: Arc<AtomicU8>,
}

impl Default for StreamCancel {
    fn default() -> Self {
        Self::new()
    }
}

impl StreamCancel {
    pub fn new() -> Self {
        Self {
            token: CancellationToken::new(),
            reason: Arc::new(AtomicU8::new(CancelReason::None as u8)),
        }
    }

    pub fn cancel_with(&self, reason: CancelReason) -> bool {
        let was_cancelled = self.token.is_cancelled();
        let incoming = reason as u8;
        if incoming == CancelReason::TokenRevoked as u8 {
            self.reason.store(incoming, Ordering::SeqCst);
        } else {
            let _ = self.reason.compare_exchange(
                CancelReason::None as u8,
                incoming,
                Ordering::SeqCst,
                Ordering::SeqCst,
            );
        }
        self.token.cancel();
        !was_cancelled
    }

    pub fn is_cancelled(&self) -> bool {
        self.token.is_cancelled()
    }

    pub fn reason(&self) -> CancelReason {
        match self.reason.load(Ordering::SeqCst) {
            1 => CancelReason::TokenRevoked,
            2 => CancelReason::SessionSuperseded,
            _ => CancelReason::None,
        }
    }

    pub async fn cancelled(&self) {
        self.token.cancelled().await;
    }
}

#[derive(Clone)]
pub struct StreamEntry {
    pub token_id: String,
    pub node_id: String,
    pub conn_id: String,
    pub cancel: StreamCancel,
}

struct ActiveConn {
    token_id: String,
    node_id: String,
    control_cancel: StreamCancel,
    stream_cancels: Vec<StreamCancel>,
}

#[derive(Clone, Default)]
pub struct StreamRegistry {
    seq: Arc<AtomicU64>,
    conns: Arc<Mutex<HashMap<String, ActiveConn>>>,
    node_active_conn: Arc<Mutex<HashMap<String, String>>>,
    token_streams: Arc<Mutex<HashMap<String, Vec<StreamCancel>>>>,
}

impl StreamRegistry {
    pub fn register_pending_control(&self, token_id: &str) -> StreamCancel {
        let cancel = StreamCancel::new();
        if let Ok(mut by_tok) = self.token_streams.lock() {
            let list = by_tok.entry(token_id.to_string()).or_default();
            list.retain(|t| !t.is_cancelled());
            list.push(cancel.clone());
        }
        cancel
    }

    pub fn bind_control_conn(
        &self,
        token_id: &str,
        node_id: &str,
        cancel: StreamCancel,
    ) -> (String, Option<String>) {
        let id = self.seq.fetch_add(1, Ordering::Relaxed) + 1;
        let conn_id = format!("{node_id}-{id}");
        let mut conns = self.conns.lock().ok();
        let mut superseded_id = None;
        let mut superseded_token = None;

        if let Some(ref mut active_map) = conns {
            if let Ok(mut by_node) = self.node_active_conn.lock() {
                if let Some(old_id) = by_node.insert(node_id.to_string(), conn_id.clone()) {
                    if old_id != conn_id {
                        if let Some(old_conn) = active_map.remove(&old_id) {
                            old_conn
                                .control_cancel
                                .cancel_with(CancelReason::SessionSuperseded);
                            for sc in old_conn.stream_cancels {
                                sc.cancel_with(CancelReason::SessionSuperseded);
                            }
                            superseded_token = Some(old_conn.token_id);
                        }
                        superseded_id = Some(old_id);
                    }
                }
            }
            active_map.insert(
                conn_id.clone(),
                ActiveConn {
                    token_id: token_id.to_string(),
                    node_id: node_id.to_string(),
                    control_cancel: cancel,
                    stream_cancels: Vec::new(),
                },
            );
        }
        drop(conns);

        if let Some(old_tok) = superseded_token {
            if let Ok(mut by_tok) = self.token_streams.lock() {
                if let Some(list) = by_tok.get_mut(&old_tok) {
                    list.retain(|t| !t.is_cancelled());
                    if list.is_empty() {
                        by_tok.remove(&old_tok);
                    }
                }
            }
        }
        (conn_id, superseded_id)
    }

    pub fn register_control(&self, token_id: &str, node_id: &str) -> StreamEntry {
        let cancel = self.register_pending_control(token_id);
        let (conn_id, _) = self.bind_control_conn(token_id, node_id, cancel.clone());
        StreamEntry {
            token_id: token_id.to_string(),
            node_id: node_id.to_string(),
            conn_id,
            cancel,
        }
    }

    pub fn attach_data_stream(
        &self,
        token_id: &str,
        node_id: &str,
        conn_id: &str,
    ) -> Option<StreamCancel> {
        let mut conns = self.conns.lock().ok()?;
        let is_active = self
            .node_active_conn
            .lock()
            .ok()?
            .get(node_id)
            .map(String::as_str)
            == Some(conn_id);
        if !is_active {
            return None;
        }
        let conn = conns.get_mut(conn_id)?;
        if conn.node_id != node_id
            || conn.token_id != token_id
            || conn.control_cancel.is_cancelled()
        {
            return None;
        }
        let cancel = StreamCancel::new();
        conn.stream_cancels.retain(|t| !t.is_cancelled());
        conn.stream_cancels.push(cancel.clone());
        if let Ok(mut by_tok) = self.token_streams.lock() {
            let list = by_tok.entry(token_id.to_string()).or_default();
            list.retain(|t| !t.is_cancelled());
            list.push(cancel.clone());
        }
        Some(cancel)
    }

    pub fn release_stream(&self, token_id: &str, conn_id: Option<&str>, cancel: &StreamCancel) {
        cancel.cancel_with(CancelReason::None);
        if let Some(cid) = conn_id {
            if let Ok(mut conns) = self.conns.lock() {
                if let Some(conn) = conns.get_mut(cid) {
                    conn.stream_cancels.retain(|t| !t.is_cancelled());
                }
            }
        }
        if let Ok(mut by_tok) = self.token_streams.lock() {
            if let Some(list) = by_tok.get_mut(token_id) {
                list.retain(|t| !t.is_cancelled());
                if list.is_empty() {
                    by_tok.remove(token_id);
                }
            }
        }
    }

    pub fn remove_control(&self, token_id: &str, conn_id: &str) {
        let mut removed_node = None;
        if let Ok(mut conns) = self.conns.lock() {
            if let Some(conn) = conns.remove(conn_id) {
                removed_node = Some(conn.node_id);
                conn.control_cancel.cancel_with(CancelReason::None);
                for sc in conn.stream_cancels {
                    sc.cancel_with(CancelReason::None);
                }
            }
        }
        if let Some(node_id) = removed_node {
            if let Ok(mut by_node) = self.node_active_conn.lock() {
                if by_node.get(&node_id).map(String::as_str) == Some(conn_id) {
                    by_node.remove(&node_id);
                }
            }
        }
        if let Ok(mut by_tok) = self.token_streams.lock() {
            if let Some(list) = by_tok.get_mut(token_id) {
                list.retain(|t| !t.is_cancelled());
                if list.is_empty() {
                    by_tok.remove(token_id);
                }
            }
        }
    }

    pub fn revoke_token_streams(&self, token_id: &str) -> usize {
        let mut closed = 0usize;
        if let Ok(mut by_tok) = self.token_streams.lock() {
            if let Some(list) = by_tok.remove(token_id) {
                for tok in list {
                    if tok.cancel_with(CancelReason::TokenRevoked) {
                        closed += 1;
                    }
                }
            }
        }
        let mut removed_pairs = Vec::new();
        if let Ok(mut conns) = self.conns.lock() {
            let affected: Vec<String> = conns
                .iter()
                .filter(|(_, c)| c.token_id == token_id)
                .map(|(k, _)| k.clone())
                .collect();
            for cid in affected {
                if let Some(conn) = conns.remove(&cid) {
                    removed_pairs.push((conn.node_id, cid));
                    if conn.control_cancel.cancel_with(CancelReason::TokenRevoked) {
                        closed += 1;
                    }
                    for sc in conn.stream_cancels {
                        if sc.cancel_with(CancelReason::TokenRevoked) {
                            closed += 1;
                        }
                    }
                }
            }
        }
        if !removed_pairs.is_empty() {
            if let Ok(mut by_node) = self.node_active_conn.lock() {
                for (nid, cid) in removed_pairs {
                    if by_node.get(&nid).map(String::as_str) == Some(cid.as_str()) {
                        by_node.remove(&nid);
                    }
                }
            }
        }
        closed
    }
}

#[derive(Clone)]
pub struct TokenStore {
    db: HubDb,
    rng: Arc<SystemRandom>,
    streams: StreamRegistry,
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub fn sha256_digest(raw: &str) -> [u8; 32] {
    let d = digest(&SHA256, raw.as_bytes());
    let mut out = [0u8; 32];
    out.copy_from_slice(d.as_ref());
    out
}

fn hex_prefix(hash: &[u8; 32]) -> String {
    let mut s = String::with_capacity(8);
    for b in &hash[..4] {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

fn token_status(revoked_at_ms: Option<i64>, expires_at_ms: Option<i64>, now: i64) -> &'static str {
    if revoked_at_ms.is_some() {
        "revoked"
    } else if expires_at_ms.map(|e| now >= e).unwrap_or(false) {
        "expired"
    } else {
        "active"
    }
}

impl TokenStore {
    pub fn new(db: HubDb, streams: StreamRegistry) -> Self {
        Self {
            db,
            rng: Arc::new(SystemRandom::new()),
            streams,
        }
    }

    pub fn streams(&self) -> &StreamRegistry {
        &self.streams
    }

    pub fn db(&self) -> &HubDb {
        &self.db
    }

    fn generate_secret(&self) -> Result<(String, String), TokenError> {
        let mut id_bytes = [0u8; 12];
        let mut secret_bytes = [0u8; 32];
        self.rng
            .fill(&mut id_bytes)
            .map_err(|_| TokenError::Random)?;
        self.rng
            .fill(&mut secret_bytes)
            .map_err(|_| TokenError::Random)?;
        let token_id = format!("tok_{}", URL_SAFE_NO_PAD.encode(id_bytes));
        let token = format!("plt_{}", URL_SAFE_NO_PAD.encode(secret_bytes));
        Ok((token_id, token))
    }

    pub fn issue(
        &self,
        node_id: &str,
        label: &str,
        ttl_secs: Option<u64>,
    ) -> Result<IssuedToken, TokenError> {
        let node_id = node_id.trim();
        if node_id.is_empty() || node_id.len() > 128 {
            return Err(TokenError::Invalid(
                "node_id must be 1..=128 non-whitespace chars".into(),
            ));
        }
        let label = label.trim();
        if label.len() > 128 {
            return Err(TokenError::Invalid("label exceeds 128 chars".into()));
        }
        let now = now_ms();
        let expires_at_ms = ttl_secs.map(|s| now.saturating_add((s.max(1) as i64) * 1000));
        let (token_id, raw_token) = self.generate_secret()?;
        let hash = sha256_digest(&raw_token);
        let fp = hex_prefix(&hash);

        self.db.with_conn(|conn| {
            conn.execute(
                "INSERT INTO node_tokens
                 (token_id, node_id, token_hash, fingerprint_prefix, label, created_at_ms, expires_at_ms, revoked_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, NULL)",
                params![token_id, node_id, hash.as_slice(), fp, label, now, expires_at_ms],
            )
        })?;

        Ok(IssuedToken {
            token: raw_token,
            metadata: TokenMetadata {
                token_id,
                node_id: node_id.to_string(),
                label: label.to_string(),
                fingerprint_prefix: fp,
                created_at_ms: now,
                expires_at_ms,
                revoked_at_ms: None,
                status: "active",
            },
        })
    }

    pub fn list(&self, node_filter: Option<&str>) -> Result<Vec<TokenMetadata>, TokenError> {
        let now = now_ms();
        self.db.with_conn(|conn| {
            let mut out = Vec::new();
            if let Some(node_id) = node_filter {
                let mut stmt = conn.prepare(
                    "SELECT token_id, node_id, label, fingerprint_prefix, created_at_ms, expires_at_ms, revoked_at_ms
                     FROM node_tokens WHERE node_id = ?1 ORDER BY created_at_ms DESC",
                )?;
                let rows = stmt.query_map([node_id], |r| {
                    let rev: Option<i64> = r.get(6)?;
                    let exp: Option<i64> = r.get(5)?;
                    Ok(TokenMetadata {
                        token_id: r.get(0)?,
                        node_id: r.get(1)?,
                        label: r.get(2)?,
                        fingerprint_prefix: r.get(3)?,
                        created_at_ms: r.get(4)?,
                        expires_at_ms: exp,
                        revoked_at_ms: rev,
                        status: token_status(rev, exp, now),
                    })
                })?;
                for row in rows {
                    out.push(row?);
                }
            } else {
                let mut stmt = conn.prepare(
                    "SELECT token_id, node_id, label, fingerprint_prefix, created_at_ms, expires_at_ms, revoked_at_ms
                     FROM node_tokens ORDER BY created_at_ms DESC",
                )?;
                let rows = stmt.query_map([], |r| {
                    let rev: Option<i64> = r.get(6)?;
                    let exp: Option<i64> = r.get(5)?;
                    Ok(TokenMetadata {
                        token_id: r.get(0)?,
                        node_id: r.get(1)?,
                        label: r.get(2)?,
                        fingerprint_prefix: r.get(3)?,
                        created_at_ms: r.get(4)?,
                        expires_at_ms: exp,
                        revoked_at_ms: rev,
                        status: token_status(rev, exp, now),
                    })
                })?;
                for row in rows {
                    out.push(row?);
                }
            }
            Ok(out)
        })
        .map_err(TokenError::from)
    }

    pub fn rotate(
        &self,
        token_id: &str,
        grace_ttl_secs: u64,
        label: Option<&str>,
    ) -> Result<(IssuedToken, i64), TokenError> {
        let now = now_ms();
        let old_expires_at_ms = now.saturating_add((grace_ttl_secs.max(1) as i64) * 1000);
        let (new_id, new_raw) = self.generate_secret()?;
        let new_hash = sha256_digest(&new_raw);
        let new_fp = hex_prefix(&new_hash);

        let result = self.db.with_conn(|conn| {
            let tx = conn.unchecked_transaction()?;
            let old_row: Option<(String, String, Option<i64>, Option<i64>)> = tx
                .query_row(
                    "SELECT node_id, label, expires_at_ms, revoked_at_ms FROM node_tokens WHERE token_id = ?1",
                    [token_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .optional()?;
            let Some((node_id, old_label, existing_exp, revoked_at)) = old_row else {
                return Ok(None);
            };
            if revoked_at.is_some() {
                return Ok(Some(Err("cannot rotate a revoked token")));
            }
            if existing_exp.map(|e| now >= e).unwrap_or(false) {
                return Ok(Some(Err("cannot rotate an expired token")));
            }
            let effective_label = label.map(str::trim).unwrap_or(&old_label).to_string();
            if effective_label.len() > 128 {
                return Ok(Some(Err("label exceeds 128 chars")));
            }
            let capped_exp = existing_exp
                .map(|e| e.min(old_expires_at_ms))
                .unwrap_or(old_expires_at_ms);
            tx.execute(
                "UPDATE node_tokens SET expires_at_ms = ?1 WHERE token_id = ?2",
                params![capped_exp, token_id],
            )?;
            tx.execute(
                "INSERT INTO node_tokens
                 (token_id, node_id, token_hash, fingerprint_prefix, label, created_at_ms, expires_at_ms, revoked_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, NULL, NULL)",
                params![
                    new_id,
                    node_id,
                    new_hash.as_slice(),
                    new_fp,
                    effective_label,
                    now
                ],
            )?;
            tx.commit()?;
            Ok(Some(Ok((node_id, effective_label, capped_exp))))
        })?;

        match result {
            None => Err(TokenError::NotFound),
            Some(Err(msg)) => Err(TokenError::Invalid(msg.into())),
            Some(Ok((node_id, effective_label, capped_exp))) => Ok((
                IssuedToken {
                    token: new_raw,
                    metadata: TokenMetadata {
                        token_id: new_id,
                        node_id,
                        label: effective_label,
                        fingerprint_prefix: new_fp,
                        created_at_ms: now,
                        expires_at_ms: None,
                        revoked_at_ms: None,
                        status: "active",
                    },
                },
                capped_exp,
            )),
        }
    }

    pub fn revoke(&self, token_id: &str) -> Result<RevokeResult, TokenError> {
        let now = now_ms();
        let existing: Option<Option<i64>> = self.db.with_conn(|conn| {
            conn.query_row(
                "SELECT revoked_at_ms FROM node_tokens WHERE token_id = ?1",
                [token_id],
                |r| r.get(0),
            )
            .optional()
        })?;
        let Some(prev_revoked) = existing else {
            return Err(TokenError::NotFound);
        };
        let revoked_at_ms = prev_revoked.unwrap_or(now);
        if prev_revoked.is_none() {
            self.db.with_conn(|conn| {
                conn.execute(
                    "UPDATE node_tokens SET revoked_at_ms = ?1 WHERE token_id = ?2",
                    params![revoked_at_ms, token_id],
                )
            })?;
        }
        let closed_streams = self.streams.revoke_token_streams(token_id);
        Ok(RevokeResult {
            token_id: token_id.to_string(),
            revoked_at_ms,
            closed_streams,
        })
    }

    pub fn is_token_active(&self, token_id: &str) -> bool {
        let now = now_ms();
        let row: Option<(Option<i64>, Option<i64>)> = match self
            .db
            .with_read_conn(|conn| {
                conn.query_row(
                    "SELECT expires_at_ms, revoked_at_ms FROM node_tokens WHERE token_id = ?1",
                    [token_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()
            })
            .ok()
            .flatten()
        {
            Some(r) => Some(r),
            None => return false,
        };
        if let Some((expires_at_ms, revoked_at_ms)) = row {
            revoked_at_ms.is_none() && !expires_at_ms.map(|e| now >= e).unwrap_or(false)
        } else {
            false
        }
    }

    pub fn verify_agent_token(&self, node_id: &str, raw_token: &str) -> Option<VerifiedToken> {
        let candidate_hash = sha256_digest(raw_token);
        let now = now_ms();
        let (token_id, stored_node_id, stored_hash, expires_at_ms, revoked_at_ms): (
            String,
            String,
            Vec<u8>,
            Option<i64>,
            Option<i64>,
        ) = self
            .db
            .with_read_conn(|conn| {
                conn.query_row(
                    "SELECT token_id, node_id, token_hash, expires_at_ms, revoked_at_ms
                     FROM node_tokens WHERE token_hash = ?1",
                    [candidate_hash.as_slice()],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
                )
                .optional()
            })
            .ok()??;
        let hash_eq: bool = stored_hash
            .as_slice()
            .ct_eq(candidate_hash.as_slice())
            .into();
        if !hash_eq || stored_node_id != node_id {
            return None;
        }
        if revoked_at_ms.is_some() {
            return None;
        }
        if expires_at_ms.map(|e| now >= e).unwrap_or(false) {
            return None;
        }
        Some(VerifiedToken {
            token_id,
            node_id: stored_node_id,
        })
    }
}
