//! Process-wide pacer for outbound calls (LLM requests and tool runs).
//!
//! Parity: `framework/pipeline/stages/rate_limit.py::RateLimitStage` is the
//! upstream knob (`max_requests_per_minute` per session). This port keeps the
//! same minute-window rejection, adds min-interval pacing and waits briefly
//! (`calls.max_wait_s`) before returning a retryable error instead of failing
//! the turn outright. Reference: `go_hive/go-hive/internal/ratelimit/
//! call_limiter.go`; the config plumbing and the wait budget are Go-only
//! extensions (marked `Parity-exempt`).

use std::collections::BTreeMap;
use std::error::Error;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use serde_json::{Map, Value};

use crate::limits::coerce_int;

/// Bucket every LLM request is paced under.
pub const CALL_BUCKET_LLM: &str = "llm";
/// Shared bucket every tool execution falls back to.
pub const CALL_BUCKET_TOOLS: &str = "tools";
/// Default wait budget before refusing with a retryable error.
pub const DEFAULT_CALL_MAX_WAIT: Duration = Duration::from_secs(5);
/// Sliding window for `requests_per_minute`.
pub const CALL_WINDOW: Duration = Duration::from_secs(60);

/// Injected monotonic clock.
pub type NowFn = Arc<dyn Fn() -> Instant + Send + Sync>;
/// Injected sleep (tests advance a fake clock instead of sleeping).
pub type SleepFn = Arc<dyn Fn(Duration) + Send + Sync>;

/// One pacing bucket. Zero `per_minute` and zero `min_interval` disables it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CallLimitSpec {
    pub key: String,
    pub per_minute: u32,
    pub min_interval: Duration,
}

impl CallLimitSpec {
    pub fn new(key: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            per_minute: 0,
            min_interval: Duration::ZERO,
        }
    }

    fn is_disabled(&self) -> bool {
        self.per_minute == 0 && self.min_interval.is_zero()
    }
}

/// Pacer options. The default is production behaviour with no wait budget.
#[derive(Clone)]
pub struct CallLimiterOptions {
    pub max_wait: Duration,
    pub now: Option<NowFn>,
    pub sleep: Option<SleepFn>,
}

impl Default for CallLimiterOptions {
    fn default() -> Self {
        Self {
            max_wait: Duration::ZERO,
            now: None,
            sleep: None,
        }
    }
}

/// A pacing rejection. Retryable: the caller may re-issue the same call after
/// [`CallLimitError::retry_after`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CallLimitError {
    pub key: String,
    pub retry_after: Duration,
    pub per_minute: u32,
    pub min_interval: Duration,
}

impl CallLimitError {
    /// Machine-readable retry delay.
    pub fn retry_after(&self) -> Duration {
        self.retry_after
    }

    /// Machine-readable retry delay in seconds.
    pub fn retry_after_seconds(&self) -> f64 {
        self.retry_after.as_secs_f64()
    }

    /// Always true: re-issuing after `retry_after` is safe.
    pub fn is_retryable(&self) -> bool {
        true
    }

    /// The bucket that refused the call.
    pub fn key(&self) -> &str {
        &self.key
    }

    /// The per-minute limit, if one applies.
    pub fn per_minute(&self) -> u32 {
        self.per_minute
    }

    fn limit_description(&self) -> Option<String> {
        match (self.per_minute, self.min_interval) {
            (per_minute, min_interval) if per_minute > 0 && !min_interval.is_zero() => {
                Some(format!(
                    "{per_minute} requests/minute and one every {:.2}s",
                    min_interval.as_secs_f64()
                ))
            }
            (per_minute, _) if per_minute > 0 => Some(format!("{per_minute} requests/minute")),
            (_, min_interval) if !min_interval.is_zero() => Some(format!(
                "one request every {:.2}s",
                min_interval.as_secs_f64()
            )),
            _ => None,
        }
    }
}

impl std::fmt::Display for CallLimitError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.limit_description() {
            Some(limit) => write!(
                formatter,
                "rate limit: {} allows {}; retry in {:.1}s",
                self.key,
                limit,
                self.retry_after.as_secs_f64()
            ),
            None => write!(
                formatter,
                "rate limit: {} is limited; retry in {:.1}s",
                self.key,
                self.retry_after.as_secs_f64()
            ),
        }
    }
}

impl Error for CallLimitError {}

