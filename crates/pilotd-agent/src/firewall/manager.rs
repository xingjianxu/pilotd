mod plan;
mod state;

use super::nft;
use plan::Config;
use rand::{rngs::OsRng, TryRngCore};
use serde::Deserialize;
use serde_json::{json, Value};
use state::{installation, Counts, Fingerprint, Installed, Pending, Store};
use std::{
    fmt::Write,
    path::PathBuf,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const FAILED: &str = "failed";
const INVALID: &str = "invalid_request";
const CONFLICT: &str = "conflict";
const PREVIEW_TTL: Duration = Duration::from_secs(120);
const CONFIRM_TTL: Duration = Duration::from_secs(60);

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Action {
    Preview {
        config: Config,
        #[serde(default)]
        recreate: bool,
    },
    Restore {},
    Apply {
        ticket: String,
    },
    Confirm {
        ticket: String,
    },
    Rollback {
        ticket: String,
    },
}

struct Preview {
    plan: Installed,
    base: Option<Fingerprint>,
    approval: Approval,
    from_backup: bool,
}

struct Approval {
    ticket: String,
    actor: String,
    expires: Instant,
}

impl Approval {
    fn new(actor: &str, ttl: Duration) -> Result<Self, &'static str> {
        Ok(Self {
            ticket: token()?,
            actor: actor.into(),
            expires: Instant::now() + ttl,
        })
    }

    fn check(&self, actor: &str, ticket: &str) -> Result<(), &'static str> {
        if self.ticket != ticket {
            return Err("stale");
        }
        if self.actor != actor {
            return Err("denied");
        }
        if Instant::now() >= self.expires {
            return Err("expired");
        }
        Ok(())
    }
}

pub(super) struct Manager {
    store: Result<Store, &'static str>,
    preview: Option<Preview>,
    trial: Option<Approval>,
    error: Option<&'static str>,
}

impl Manager {
    pub(super) fn new(dir: PathBuf) -> Self {
        let store = Store::open(dir);
        let error = store.as_ref().err().copied();
        Self {
            store,
            preview: None,
            trial: None,
            error,
        }
    }

    pub(super) fn status(&self) -> Value {
        let mut status = self.status_json();
        let error = self.store.as_ref().map_err(|e| *e).and_then(|store| {
            if store.state.network != store.network {
                return Err(self.error.unwrap_or(CONFLICT));
            }
            let observed = read_table()?;
            if let Some(pending) = &store.state.pending {
                if !observed
                    .as_ref()
                    .is_some_and(|table| table.matches(&pending.candidate))
                {
                    return Err(self.error.unwrap_or(CONFLICT));
                }
                if let Some(error) = self.error {
                    return Err(error);
                }
                Ok(())
            } else if observed.is_none() && store.state.current.is_some() {
                // A local reset must never be hidden, or trigger a silent re-install.
                status["missing"] = json!(true);
                Ok(())
            } else {
                require_current(store, observed.as_ref())
            }
        });
        if let Err(error) = error {
            status["error"] = json!(error);
        }
        status
    }

    fn status_json(&self) -> Value {
        let Some(store) = self.store.as_ref().ok() else {
            return json!({
                "enabled": true, "config": Config::default(), "pending": null,
                "backup_available": false, "audit": [], "error": self.error
            });
        };
        let pending = store.state.pending.as_ref();
        let config = pending
            .map(|p| p.candidate.config.clone())
            .unwrap_or_else(|| store.state.config());
        let pending = pending.map(|p| {
            let seconds_remaining = self
                .trial
                .as_ref()
                .map(|trial| {
                    trial
                        .expires
                        .saturating_duration_since(Instant::now())
                        .as_secs()
                        .min(p.confirm_by.saturating_sub(now()).max(0) as u64)
                })
                .unwrap_or(0);
            json!({"confirm_by": p.confirm_by, "seconds_remaining": seconds_remaining})
        });
        json!({
            "enabled": true, "config": config, "pending": pending,
            "backup_available": store.state.backup.is_some(),
            "audit": store.state.audit
        })
    }

