use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use ring::rand::{SecureRandom, SystemRandom};
use subtle::ConstantTimeEq;
use tokio_util::sync::CancellationToken;

pub const SESSION_COOKIE_NAME: &str = "pilotd_session";
const MAX_SESSIONS: usize = 1024;

#[derive(Clone)]
pub struct CreatedSession {
    pub session_id: String,
    pub csrf_token: String,
    pub expires_at_ms: i64,
    pub ttl_secs: u64,
}

impl fmt::Debug for CreatedSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CreatedSession")
            .field("session_id", &"[REDACTED]")
            .field("csrf_token", &"[REDACTED]")
            .field("expires_at_ms", &self.expires_at_ms)
            .field("ttl_secs", &self.ttl_secs)
            .finish()
    }
}

#[derive(Clone)]
pub struct SessionInfo {
    pub csrf_token: String,
    pub expires_at_ms: i64,
    // Correlates multi-step process operations. This value is not a credential.
    pub(crate) process_actor: String,
}

impl fmt::Debug for SessionInfo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SessionInfo")
            .field("csrf_token", &"[REDACTED]")
            .field("expires_at_ms", &self.expires_at_ms)
            .finish()
    }
}

struct SessionRecord {
    csrf_token: String,
    process_actor: String,
    expires_at: Instant,
    expires_at_ms: i64,
    ws_tokens: Vec<CancellationToken>,
}

#[derive(Clone)]
pub struct SessionStore {
    ttl: Duration,
    rng: Arc<SystemRandom>,
    sessions: Arc<Mutex<HashMap<String, SessionRecord>>>,
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

impl SessionStore {
    pub fn new(ttl_secs: u64) -> Self {
        Self {
            ttl: Duration::from_secs(ttl_secs.max(1)),
            rng: Arc::new(SystemRandom::new()),
            sessions: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn ttl_secs(&self) -> u64 {
        self.ttl.as_secs()
    }

    fn random_token(&self) -> Result<String, ring::error::Unspecified> {
        let mut buf = [0u8; 32];
        self.rng.fill(&mut buf)?;
        Ok(URL_SAFE_NO_PAD.encode(buf))
    }

    fn sweep_locked(map: &mut HashMap<String, SessionRecord>, now: Instant) {
        let expired: Vec<String> = map
            .iter()
            .filter(|(_, rec)| now >= rec.expires_at)
            .map(|(k, _)| k.clone())
            .collect();
        for key in expired {
            if let Some(rec) = map.remove(&key) {
                for tok in rec.ws_tokens {
                    tok.cancel();
                }
            }
        }
    }

    pub fn sweep_expired(&self) {
        if let Ok(mut guard) = self.sessions.lock() {
            Self::sweep_locked(&mut guard, Instant::now());
        }
    }

    pub fn create(&self) -> Result<CreatedSession, ring::error::Unspecified> {
        let session_id = self.random_token()?;
        let csrf_token = self.random_token()?;
        let process_actor = self.random_token()?;
        let now = Instant::now();
        let expires_at = now + self.ttl;
        let expires_at_ms =
            now_ms().saturating_add(i64::try_from(self.ttl.as_millis()).unwrap_or(i64::MAX));

        if let Ok(mut guard) = self.sessions.lock() {
            Self::sweep_locked(&mut guard, now);
            if guard.len() >= MAX_SESSIONS {
                if let Some(oldest_key) = guard
                    .iter()
                    .min_by_key(|(_, rec)| rec.expires_at)
                    .map(|(k, _)| k.clone())
                {
                    if let Some(rec) = guard.remove(&oldest_key) {
                        for tok in rec.ws_tokens {
                            tok.cancel();
                        }
                    }
                }
            }
            guard.insert(
                session_id.clone(),
                SessionRecord {
                    csrf_token: csrf_token.clone(),
                    process_actor,
                    expires_at,
                    expires_at_ms,
                    ws_tokens: Vec::new(),
                },
            );
        }

        Ok(CreatedSession {
            session_id,
            csrf_token,
            expires_at_ms,
            ttl_secs: self.ttl.as_secs(),
        })
    }

    pub fn get(&self, session_id: &str) -> Option<SessionInfo> {
        let now = Instant::now();
        let mut guard = self.sessions.lock().ok()?;
        Self::sweep_locked(&mut guard, now);
        let rec = guard.get(session_id)?;
        Some(SessionInfo {
            csrf_token: rec.csrf_token.clone(),
            expires_at_ms: rec.expires_at_ms,
            process_actor: rec.process_actor.clone(),
        })
    }

    pub fn verify_csrf(&self, session_id: &str, csrf_header: &str) -> Option<SessionInfo> {
        let info = self.get(session_id)?;
        let ok: bool = info
            .csrf_token
            .as_bytes()
            .ct_eq(csrf_header.as_bytes())
            .into();
        if ok {
            Some(info)
        } else {
            None
        }
    }

    pub fn register_ws(&self, session_id: &str) -> Option<CancellationToken> {
        let now = Instant::now();
        let mut guard = self.sessions.lock().ok()?;
        Self::sweep_locked(&mut guard, now);
        let rec = guard.get_mut(session_id)?;
        rec.ws_tokens.retain(|t| !t.is_cancelled());
        let cancel = CancellationToken::new();
        rec.ws_tokens.push(cancel.clone());
        Some(cancel)
    }

    pub fn release_ws(&self, session_id: &str, cancel: &CancellationToken) {
        cancel.cancel();
        if let Ok(mut guard) = self.sessions.lock() {
            if let Some(rec) = guard.get_mut(session_id) {
                rec.ws_tokens.retain(|t| !t.is_cancelled());
            }
        }
    }

    pub fn logout(&self, session_id: &str) -> bool {
        let mut guard = match self.sessions.lock() {
            Ok(g) => g,
            Err(_) => return false,
        };
        if let Some(rec) = guard.remove(session_id) {
            for tok in rec.ws_tokens {
                tok.cancel();
            }
            true
        } else {
            false
        }
    }

    pub fn close_all(&self) {
        if let Ok(mut guard) = self.sessions.lock() {
            for (_, rec) in guard.drain() {
                for tok in rec.ws_tokens {
                    tok.cancel();
                }
            }
        }
    }
}