/// Errors that advertise a safe retry delay.
pub trait RetryableError: Error {
    fn retryable(&self) -> bool;
    fn retry_after_seconds(&self) -> f64;
}

impl RetryableError for CallLimitError {
    fn retryable(&self) -> bool {
        self.is_retryable()
    }

    fn retry_after_seconds(&self) -> f64 {
        self.retry_after.as_secs_f64()
    }
}

impl From<CallLimitError> for hive_types::HiveError {
    fn from(error: CallLimitError) -> Self {
        hive_types::HiveError::message(error.to_string())
    }
}

/// Whether `error` is a pacing rejection.
pub fn is_call_limit_error(error: &(dyn Error + 'static)) -> bool {
    error.downcast_ref::<CallLimitError>().is_some()
}

/// Per-bucket sliding-window pacer. Safe for concurrent callers; `None` means
/// unlimited.
pub struct CallLimiter {
    specs: BTreeMap<String, CallLimitSpec>,
    hits: Mutex<BTreeMap<String, Vec<Instant>>>,
    max_wait: Duration,
    now: NowFn,
    sleep: SleepFn,
}

impl CallLimiter {
    /// Build a pacer from explicit specs. Disabled specs are dropped; when
    /// none remain the result is `None` (unlimited), matching the shipped
    /// "unconfigured means unlimited" default.
    pub fn new(specs: Vec<CallLimitSpec>, options: CallLimiterOptions) -> Option<Self> {
        let mut by_key = BTreeMap::new();
        for mut spec in specs {
            let key = spec.key.trim().to_lowercase();
            if key.is_empty() || spec.is_disabled() {
                continue;
            }
            spec.key = key.clone();
            by_key.insert(key, spec);
        }
        if by_key.is_empty() {
            return None;
        }
        Some(Self {
            specs: by_key,
            hits: Mutex::new(BTreeMap::new()),
            max_wait: options.max_wait,
            now: options.now.unwrap_or_else(|| Arc::new(Instant::now)),
            sleep: options
                .sleep
                .unwrap_or_else(|| Arc::new(std::thread::sleep)),
        })
    }

    /// Reserve one slot for `key`.
    ///
    /// Waits when the next slot is within the wait budget and returns a
    /// retryable [`CallLimitError`] when it is farther away, so a caller can
    /// surface an honest retry hint instead of stalling a turn.
    pub fn acquire(&self, key: &str) -> Result<(), CallLimitError> {
        let Some(spec) = self.spec_for(key) else {
            return Ok(());
        };

        let delay = {
            let mut hits = lock(&self.hits);
            let now = (self.now)();
            prune(&mut hits, &spec.key, now);
            let delay = delay_for(hits.get(&spec.key), &spec, now);
            if delay > self.max_wait {
                return Err(CallLimitError {
                    key: spec.key.clone(),
                    retry_after: delay,
                    per_minute: spec.per_minute,
                    min_interval: spec.min_interval,
                });
            }
            // Reserve the slot before releasing the lock so concurrent callers
            // pace against each other instead of all waking at once.
            hits.entry(spec.key.clone()).or_default().push(now + delay);
            delay
        };

        if !delay.is_zero() {
            (self.sleep)(delay);
        }
        Ok(())
    }

    /// The most specific configured bucket: exact key, then its family
    /// (`tools.read_file` → `tools`).
    fn spec_for(&self, key: &str) -> Option<CallLimitSpec> {
        let key = key.trim().to_lowercase();
        if let Some(spec) = self.specs.get(&key) {
            return Some(spec.clone());
        }
        let family = key.split_once('.').map(|(family, _)| family)?;
        if family.is_empty() {
            return None;
        }
        self.specs.get(family).cloned()
    }

    /// Whether `key` (or its family) is configured.
    pub fn has_bucket(&self, key: &str) -> bool {
        self.spec_for(key).is_some()
    }

    /// The effective spec for `key` (exact or family).
    pub fn spec(&self, key: &str) -> Option<CallLimitSpec> {
        self.spec_for(key)
    }

    /// The configured wait budget.
    pub fn max_wait(&self) -> Duration {
        self.max_wait
    }

    /// Parse the `rate_limits` object of `configuration.json`.
    ///
    /// Returns `None` when the section names no llm/tools bucket, which is the
    /// shipped "unlimited" default. Social keys (`linkedin.invite.hourly`) are
    /// ignored.
    pub fn from_section(section: &Map<String, Value>) -> Option<Self> {
        Self::from_section_with(section, CallLimiterOptions::default())
    }

    /// [`CallLimiter::from_section`] with explicit clock/sleep (tests).
    pub fn from_section_with(
        section: &Map<String, Value>,
        options: CallLimiterOptions,
    ) -> Option<Self> {
        if section.is_empty() {
            return None;
        }
        let mut specs: BTreeMap<String, CallLimitSpec> = BTreeMap::new();
        let mut max_wait = DEFAULT_CALL_MAX_WAIT;

        for (raw_key, raw_value) in section {
            let key = raw_key.trim().to_lowercase();
            if key == "calls.max_wait_s" {
                if let Some(seconds) = coerce_float(raw_value)
                    && seconds.is_finite()
                    && seconds >= 0.0
                {
                    max_wait = Duration::from_secs_f64(seconds);
                }
            } else if let Some(bucket) = key.strip_suffix(".requests_per_minute") {
                if !call_bucket_valid(bucket) {
                    continue;
                }
                if let Some(count) = coerce_int(raw_value)
                    && count > 0
                    && let Ok(count) = u32::try_from(count)
                {
                    specs
                        .entry(bucket.to_string())
                        .or_insert_with(|| CallLimitSpec::new(bucket))
                        .per_minute = count;
                }
            } else if let Some(bucket) = key.strip_suffix(".min_interval_s") {
                if !call_bucket_valid(bucket) {
                    continue;
                }
                if let Some(seconds) = coerce_float(raw_value)
                    && seconds.is_finite()
                    && seconds > 0.0
                {
                    specs
                        .entry(bucket.to_string())
                        .or_insert_with(|| CallLimitSpec::new(bucket))
                        .min_interval = Duration::from_secs_f64(seconds);
                }
            }
        }

        Self::new(
            specs.into_values().collect(),
            CallLimiterOptions {
                max_wait,
                ..options
            },
        )
    }
}

fn delay_for(hits: Option<&Vec<Instant>>, spec: &CallLimitSpec, now: Instant) -> Duration {
    let Some(hits) = hits else {
        return Duration::ZERO;
    };
    let mut delay = Duration::ZERO;
    if !spec.min_interval.is_zero()
        && let Some(last) = hits.last()
    {
        delay = last
            .checked_add(spec.min_interval)
            .map_or(Duration::ZERO, |ready| ready.saturating_duration_since(now));
    }
    if spec.per_minute > 0 && hits.len() >= spec.per_minute as usize {
        let oldest = hits[hits.len() - spec.per_minute as usize];
        delay = delay.max(
            oldest
                .checked_add(CALL_WINDOW)
                .map_or(Duration::ZERO, |ready| ready.saturating_duration_since(now)),
        );
    }
    delay
}

fn prune(hits: &mut BTreeMap<String, Vec<Instant>>, key: &str, now: Instant) {
    let Some(entries) = hits.get_mut(key) else {
        return;
    };
    let cutoff = now.checked_sub(CALL_WINDOW);
    entries.retain(|hit| cutoff.is_none_or(|cutoff| *hit >= cutoff));
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn call_bucket_valid(bucket: &str) -> bool {
    bucket == CALL_BUCKET_LLM || bucket == CALL_BUCKET_TOOLS || bucket.starts_with("tools.")
}

fn coerce_float(value: &Value) -> Option<f64> {
    match value {
        Value::Number(number) => number.as_f64(),
        Value::String(text) => text.trim().parse::<f64>().ok(),
        _ => None,
    }
}

struct DefaultState {
    ready: bool,
    limiter: Option<Arc<CallLimiter>>,
}

fn default_state() -> &'static Mutex<DefaultState> {
    static DEFAULT: OnceLock<Mutex<DefaultState>> = OnceLock::new();
    DEFAULT.get_or_init(|| {
        Mutex::new(DefaultState {
            ready: false,
            limiter: None,
        })
    })
}

fn read_rate_limits_section() -> Map<String, Value> {
    hive_home::resolve()
        .ok()
        .and_then(|home| hive_conf::section(&home, "rate_limits"))
        .unwrap_or_default()
}

/// The process-wide limiter, read once from `configuration.json`.
///
/// Rate limits are startup configuration, not live state, so the section is
/// cached until [`reset_default_call_limiter`].
pub fn default_call_limiter() -> Option<Arc<CallLimiter>> {
    let mut state = lock(default_state());
    if !state.ready {
        state.limiter = CallLimiter::from_section(&read_rate_limits_section()).map(Arc::new);
        state.ready = true;
    }
    state.limiter.clone()
}

/// Override the process-wide limiter. `None` means unlimited.
pub fn set_default_call_limiter(limiter: Option<CallLimiter>) {
    let mut state = lock(default_state());
    state.limiter = limiter.map(Arc::new);
    state.ready = true;
}

/// Drop the cached limiter so the next call re-reads the configuration.
pub fn reset_default_call_limiter() {
    let mut state = lock(default_state());
    state.limiter = None;
    state.ready = false;
}

/// Pace one model request. Unconfigured (the default) is a no-op.
pub fn acquire_llm_request() -> Result<(), CallLimitError> {
    match default_call_limiter() {
        Some(limiter) => limiter.acquire(CALL_BUCKET_LLM),
        None => Ok(()),
    }
}

/// Pace one tool execution, preferring a `tools.<name>` bucket over the shared
/// `tools` bucket.
pub fn acquire_tool_call(tool_name: &str) -> Result<(), CallLimitError> {
    let key = match tool_name.trim().to_lowercase() {
        name if name.is_empty() => CALL_BUCKET_TOOLS.to_string(),
        name => format!("{CALL_BUCKET_TOOLS}.{name}"),
    };
    match default_call_limiter() {
        Some(limiter) => limiter.acquire(&key),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Fake monotonic clock driven by the injected sleep.
    struct FakeClock {
        now: Mutex<Instant>,
    }

    impl FakeClock {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                now: Mutex::new(Instant::now()),
            })
        }

        fn now(&self) -> Instant {
            *lock(&self.now)
        }

        fn now_fn(self: &Arc<Self>) -> NowFn {
            let clock = Arc::clone(self);
            Arc::new(move || clock.now())
        }

        fn sleep_fn(self: &Arc<Self>) -> SleepFn {
            let clock = Arc::clone(self);
            Arc::new(move |delay| {
                let mut now = lock(&clock.now);
                *now += delay;
            })
        }

        fn advance(&self, delay: Duration) {
            let mut now = lock(&self.now);
            *now += delay;
        }
    }

    fn limiter(
        clock: &Arc<FakeClock>,
        max_wait: Duration,
        specs: Vec<CallLimitSpec>,
    ) -> Arc<CallLimiter> {
        Arc::new(
            CallLimiter::new(
                specs,
                CallLimiterOptions {
                    max_wait,
                    now: Some(clock.now_fn()),
                    sleep: Some(clock.sleep_fn()),
                },
            )
            .expect("configured specs must build a limiter"),
        )
    }

    fn spec(key: &str, per_minute: u32, min_interval: Duration) -> CallLimitSpec {
        CallLimitSpec {
            key: key.to_string(),
            per_minute,
            min_interval,
        }
    }

    // Parity-exempt: the shipped default is unlimited; upstream's
    // RateLimitStage is always configured with a max_requests_per_minute.
    #[test]
    fn unconfigured_means_unlimited() {
        let section = json!({"linkedin.invite.hourly": 5});
        assert!(CallLimiter::from_section(section.as_object().unwrap()).is_none());
        assert!(CallLimiter::from_section(&Map::new()).is_none());
        assert!(CallLimiter::new(Vec::new(), CallLimiterOptions::default()).is_none());
        assert!(
            CallLimiter::new(
                vec![spec("llm", 0, Duration::ZERO)],
                CallLimiterOptions::default()
            )
            .is_none()
        );
    }

    // Parity: core/framework/pipeline/stages/rate_limit.py::RateLimitStage
    #[test]
    fn per_minute_returns_retryable_error() {
        let clock = FakeClock::new();
        let limiter = limiter(
            &clock,
            Duration::ZERO,
            vec![spec(CALL_BUCKET_LLM, 2, Duration::ZERO)],
        );

        for index in 0..2 {
            limiter
                .acquire(CALL_BUCKET_LLM)
                .unwrap_or_else(|error| panic!("call {index} inside the limit failed: {error}"));
        }
        let error = limiter.acquire(CALL_BUCKET_LLM).unwrap_err();
        assert!(error.is_retryable());
        assert_eq!(error.retry_after, CALL_WINDOW);
        assert_eq!(error.per_minute, 2);
        assert_eq!(error.retry_after_seconds(), 60.0);
        assert!(is_call_limit_error(&error));
    }

    // Parity-exempt: bounded waiting is a Go extension; upstream rejects
    // outright.
    #[test]
    fn waits_within_budget() {
        let clock = FakeClock::new();
        let limiter = limiter(
            &clock,
            Duration::from_secs(5),
            vec![spec(CALL_BUCKET_TOOLS, 0, Duration::from_secs(2))],
        );

        let start = clock.now();
        limiter.acquire("tools.read_file").unwrap();
        limiter.acquire("tools.read_file").unwrap();
        assert_eq!(clock.now().duration_since(start), Duration::from_secs(2));
    }

    // Parity-exempt: bounded waiting is a Go extension; this locks the refusal
    // once the wait would exceed the configured budget.
    #[test]
    fn refuses_beyond_wait_budget() {
        let clock = FakeClock::new();
        let limiter = limiter(
            &clock,
            Duration::from_secs(1),
            vec![spec(CALL_BUCKET_TOOLS, 0, Duration::from_secs(30))],
        );

        limiter.acquire(CALL_BUCKET_TOOLS).unwrap();
        let error = limiter.acquire(CALL_BUCKET_TOOLS).unwrap_err();
        assert_eq!(error.retry_after, Duration::from_secs(30));
        assert_eq!(error.key, CALL_BUCKET_TOOLS);
    }

    // Parity: the one-minute window slides with the clock.
    #[test]
    fn window_slides() {
        let clock = FakeClock::new();
        let limiter = limiter(
            &clock,
            Duration::ZERO,
            vec![spec(CALL_BUCKET_LLM, 2, Duration::ZERO)],
        );

        limiter.acquire(CALL_BUCKET_LLM).unwrap();
        limiter.acquire(CALL_BUCKET_LLM).unwrap();
        clock.advance(Duration::from_secs(61));
        limiter.acquire(CALL_BUCKET_LLM).unwrap();
    }

    // Parity: the boundary is exact: at now + 60s the oldest slot expires.
    #[test]
    fn window_boundary_is_inclusive() {
        let clock = FakeClock::new();
        let limiter = limiter(
            &clock,
            Duration::ZERO,
            vec![spec(CALL_BUCKET_LLM, 1, Duration::ZERO)],
        );
        limiter.acquire(CALL_BUCKET_LLM).unwrap();
        clock.advance(Duration::from_secs(59));
        assert!(limiter.acquire(CALL_BUCKET_LLM).is_err());
        clock.advance(Duration::from_secs(1));
        assert!(limiter.acquire(CALL_BUCKET_LLM).is_ok());
    }

    // Parity-exempt: per-tool buckets are Go-only; the upstream stage keys on
    // entry point + session, not tool name.
    #[test]
    fn specific_bucket_beats_shared() {
        let clock = FakeClock::new();
        let limiter = limiter(
            &clock,
            Duration::ZERO,
            vec![
                spec(CALL_BUCKET_TOOLS, 1, Duration::ZERO),
                spec("tools.read_file", 5, Duration::ZERO),
            ],
        );

        for index in 0..5 {
            limiter
                .acquire("tools.read_file")
                .unwrap_or_else(|error| panic!("read_file call {index}: {error}"));
        }
        assert!(is_call_limit_error(
            &limiter.acquire("tools.read_file").unwrap_err()
        ));
        limiter.acquire("tools.write_file").unwrap();
        assert!(is_call_limit_error(
            &limiter.acquire("tools.write_file").unwrap_err()
        ));
    }

    // Parity-exempt: hive.config.json plumbing is Go-only.
    #[test]
    fn section_parses_buckets() {
        let section = json!({
            "llm.requests_per_minute": 30,
            "llm.min_interval_s": 0.25,
            "tools.requests_per_minute": "60",
            "tools.run_worker.requests_per_minute": 2,
            "calls.max_wait_s": 1.5,
            "linkedin.invite.hourly": 5,
        });
        let section = section.as_object().unwrap().clone();
        let limiter = CallLimiter::from_section(&section).unwrap();

        assert!(limiter.has_bucket(CALL_BUCKET_LLM));
        assert!(limiter.has_bucket(CALL_BUCKET_TOOLS));
        assert!(limiter.has_bucket("tools.run_worker"));
        // Family lookup: unconfigured tools resolve to the shared bucket.
        assert!(limiter.has_bucket("tools.write_file"));
        assert!(!limiter.has_bucket("linkedin.invite"));
        assert_eq!(limiter.max_wait(), Duration::from_millis(1_500));

        let llm = limiter.spec(CALL_BUCKET_LLM).unwrap();
        assert_eq!(llm.per_minute, 30);
        assert_eq!(llm.min_interval, Duration::from_millis(250));
        assert_eq!(limiter.spec(CALL_BUCKET_TOOLS).unwrap().per_minute, 60);
        assert_eq!(limiter.spec("tools.run_worker").unwrap().per_minute, 2);
    }

    // Parity-exempt: invalid pacing values are ignored, not fatal.
    #[test]
    fn section_ignores_invalid_values() {
        let section = json!({
            "llm.requests_per_minute": -5,
            "llm.min_interval_s": "fast",
            "tools.requests_per_minute": 0,
            "calls.max_wait_s": -1,
            "other.bucket.requests_per_minute": 10,
        });
        let section = section.as_object().unwrap().clone();
        assert!(CallLimiter::from_section(&section).is_none());
    }

    // Parity-exempt: error wording is Go-only.
    #[test]
    fn error_message_is_actionable() {
        let clock = FakeClock::new();
        let limiter = limiter(
            &clock,
            Duration::ZERO,
            vec![spec(CALL_BUCKET_LLM, 1, Duration::ZERO)],
        );
        limiter.acquire(CALL_BUCKET_LLM).unwrap();
        let message = limiter.acquire(CALL_BUCKET_LLM).unwrap_err().to_string();
        assert!(message.contains("rate limit"), "{message}");
        assert!(message.contains("1 requests/minute"), "{message}");
        assert!(message.contains("retry in"), "{message}");
    }

    // Parity-exempt: both limits named together.
    #[test]
    fn error_message_names_both_limits() {
        let error = CallLimitError {
            key: "llm".to_string(),
            retry_after: Duration::from_millis(2_500),
            per_minute: 3,
            min_interval: Duration::from_millis(500),
        };
        assert_eq!(
            error.to_string(),
            "rate limit: llm allows 3 requests/minute and one every 0.50s; retry in 2.5s"
        );
    }

    // Parity-exempt: Go-only concurrency guarantee for the reservation window.
    #[test]
    fn reserves_slots_for_concurrent_callers() {
        let clock = FakeClock::new();
        let limiter = limiter(
            &clock,
            Duration::ZERO,
            vec![spec(CALL_BUCKET_LLM, 0, Duration::from_secs(1))],
        );

        let mut handles = Vec::new();
        for _ in 0..2 {
            let limiter = Arc::clone(&limiter);
            handles.push(std::thread::spawn(move || limiter.acquire(CALL_BUCKET_LLM)));
        }
        let results: Vec<Result<(), CallLimitError>> = handles
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .collect();

        let allowed = results.iter().filter(|result| result.is_ok()).count();
        let limited = results
            .iter()
            .filter(|result| result.as_ref().is_err_and(|error| error.is_retryable()))
            .count();
        assert_eq!((allowed, limited), (1, 1));
    }

    // Parity-exempt: Go-only default wiring; global tests serialize on a lock.
    static GLOBAL_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn acquire_llm_request_noop_when_unset() {
        let _guard = lock(&GLOBAL_LOCK);
        set_default_call_limiter(None);
        for _ in 0..10 {
            acquire_llm_request().unwrap();
        }
        reset_default_call_limiter();
    }

    #[test]
    fn acquire_tool_call_uses_shared_bucket() {
        let _guard = lock(&GLOBAL_LOCK);
        let clock = FakeClock::new();
        set_default_call_limiter(Some(
            CallLimiter::new(
                vec![spec(CALL_BUCKET_TOOLS, 1, Duration::ZERO)],
                CallLimiterOptions {
                    max_wait: Duration::ZERO,
                    now: Some(clock.now_fn()),
                    sleep: Some(clock.sleep_fn()),
                },
            )
            .unwrap(),
        ));

        acquire_tool_call("read_file").unwrap();
        let error = acquire_tool_call("write_file").unwrap_err();
        assert_eq!(error.key, CALL_BUCKET_TOOLS);
        reset_default_call_limiter();
    }

    #[test]
    fn default_limiter_is_cached_until_reset() {
        let _guard = lock(&GLOBAL_LOCK);
        reset_default_call_limiter();
        let first = default_call_limiter();
        let second = default_call_limiter();
        assert_eq!(first.is_some(), second.is_some());
        reset_default_call_limiter();
    }
}