    pub(super) fn tick(&mut self) -> Result<(), &'static str> {
        let store = self.store.as_mut().map_err(|e| *e)?;
        if store.state.network != store.network {
            let result = if store.state.network.same_boot(&store.network) {
                Err(CONFLICT)
            } else {
                recover_after_boot(store)
            };
            self.error = result.err();
            return result;
        }
        if store.state.pending.as_ref().is_some_and(|pending| {
            let active = self
                .trial
                .as_ref()
                .is_some_and(|trial| Instant::now() < trial.expires);
            !active || now() >= pending.confirm_by
        }) {
            let result = self.force_rollback();
            self.error = result.err();
            return result;
        }
        Ok(())
    }

    pub(super) fn force_rollback(&mut self) -> Result<(), &'static str> {
        self.preview = None;
        self.trial = None;
        let store = self.store.as_mut().map_err(|e| *e)?;
        if !store.state.network.same_boot(&store.network) {
            // The old trial cannot survive a kernel reboot. Only enabled management reinstalls
            // the last confirmed policy in tick.
            return Ok(());
        }
        if store.state.network != store.network {
            return Err(CONFLICT);
        }
        let result = rollback(store);
        self.error = result.err();
        result
    }

    pub(super) fn execute(&mut self, actor: &str, query: &[u8]) -> Result<Value, &'static str> {
        if actor.is_empty()
            || actor.len() > 128
            || !actor
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
            || query.len() > 32 * 1024
        {
            return Err(INVALID);
        }
        let action = serde_json::from_slice(query).map_err(|_| INVALID)?;
        let awaiting_confirmation = self.trial.is_some();
        self.tick()?;
        if awaiting_confirmation
            && self.trial.is_none()
            && matches!(action, Action::Confirm { .. } | Action::Rollback { .. })
        {
            return Err("expired");
        }
        self.perform(actor, action)
    }

    fn perform(&mut self, actor: &str, action: Action) -> Result<Value, &'static str> {
        match action {
            Action::Preview { config, recreate } => self.prepare(actor, config, false, recreate),
            Action::Restore {} => {
                let store = self.store.as_ref().map_err(|e| *e)?;
                let config = store.state.backup.clone().ok_or("stale")?;
                self.prepare(actor, config, true, false)
            }
            Action::Apply { ticket } => self.apply(actor, &ticket),
            Action::Confirm { ticket } => self.finish(actor, &ticket, true),
            Action::Rollback { ticket } => self.finish(actor, &ticket, false),
        }
    }

    fn prepare(
        &mut self,
        actor: &str,
        config: Config,
        from_backup: bool,
        recreate: bool,
    ) -> Result<Value, &'static str> {
        let store = self.store.as_ref().map_err(|e| *e)?;
        if store.state.pending.is_some() {
            return Err("busy");
        }
        config.validate()?;
        let observed = read_table()?;
        if recreate {
            if observed.is_some() || store.state.current.is_none() {
                return Err(CONFLICT);
            }
        } else {
            require_current(store, observed.as_ref())?;
        }
        let plan = installation(config)?;
        let base = observed.map(|table| table.fingerprint);
        let batch = render_batch(base.as_ref(), Some(&plan));
        nft::run(&batch, true).map_err(|e| if e == FAILED { INVALID } else { e })?;
        let approval = Approval::new(actor, PREVIEW_TTL)?;
        let reply = json!({
            "ticket": approval.ticket, "expires_at": now() + PREVIEW_TTL.as_secs() as i64,
            "seconds_remaining": PREVIEW_TTL.as_secs(), "ruleset": batch, "config": plan.config
        });
        self.preview = Some(Preview {
            plan,
            base,
            approval,
            from_backup,
        });
        Ok(reply)
    }

    fn apply(&mut self, actor: &str, ticket: &str) -> Result<Value, &'static str> {
        self.preview
            .as_ref()
            .ok_or("stale")?
            .approval
            .check(actor, ticket)?;
        let preview = self.preview.take().ok_or("stale")?;
        let store = self.store.as_mut().map_err(|e| *e)?;
        if store.state.pending.is_some() {
            return Err("busy");
        }
        let observed = read_table()?;
        if observed.is_some() {
            require_current(store, observed.as_ref())?;
        }
        if observed.as_ref().map(|table| &table.fingerprint) != preview.base.as_ref() {
            return Err(CONFLICT);
        }

        let approval = Approval::new(actor, CONFIRM_TTL)?;
        let confirm_by = now() + CONFIRM_TTL.as_secs() as i64;
        let mut next = store.state.clone();
        let range = Some((
            Counts::from(&next.config()),
            Counts::from(&preview.plan.config),
        ));
        next.pending = Some(Pending {
            recreate: preview.base.is_none() && next.current.is_some(),
            candidate: preview.plan,
            rollback_marker: token()?,
            confirm_by,
            from_backup: preview.from_backup,
        });
        next.record("apply_started", Some(preview.from_backup), range);
        let batch = render_batch(
            preview.base.as_ref(),
            next.pending.as_ref().map(|p| &p.candidate),
        );
        // Persist rollback information before sending a batch. If the result is lost, the next
        // watchdog tick or Agent startup inspects the kernel and rolls back the staged policy.
        store.save(next)?;
        if let Err(error) = nft::run(&batch, false) {
            let mut next = store.state.clone();
            next.record("apply_failed", Some(preview.from_backup), range);
            let _ = store.save(next);
            return Err(error);
        }
        let mut next = store.state.clone();
        let candidate = &mut next.pending.as_mut().ok_or(FAILED)?.candidate;
        candidate.fingerprint = Some(observe_installation(candidate)?);
        next.record("applied", Some(preview.from_backup), range);
        store.save(next)?;
        if Instant::now() >= approval.expires || now() >= confirm_by {
            self.force_rollback()?;
            return Err("expired");
        }
        let remaining = approval
            .expires
            .saturating_duration_since(Instant::now())
            .as_secs();
        let ticket = approval.ticket.clone();
        self.trial = Some(approval);
        self.error = None;
        Ok(json!({
            "ticket": ticket, "confirm_by": confirm_by, "seconds_remaining": remaining,
            "management": self.status_json()
        }))
    }

    fn finish(&mut self, actor: &str, ticket: &str, confirm: bool) -> Result<Value, &'static str> {
        self.trial.as_ref().ok_or("stale")?.check(actor, ticket)?;
        let missing_after_rollback = self
            .store
            .as_ref()
            .ok()
            .and_then(|s| s.state.pending.as_ref())
            .is_some_and(|p| p.recreate);
        if confirm {
            let store = self.store.as_mut().map_err(|e| *e)?;
            let mut next = store.state.clone();
            let pending = next.pending.take().ok_or("stale")?;
            observe_installation(&pending.candidate)?;
            self.trial.as_ref().ok_or("stale")?.check(actor, ticket)?;
            if now() >= pending.confirm_by {
                self.force_rollback()?;
                return Err("expired");
            }
            let prior = next.config();
            let range = Some((
                Counts::from(&prior),
                Counts::from(&pending.candidate.config),
            ));
            next.backup = Some(prior);
            next.current = Some(pending.candidate);
            next.record("confirmed", Some(pending.from_backup), range);
            store.save(next)?;
            self.preview = None;
            self.trial = None;
        } else {
            self.force_rollback()?;
        }
        self.error = None;
        let mut status = self.status_json();
        if !confirm && missing_after_rollback {
            status["missing"] = json!(true);
        }
        Ok(json!({"management": status}))
    }
}

