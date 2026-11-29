//! Thread-safe API key pool with round-robin rotation and cooldowns.
//!
//! Trace: RT-02. Upstream: `framework/llm/key_pool.py`. Reference:
//! `go_hive/go-hive/internal/llm/keypool.go`.
//!
//! Python guards all mutations with a `threading.Lock`; here a `Mutex` plays
//! that role and time is injected so tests never sleep. The "healthy key"
//! rule is `rate_limited_until <= now`; when every key is cooling down the
//! pool returns the one whose cooldown expires soonest (first in key order on
//! a tie, matching Python's `min`).

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};

use crate::clock::{ClockFn, default_clock};
use crate::error::{LlmError, LlmResult};

/// Default cooldown when a caller does not supply one (`retry_after=60.0`).
pub const DEFAULT_RETRY_AFTER: f64 = 60.0;

/// Per-key health counters.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct KeyHealth {
    /// Monotonic timestamp after which the key is healthy again.
    pub rate_limited_until: f64,
    pub consecutive_errors: u64,
    pub total_requests: u64,
    pub total_successes: u64,
}

/// One key's snapshot from [`KeyPool::get_stats`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyStats {
    pub healthy: bool,
    pub requests: u64,
    pub successes: u64,
    pub consecutive_errors: u64,
}

#[derive(Debug, Default)]
struct PoolState {
    index: usize,
    health: HashMap<String, KeyHealth>,
}

/// Round-robin key pool with health tracking.
pub struct KeyPool {
    keys: Vec<String>,
    state: Mutex<PoolState>,
    now: ClockFn,
}

impl KeyPool {
    /// Build a pool with the process monotonic clock.
    ///
    /// Parity: `key_pool.py::KeyPool.__init__` (empty input raises
    /// `ValueError("KeyPool requires at least one key")`).
    pub fn new(keys: Vec<String>) -> LlmResult<Self> {
        Self::with_clock(keys, default_clock())
    }

    /// Build a pool with an injected clock (test seam).
    pub fn with_clock(keys: Vec<String>, now: ClockFn) -> LlmResult<Self> {
        if keys.is_empty() {
            return Err(LlmError::key_pool("KeyPool requires at least one key"));
        }
        let health = keys
            .iter()
            .map(|key| (key.clone(), KeyHealth::default()))
            .collect();
        Ok(Self {
            keys,
            state: Mutex::new(PoolState { index: 0, health }),
            now,
        })
    }

    fn lock(&self) -> MutexGuard<'_, PoolState> {
        // A poisoned lock only means an earlier panic; the counters remain
        // readable, so keep serving rather than propagating a panic.
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Number of keys in the pool.
    pub fn size(&self) -> usize {
        self.keys.len()
    }

    /// Return the next healthy key (round-robin).
    ///
    /// Parity: `key_pool.py::KeyPool.get_key`.
    pub fn get_key(&self) -> String {
        let now = (self.now)();
        let mut state = self.lock();
        for _ in 0..self.keys.len() {
            let key = &self.keys[state.index];
            state.index = (state.index + 1) % self.keys.len();
            if let Some(health) = state.health.get_mut(key)
                && health.rate_limited_until <= now
            {
                health.total_requests += 1;
                return key.clone();
            }
        }
        // All rate-limited: pick the key that expires soonest. Strict `<`
        // keeps the first key on a tie, like Python's `min`.
        let mut soonest = self.keys[0].clone();
        let mut soonest_until = state
            .health
            .get(&soonest)
            .map(|health| health.rate_limited_until)
            .unwrap_or(f64::INFINITY);
        for key in &self.keys[1..] {
            if let Some(health) = state.health.get(key)
                && health.rate_limited_until < soonest_until
            {
                soonest = key.clone();
                soonest_until = health.rate_limited_until;
            }
        }
        if let Some(health) = state.health.get_mut(&soonest) {
            health.total_requests += 1;
        }
        soonest
    }

    /// Mark a key as rate-limited for [`DEFAULT_RETRY_AFTER`] seconds.
    pub fn mark_rate_limited(&self, key: &str) {
        self.mark_rate_limited_for(key, DEFAULT_RETRY_AFTER);
    }

