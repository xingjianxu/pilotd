use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::Serialize;

const LEASE: Duration = Duration::from_secs(15);
const WINDOW: Duration = Duration::from_secs(60);
const MAX_TIMINGS: usize = 256;
const MIN_PERCENTILE_POINTS: usize = 20;

#[derive(Debug, Default)]
pub(super) struct Observations {
    active: AtomicBool,
    window: Mutex<Option<Window>>,
}

#[derive(Debug)]
struct Window {
    started: Instant,
    expires: Instant,
    modules: HashMap<String, History>,
}

#[derive(Debug, Default)]
struct History {
    timings: VecDeque<(Instant, u64)>,
    last_success: Option<Instant>,
    timeouts: u64,
    missed_periods: u64,
    latest_output: Option<CollectionOutputSize>,
}

#[derive(Clone, Copy, Debug, Serialize)]
pub(super) struct CollectionOutputSize {
    pub samples: usize,
    pub encoded_bytes: usize,
}

#[derive(Debug, Serialize)]
pub(crate) struct CollectionObservation {
    latest_ms: Option<f64>,
    p95_ms: Option<f64>,
    maximum_ms: Option<f64>,
    timing_count: usize,
    last_success_age_ms: Option<u64>,
    timeouts: u64,
    missed_periods: u64,
    latest_output: Option<CollectionOutputSize>,
}

#[derive(Debug)]
pub(super) struct CollectionTick {
    pub started: Instant,
    pub completed: Instant,
    pub timeout: bool,
    pub missed_periods: u64,
    pub output: Option<CollectionOutputSize>,
}

impl Observations {
    pub(super) fn active(&self) -> bool {
        self.active.load(Ordering::Relaxed)
    }

    pub(super) fn record(&self, id: &str, tick: CollectionTick) {
        let Ok(mut guard) = self.window.lock() else {
            return;
        };
        let Some(window) = guard.as_mut() else {
            return;
        };
        if tick.started < window.started || tick.completed >= window.expires {
            return;
        }
        let entry = window.modules.entry(id.into()).or_default();
        entry.prune(tick.completed);
        if entry.timings.len() >= MAX_TIMINGS {
            entry.timings.pop_front();
        }
        entry.timings.push_back((
            tick.completed,
            tick.completed.duration_since(tick.started).as_micros() as u64,
        ));
        if tick.output.is_some() {
            entry.last_success = Some(tick.completed);
        }
        entry.latest_output = tick.output;
        entry.timeouts = entry.timeouts.saturating_add(u64::from(tick.timeout));
        entry.missed_periods = entry.missed_periods.saturating_add(tick.missed_periods);
    }

    pub(super) fn refresh(self: &Arc<Self>) {
        let now = Instant::now();
        let Ok(mut guard) = self.window.lock() else {
            return;
        };
        let wake_task = guard.as_ref().is_none_or(|window| now >= window.expires);
        let window = guard.get_or_insert_with(|| Window {
            started: now,
            expires: now,
            modules: HashMap::new(),
        });
        if now >= window.expires {
            window.started = now;
            window.modules.clear();
        }
        window.expires = now + LEASE;
        self.active.store(true, Ordering::Relaxed);
        // Renewal only moves the deadline. One task handles expiry per observation window.
        if wake_task {
            let this = self.clone();
            let started = window.started;
            tokio::spawn(async move { this.expire(started).await });
        }
    }

    pub(super) fn snapshot(&self) -> HashMap<String, CollectionObservation> {
        let now = Instant::now();
        let Ok(mut guard) = self.window.lock() else {
            return HashMap::new();
        };
        let Some(window) = guard.as_mut().filter(|w| now < w.expires) else {
            return HashMap::new();
        };
        window
            .modules
            .iter_mut()
            .map(|(id, history)| (id.clone(), history.snapshot(now)))
            .collect()
    }

    pub(super) fn clear(&self) {
        if let Ok(mut guard) = self.window.lock() {
            self.active.store(false, Ordering::Relaxed);
            *guard = None;
        }
    }

    async fn expire(self: Arc<Self>, started: Instant) {
        loop {
            let deadline = {
                let Ok(mut guard) = self.window.lock() else {
                    return;
                };
                let Some(window) = guard.as_ref() else {
                    return;
                };
                if started != window.started {
                    return;
                }
                if Instant::now() >= window.expires {
                    self.active.store(false, Ordering::Relaxed);
                    *guard = None;
                    return;
                }
                window.expires
            };
            tokio::time::sleep_until(deadline.into()).await;
        }
    }
}

impl History {
    fn prune(&mut self, now: Instant) {
        while self
            .timings
            .front()
            .is_some_and(|(at, _)| now.saturating_duration_since(*at) > WINDOW)
        {
            self.timings.pop_front();
        }
    }

    fn snapshot(&mut self, now: Instant) -> CollectionObservation {
        self.prune(now);
        let latest = self.timings.back().map(|(_, us)| *us as f64 / 1_000.0);
        let maximum = self.timings.iter().map(|(_, us)| *us).max();
        let p95_ms = if self.timings.len() >= MIN_PERCENTILE_POINTS {
            let mut durations: Vec<_> = self.timings.iter().map(|(_, us)| *us).collect();
            let rank = (durations.len() * 95).div_ceil(100) - 1;
            let (_, us, _) = durations.select_nth_unstable(rank);
            Some(*us as f64 / 1_000.0)
        } else {
            None
        };
        CollectionObservation {
            latest_ms: latest,
            p95_ms,
            maximum_ms: maximum.map(|us| us as f64 / 1_000.0),
            timing_count: self.timings.len(),
            last_success_age_ms: self
                .last_success
                .map(|at| now.saturating_duration_since(at).as_millis() as u64),
            timeouts: self.timeouts,
            missed_periods: self.missed_periods,
            latest_output: self.latest_output,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn late_read_after_disconnect_does_not_renew_observation() {
        let window = Arc::new(Observations::default());
        window.refresh();
        assert!(window.active());
        window.clear();
        assert!(window.snapshot().is_empty());
        assert!(!window.active());
    }

    #[test]
    fn percentile_requires_samples_and_expires_old_measurements() {
        let mut history = History::default();
        let now = Instant::now();
        for ms in 1..20 {
            history.timings.push_back((now, ms * 1_000));
        }
        assert_eq!(history.snapshot(now).p95_ms, None);
        history.timings.push_back((now, 20_000));
        let snapshot = history.snapshot(now);
        assert_eq!(snapshot.p95_ms, Some(19.0));
        assert_eq!(snapshot.timing_count, 20);
        assert_eq!(
            history
                .snapshot(now + WINDOW + Duration::from_millis(1))
                .latest_ms,
            None
        );
    }
}