struct Observation {
    marker: String,
    fingerprint: Fingerprint,
}

impl Observation {
    fn matches(&self, expected: &Installed) -> bool {
        self.marker == expected.marker
            && expected
                .fingerprint
                .as_ref()
                .is_none_or(|fingerprint| fingerprint == &self.fingerprint)
    }
}

fn read_table() -> Result<Option<Observation>, &'static str> {
    let raw = match nft::run("list table inet pilotd", false) {
        Ok(raw) => raw,
        Err("not_found") => return Ok(None),
        Err(error) => return Err(error),
    };
    Ok(Some(parse_observation(raw)?))
}

fn parse_observation(mut raw: Value) -> Result<Observation, &'static str> {
    let entries = raw["nftables"].as_array_mut().ok_or(FAILED)?;
    entries.retain(|entry| entry.get("metainfo").is_none());
    let table = entries
        .iter()
        .find_map(|entry| entry.get("table"))
        .ok_or(FAILED)?;
    if table["family"].as_str() != Some("inet") || table["name"].as_str() != Some("pilotd") {
        return Err(FAILED);
    }
    let handle = table["handle"].as_u64().filter(|h| *h != 0).ok_or(FAILED)?;
    let marker = table["comment"]
        .as_str()
        .and_then(|comment| comment.strip_prefix("pilotd:"))
        .filter(|marker| valid_token(marker))
        .unwrap_or_default()
        .to_owned();
    for entry in entries.iter_mut() {
        let object = entry
            .as_object_mut()
            .and_then(|object| object.values_mut().next())
            .and_then(Value::as_object_mut)
            .ok_or(FAILED)?;
        object.remove("handle");
        if let Some(expr) = object.get_mut("expr").and_then(Value::as_array_mut) {
            for statement in expr {
                if let Some(counter) = statement.get_mut("counter").and_then(Value::as_object_mut) {
                    counter.remove("packets");
                    counter.remove("bytes");
                }
            }
        }
    }
    // Stable identifier for comparison with our last observed structure. Packet counters
    // and kernel-assigned handles are excluded from the rules comparison.
    let rules = serde_json::to_vec(entries)
        .map_err(|_| FAILED)?
        .into_iter()
        .fold(0xcbf2_9ce4_8422_2325u64, |hash, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3)
        });
    Ok(Observation {
        marker,
        fingerprint: Fingerprint { handle, rules },
    })
}