    /// Mark a key as rate-limited for `retry_after` seconds.
    ///
    /// Parity: `key_pool.py::KeyPool.mark_rate_limited`.
    pub fn mark_rate_limited_for(&self, key: &str, retry_after: f64) {
        let now = (self.now)();
        let mut state = self.lock();
        if let Some(health) = state.health.get_mut(key) {
            health.rate_limited_until = now + retry_after;
            health.consecutive_errors += 1;
        }
    }

    /// Record a successful call on `key`.
    ///
    /// Parity: `key_pool.py::KeyPool.mark_success`. Clears the error streak
    /// but not an active cooldown.
    pub fn mark_success(&self, key: &str) {
        let mut state = self.lock();
        if let Some(health) = state.health.get_mut(key) {
            health.consecutive_errors = 0;
            health.total_successes += 1;
        }
    }

    /// Health snapshots keyed by `...` plus the last six characters, in key
    /// order (Python dict insertion order).
    ///
    /// Parity: `key_pool.py::KeyPool.get_stats` (`k[-6:]` is character based).
    pub fn get_stats(&self) -> Vec<(String, KeyStats)> {
        let now = (self.now)();
        let state = self.lock();
        self.keys
            .iter()
            .filter_map(|key| {
                state.health.get(key).map(|health| {
                    let stats = KeyStats {
                        healthy: health.rate_limited_until <= now,
                        requests: health.total_requests,
                        successes: health.total_successes,
                        consecutive_errors: health.consecutive_errors,
                    };
                    (format!("...{}", last_chars(key, 6)), stats)
                })
            })
            .collect()
    }
}

/// Python `key[-6:]` — character based, so non-ASCII keys stay on boundaries.
fn last_chars(value: &str, count: usize) -> String {
    let chars: Vec<char> = value.chars().collect();
    if chars.len() <= count {
        value.to_string()
    } else {
        chars[chars.len() - count..].iter().collect()
    }
}

