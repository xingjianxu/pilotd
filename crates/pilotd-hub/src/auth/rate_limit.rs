use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const WINDOW: Duration = Duration::from_secs(60);
const MAX_TRACKED_IPS: usize = 4096;

struct Bucket {
    count: u32,
    window_start: Instant,
}

#[derive(Clone)]
pub struct LoginRateLimiter {
    max_attempts: u32,
    buckets: Arc<Mutex<HashMap<IpAddr, Bucket>>>,
}

impl LoginRateLimiter {
    pub fn new(max_attempts_per_min: u32) -> Self {
        Self {
            max_attempts: max_attempts_per_min.max(1),
            buckets: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn check_allowed(&self, ip: IpAddr) -> Result<(), u64> {
        let now = Instant::now();
        let mut guard = match self.buckets.lock() {
            Ok(g) => g,
            Err(_) => return Ok(()),
        };
        guard.retain(|_, b| now.duration_since(b.window_start) < WINDOW);
        if let Some(bucket) = guard.get(&ip) {
            if bucket.count >= self.max_attempts {
                let elapsed = now.duration_since(bucket.window_start);
                let retry_after = WINDOW.saturating_sub(elapsed).as_secs().max(1);
                return Err(retry_after);
            }
        }
        Ok(())
    }

    pub fn record_failure(&self, ip: IpAddr) {
        let now = Instant::now();
        let mut guard = match self.buckets.lock() {
            Ok(g) => g,
            Err(_) => return,
        };
        guard.retain(|_, b| now.duration_since(b.window_start) < WINDOW);
        if guard.len() >= MAX_TRACKED_IPS && !guard.contains_key(&ip) {
            if let Some(oldest_ip) = guard
                .iter()
                .min_by_key(|(_, b)| b.window_start)
                .map(|(k, _)| *k)
            {
                guard.remove(&oldest_ip);
            }
        }
        let entry = guard.entry(ip).or_insert(Bucket {
            count: 0,
            window_start: now,
        });
        entry.count = entry.count.saturating_add(1);
    }

    pub fn clear(&self, ip: IpAddr) {
        if let Ok(mut guard) = self.buckets.lock() {
            guard.remove(&ip);
        }
    }
}