fn observe_installation(expected: &Installed) -> Result<Fingerprint, &'static str> {
    read_table()?
        .filter(|table| table.matches(expected))
        .map(|table| table.fingerprint)
        .ok_or(CONFLICT)
}

fn require_current(store: &Store, observed: Option<&Observation>) -> Result<(), &'static str> {
    match (observed, store.state.current.as_ref()) {
        (None, None) => Ok(()),
        (Some(observed), Some(current)) if observed.matches(current) => Ok(()),
        _ => Err(CONFLICT),
    }
}

fn render_batch(base: Option<&Fingerprint>, desired: Option<&Installed>) -> String {
    let mut result = String::new();
    if let Some(base) = base {
        // Never delete a same-name table that was recreated after the observation.
        writeln!(result, "delete table inet handle {}", base.handle).expect("append to String");
    }
    if let Some(desired) = desired {
        // create uses exclusivity. A foreign table that appeared after the observation causes
        // the whole batch to fail instead of being implicitly reused by add.
        result.push_str(&desired.config.render(&desired.marker));
    }
    result
}

fn rollback(store: &mut Store) -> Result<(), &'static str> {
    let Some(pending) = store.state.pending.as_ref() else {
        return Ok(());
    };
    let from_backup = pending.from_backup;
    let range = Some((
        Counts::from(&pending.candidate.config),
        Counts::from(&store.state.config()),
    ));
    let observed = read_table()?;
    let mut next = store.state.clone();
    if pending.recreate {
        // During a re-creation the last confirmed plan was on disk only.
        // Roll back to absence even after a crash between delete and save.
        if let Some(observed) = observed {
            if !observed.matches(&pending.candidate) {
                return Err(CONFLICT);
            }
            nft::run(&render_batch(Some(&observed.fingerprint), None), false)?;
        }
    } else if require_current(store, observed.as_ref()).is_err() {
        let mut desired = next.current.clone().map(|mut installed| {
            installed.marker.clone_from(&pending.rollback_marker);
            installed.fingerprint = None;
            installed
        });
        match observed.as_ref() {
            Some(table) if table.matches(&pending.candidate) => {
                nft::run(
                    &render_batch(Some(&table.fingerprint), desired.as_ref()),
                    false,
                )?;
            }
            None => {
                // The trial was removed externally. Exclusive create can only restore
                // our former table if nobody has claimed its name in the meantime.
                nft::run(&render_batch(None, desired.as_ref()), false)?;
            }
            Some(table) if desired.as_ref().is_some_and(|old| table.matches(old)) => {}
            Some(_) => return Err(CONFLICT),
        }
        if let Some(desired) = &mut desired {
            desired.fingerprint = Some(observe_installation(desired)?);
        } else if read_table()?.is_some() {
            return Err(CONFLICT);
        }
        next.current = desired;
    }
    next.pending = None;
    next.record("rolled_back", Some(from_backup), range);
    store.save(next)
}

fn recover_after_boot(store: &mut Store) -> Result<(), &'static str> {
    let observed = read_table()?;
    let mut next = store.state.clone();
    if let Some(current) = &mut next.current {
        let expected_rules = current.fingerprint.as_ref().ok_or(FAILED)?.rules;
        let fingerprint = if let Some(observed) = observed {
            if observed.marker != current.marker || observed.fingerprint.rules != expected_rules {
                return Err(CONFLICT);
            }
            observed.fingerprint
        } else {
            nft::run(&render_batch(None, Some(current)), false)?;
            let mut installed = current.clone();
            installed.fingerprint = None;
            observe_installation(&installed)?
        };
        current.fingerprint = Some(fingerprint);
        let range = Some((Counts::default(), Counts::from(&current.config)));
        next.record("recovered", None, range);
    } else if observed.is_some() {
        return Err(CONFLICT);
    }
    if let Some(pending) = next.pending.take() {
        let range = Some((
            Counts::from(&pending.candidate.config),
            Counts::from(&next.config()),
        ));
        next.record("rolled_back", Some(pending.from_backup), range);
    }
    next.network = store.network.clone();
    store.save(next)
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

fn token() -> Result<String, &'static str> {
    let mut bytes = [0u8; 24];
    OsRng.try_fill_bytes(&mut bytes).map_err(|_| FAILED)?;
    let mut hex = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        write!(hex, "{byte:02x}").expect("append to String");
    }
    Ok(hex)
}

fn valid_token(token: &str) -> bool {
    token.len() == 48 && token.bytes().all(|byte| byte.is_ascii_hexdigit())
}

#[cfg(test)]
mod tests;
