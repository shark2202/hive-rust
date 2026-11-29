//! Per-`(entry_point, session)` rate-limiting pipeline stage.
//!
//! Parity: `framework/pipeline/stages/rate_limit.py::RateLimitStage`. The
//! stage rejects a request once `max_requests_per_minute` was reached for
//! `<entry_point_id>:<session_id>`; without a session it uses the single
//! shared `"default"` bucket.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// Pipeline stage order (upstream `RateLimitStage.order`).
pub const STAGE_ORDER: i32 = 200;
/// Upstream constructor default.
pub const DEFAULT_MAX_REQUESTS_PER_MINUTE: usize = 60;
/// Upstream minute window.
pub const STAGE_WINDOW: Duration = Duration::from_secs(60);

/// Injected monotonic clock.
pub type NowFn = Arc<dyn Fn() -> Instant + Send + Sync>;

/// Outcome of [`RateLimitStage::process`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PipelineDecision {
    /// The request may continue.
    Continue,
    /// The request is rejected with the upstream reason text.
    Reject { reason: String },
}

impl PipelineDecision {
    /// The upstream `PipelineResult.action` value.
    pub fn action(&self) -> &'static str {
        match self {
            Self::Continue => "continue",
            Self::Reject { .. } => "reject",
        }
    }

    /// Whether the stage rejected the request.
    pub fn is_reject(&self) -> bool {
        matches!(self, Self::Reject { .. })
    }

    /// The upstream `rejection_reason`, when rejected.
    pub fn rejection_reason(&self) -> Option<&str> {
        match self {
            Self::Continue => None,
            Self::Reject { reason } => Some(reason),
        }
    }
}

/// Sliding one-minute request counter per entry point and session.
pub struct RateLimitStage {
    max_requests_per_minute: usize,
    now: NowFn,
    timestamps: Mutex<BTreeMap<String, Vec<Instant>>>,
}

impl RateLimitStage {
    /// Build a stage with the upstream default clock.
    pub fn new(max_requests_per_minute: usize) -> Self {
        Self::with_clock(max_requests_per_minute, Arc::new(Instant::now))
    }

    /// Build a stage with an injected clock (tests never sleep).
    pub fn with_clock(max_requests_per_minute: usize, now: NowFn) -> Self {
        Self {
            max_requests_per_minute,
            now,
            timestamps: Mutex::new(BTreeMap::new()),
        }
    }

    pub fn max_requests_per_minute(&self) -> usize {
        self.max_requests_per_minute
    }

    /// Process one request. `session_id` is `None` when the pipeline context
    /// carried no session state.
    ///
    /// Parity: `RateLimitStage.process` (prune older than 60s, reject at the
    /// limit, otherwise record the request).
    pub fn process(&self, entry_point_id: &str, session_id: Option<&str>) -> PipelineDecision {
        let session_id = session_id.unwrap_or("default");
        let key = format!("{entry_point_id}:{session_id}");
        let now = (self.now)();

        let mut timestamps = lock(&self.timestamps);
        let hits = timestamps.entry(key).or_default();
        hits.retain(|timestamp| now.saturating_duration_since(*timestamp) < STAGE_WINDOW);

        if hits.len() >= self.max_requests_per_minute {
            return PipelineDecision::Reject {
                reason: format!(
                    "Rate limit exceeded: {} req/min for session '{}'",
                    self.max_requests_per_minute, session_id
                ),
            };
        }
        hits.push(now);
        PipelineDecision::Continue
    }
}

impl Default for RateLimitStage {
    fn default() -> Self {
        Self::new(DEFAULT_MAX_REQUESTS_PER_MINUTE)
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FakeClock {
        now: Mutex<Instant>,
    }

    impl FakeClock {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                now: Mutex::new(Instant::now()),
            })
        }

        fn now_fn(self: &Arc<Self>) -> NowFn {
            let clock = Arc::clone(self);
            Arc::new(move || *lock(&clock.now))
        }

        fn advance(&self, delay: Duration) {
            let mut now = lock(&self.now);
            *now += delay;
        }
    }

    fn stage(clock: &Arc<FakeClock>, max: usize) -> RateLimitStage {
        RateLimitStage::with_clock(max, clock.now_fn())
    }

    // Parity: core/framework/pipeline/stages/rate_limit.py::RateLimitStage
    #[test]
    fn allows_up_to_the_limit_then_rejects() {
        let clock = FakeClock::new();
        let stage = stage(&clock, 2);
        assert_eq!(stage.process("api", Some("s1")), PipelineDecision::Continue);
        assert_eq!(stage.process("api", Some("s1")), PipelineDecision::Continue);

        let decision = stage.process("api", Some("s1"));
        assert!(decision.is_reject());
        assert_eq!(decision.action(), "reject");
        assert_eq!(
            decision.rejection_reason(),
            Some("Rate limit exceeded: 2 req/min for session 's1'")
        );
    }

    // Parity: absent session state uses the shared `"default"` bucket.
    #[test]
    fn missing_session_shares_the_default_bucket() {
        let clock = FakeClock::new();
        let stage = stage(&clock, 1);
        assert_eq!(stage.process("api", None), PipelineDecision::Continue);
        let decision = stage.process("api", None);
        assert_eq!(
            decision.rejection_reason(),
            Some("Rate limit exceeded: 1 req/min for session 'default'")
        );
    }

    // Parity: the key is `<entry_point_id>:<session_id>`.
    #[test]
    fn entry_points_and_sessions_are_independent() {
        let clock = FakeClock::new();
        let stage = stage(&clock, 1);
        assert_eq!(stage.process("api", Some("s1")), PipelineDecision::Continue);
        assert!(stage.process("api", Some("s1")).is_reject());
        assert_eq!(stage.process("api", Some("s2")), PipelineDecision::Continue);
        assert_eq!(
            stage.process("other", Some("s1")),
            PipelineDecision::Continue
        );
    }

    // Parity: entries older than 60s are pruned before counting.
    #[test]
    fn window_slides_after_sixty_seconds() {
        let clock = FakeClock::new();
        let stage = stage(&clock, 1);
        assert_eq!(stage.process("api", Some("s1")), PipelineDecision::Continue);
        clock.advance(Duration::from_secs(59));
        assert!(stage.process("api", Some("s1")).is_reject());
        // Exactly 60s later the first hit is pruned (`now - t < 60`).
        clock.advance(Duration::from_secs(1));
        assert_eq!(stage.process("api", Some("s1")), PipelineDecision::Continue);
    }

    #[test]
    fn upstream_defaults_are_exposed() {
        assert_eq!(STAGE_ORDER, 200);
        assert_eq!(DEFAULT_MAX_REQUESTS_PER_MINUTE, 60);
        assert_eq!(RateLimitStage::default().max_requests_per_minute(), 60);
        assert_eq!(PipelineDecision::Continue.action(), "continue");
    }
}
