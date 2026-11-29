//! Social-platform and call rate limiting.
//!
//! Trace: DATA-14. Upstream: `framework/rate_limiter.py` (social limiter) and
//! `framework/pipeline/stages/rate_limit.py` (`RateLimitStage`). Reference:
//! `go_hive/go-hive/internal/ratelimit`. Contract: `CheckResult` JSON keys,
//! the `actions` SQLite table/index, `HIVE_RATE_*` environment variables and
//! the `rate_limits` section of `configuration.json`.
//!
//! Parity notes (ADR-003):
//! - JSON key order follows the upstream dicts, including the narrower key set
//!   of rejected results (only the window that tripped is reported).
//! - Numbers keep Python's int/float split: counts are integers, retry delays
//!   are one-decimal floats, `all_limits` reports integer `min_delay_s`.
//! - `round(x, 1)` mirrors Python's correctly-rounded, half-to-even decimal
//!   rounding rather than Rust's half-away-from-zero `f64::round`.

#![forbid(unsafe_code)]

pub mod call;
pub mod limits;
pub mod social;
pub mod stage;

pub use call::{
    CALL_BUCKET_LLM, CALL_BUCKET_TOOLS, CALL_WINDOW, CallLimitError, CallLimitSpec, CallLimiter,
    CallLimiterOptions, DEFAULT_CALL_MAX_WAIT, RetryableError, acquire_llm_request,
    acquire_tool_call, default_call_limiter, is_call_limit_error, reset_default_call_limiter,
    set_default_call_limiter,
};
pub use limits::{
    Env, LIMITS, LimitEntry, LimitPolicy, LimitRow, MapEnv, Overrides, ProcessEnv, Window,
    all_limits, clamp, coerce_int, lookup, min_delay, py_int, py_round1, resolve_limit,
};
pub use social::{
    CheckResult, DEFAULT_DB_FILE, NowFn, SocialRateLimiter, default_db_path, default_db_path_in,
    system_now,
};
pub use stage::{DEFAULT_MAX_REQUESTS_PER_MINUTE, PipelineDecision, RateLimitStage, STAGE_ORDER};

use thiserror::Error;

/// Errors from the limiter crate.
///
/// Upstream raises `sqlite3.Error`/`OSError`; the text is preserved through
/// `Display` and callers map it onto their own error envelope (R-011).
#[derive(Debug, Error)]
pub enum RateLimitError {
    #[error(transparent)]
    Home(#[from] hive_home::HomeError),
    #[error(transparent)]
    Sqlite(#[from] rusqlite::Error),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

impl From<RateLimitError> for hive_types::HiveError {
    fn from(error: RateLimitError) -> Self {
        hive_types::HiveError::message(error.to_string())
    }
}