/// Shared clock handle for tests.
pub fn fixed_clock(seconds: f64) -> ClockFn {
    Arc::new(move || seconds)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn pool(keys: &[&str], now: f64) -> KeyPool {
        let keys: Vec<String> = keys.iter().map(|key| (*key).to_string()).collect();
        KeyPool::with_clock(keys, fixed_clock(now)).unwrap()
    }

    fn stats_for<'a>(stats: &'a [(String, KeyStats)], name: &str) -> &'a KeyStats {
        &stats
            .iter()
            .find(|(key, _)| key == name)
            .unwrap_or_else(|| panic!("missing stat {name}: {stats:?}"))
            .1
    }

    // Parity-exempt: core/framework/llm/key_pool.py has no dedicated Python test.
    #[test]
    fn new_requires_at_least_one_key() {
        let err = match KeyPool::new(Vec::new()) {
            Ok(_) => panic!("expected an error for an empty key pool"),
            Err(err) => err,
        };
        assert_eq!(err.to_string(), "KeyPool requires at least one key");
        let pool = KeyPool::new(vec!["a".into(), "b".into(), "c".into()]).unwrap();
        assert_eq!(pool.size(), 3);
    }

    // Parity-exempt: see `new_requires_at_least_one_key`.
    #[test]
    fn get_key_rotates_round_robin() {
        let pool = pool(&["k1", "k2", "k3"], 100.0);
        let got: Vec<String> = (0..5).map(|_| pool.get_key()).collect();
        assert_eq!(got, ["k1", "k2", "k3", "k1", "k2"]);
        let stats = pool.get_stats();
        assert_eq!(stats_for(&stats, "...k1").requests, 2);
        assert_eq!(stats_for(&stats, "...k2").requests, 2);
        assert_eq!(stats_for(&stats, "...k3").requests, 1);
    }

    // Parity-exempt: see `new_requires_at_least_one_key`.
    #[test]
    fn get_key_skips_rate_limited_keys() {
        let pool = pool(&["k1", "k2", "k3"], 100.0);
        pool.mark_rate_limited_for("k2", 30.0);
        assert_eq!(pool.get_key(), "k1");
        assert_eq!(pool.get_key(), "k3");
        assert_eq!(pool.get_key(), "k1");
        let stats = pool.get_stats();
        assert!(!stats_for(&stats, "...k2").healthy);
        assert!(stats_for(&stats, "...k1").healthy);
        assert!(stats_for(&stats, "...k3").healthy);
    }

    // Parity-exempt: see `new_requires_at_least_one_key`.
    #[test]
    fn get_key_returns_soonest_expiry_when_all_limited() {
        let pool = pool(&["k1", "k2", "k3"], 100.0);
        pool.mark_rate_limited_for("k1", 50.0);
        pool.mark_rate_limited_for("k2", 10.0);
        pool.mark_rate_limited_for("k3", 10.0);
        assert_eq!(pool.get_key(), "k2");
        assert_eq!(stats_for(&pool.get_stats(), "...k2").requests, 1);
    }

    // Parity-exempt: see `new_requires_at_least_one_key`.
    #[test]
    fn keys_become_healthy_after_cooldown() {
        let now = Arc::new(AtomicU64::new(100));
        let clock_now = Arc::clone(&now);
        let clock: ClockFn = Arc::new(move || clock_now.load(Ordering::SeqCst) as f64);
        let pool = KeyPool::with_clock(vec!["k1".into(), "k2".into()], clock).unwrap();
        pool.mark_rate_limited_for("k1", 5.0);
        assert_eq!(pool.get_key(), "k2");
        now.store(106, Ordering::SeqCst);
        assert_eq!(pool.get_key(), "k1");
        assert!(stats_for(&pool.get_stats(), "...k1").healthy);
    }

    // Parity-exempt: see `new_requires_at_least_one_key`.
    #[test]
    fn mark_success_resets_errors_but_not_cooldown() {
        let pool = pool(&["k1"], 100.0);
        pool.mark_rate_limited_for("k1", 10.0);
        pool.mark_success("k1");
        let stats = pool.get_stats();
        let stats = stats_for(&stats, "...k1");
        assert_eq!(stats.consecutive_errors, 0);
        assert_eq!(stats.successes, 1);
        assert!(!stats.healthy);
    }

    // Parity-exempt: see `new_requires_at_least_one_key`.
    #[test]
    fn unknown_keys_are_ignored() {
        let pool = pool(&["k1"], 100.0);
        pool.mark_rate_limited_for("missing", 10.0);
        pool.mark_success("missing");
        let stats = pool.get_stats();
        assert_eq!(stats.len(), 1);
        assert_eq!(stats_for(&stats, "...k1").consecutive_errors, 0);
    }

    // Parity-exempt: see `new_requires_at_least_one_key`.
    #[test]
    fn stats_use_last_six_characters() {
        let pool = pool(&["short", "a-longer-secret"], 100.0);
        let stats = pool.get_stats();
        assert!(stats.iter().any(|(key, _)| key == "...short"));
        assert!(stats.iter().any(|(key, _)| key == "...secret"));
    }

    // Parity-exempt: R-013 — Python slicing is character based.
    #[test]
    fn stats_keys_respect_utf8_char_boundaries() {
        let pool = pool(&["ключ-秘密-key"], 100.0);
        let stats = pool.get_stats();
        assert_eq!(stats[0].0, "...秘密-key");
    }

    // Parity-exempt: see `new_requires_at_least_one_key`.
    #[test]
    fn default_cooldown_is_sixty_seconds_and_boundary_is_healthy() {
        let now = Arc::new(AtomicU64::new(100));
        let clock_now = Arc::clone(&now);
        let clock: ClockFn = Arc::new(move || clock_now.load(Ordering::SeqCst) as f64);
        let pool = KeyPool::with_clock(vec!["k1".into(), "k2".into()], clock).unwrap();
        pool.mark_rate_limited("k1");
        assert_eq!(pool.get_key(), "k2");
        assert_eq!(stats_for(&pool.get_stats(), "...k1").consecutive_errors, 1);

        now.store(159, Ordering::SeqCst);
        assert!(!stats_for(&pool.get_stats(), "...k1").healthy);
        now.store(160, Ordering::SeqCst);
        assert!(stats_for(&pool.get_stats(), "...k1").healthy);
    }
}
