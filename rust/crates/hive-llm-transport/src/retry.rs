//! Retry/backoff policy, `Retry-After` parsing and failure classification.
//!
//! Trace: RT-04. Parity: `framework/llm/litellm.py`
//! (`_parse_retry_after`, `_compute_retry_delay`, `_is_stream_transient_error`,
//! `_classify_llm_error`, the `RATE_LIMIT_*`/`STREAM_TRANSIENT_*` constants)
//! and Go `internal/llm/{provider,stream_retry,stream_errors}.go`.

use std::collections::BTreeMap;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use chrono::{DateTime, Utc};

use crate::error::TransportError;
use crate::types::ErrorType;

/// Maximum rate-limit retries (`RATE_LIMIT_MAX_RETRIES`).
pub const RATE_LIMIT_MAX_RETRIES: u32 = 10;
/// Exponential backoff base in seconds (`RATE_LIMIT_BACKOFF_BASE`).
pub const RATE_LIMIT_BACKOFF_BASE_SECS: f64 = 2.0;
/// Backoff/delay cap in seconds (`RATE_LIMIT_MAX_DELAY`).
pub const RATE_LIMIT_MAX_DELAY_SECS: f64 = 120.0;
/// Cap for empty-response retries (`EMPTY_RESPONSE_MAX_RETRIES`).
pub const EMPTY_RESPONSE_MAX_RETRIES: u32 = 3;
/// Cap for transient stream failures (`STREAM_TRANSIENT_MAX_RETRIES`).
pub const STREAM_TRANSIENT_MAX_RETRIES: u32 = 3;
/// Fixed delay between empty-stream attempts.
pub const EMPTY_STREAM_RETRY_DELAY_SECS: f64 = 1.0;
/// Delay floor for a proxy `backpressure` failure.
const BACKPRESSURE_RETRY_FLOOR_SECS: f64 = 1.0;
/// `Retry-After` values below this get positive jitter.
const SHORT_RETRY_AFTER_THRESHOLD_SECS: f64 = 5.0;

/// Retry delay policy.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RetryPolicy {
    /// Exponential backoff base in seconds.
    pub backoff_base: f64,
    /// Delay cap in seconds.
    pub max_delay: f64,
    /// Whether to desynchronize concurrent retriers.
    pub jitter: bool,
}

impl RetryPolicy {
    /// Upstream defaults (`backoff_base=2`, `max_delay=120`, no jitter).
    pub fn default_policy() -> Self {
        Self {
            backoff_base: RATE_LIMIT_BACKOFF_BASE_SECS,
            max_delay: RATE_LIMIT_MAX_DELAY_SECS,
            jitter: false,
        }
    }

    /// Upstream defaults with jitter enabled (the retry loops use this).
    pub fn jittered() -> Self {
        Self {
            jitter: true,
            ..Self::default_policy()
        }
    }

    fn normalized(self) -> Self {
        Self {
            backoff_base: if self.backoff_base > 0.0 {
                self.backoff_base
            } else {
                RATE_LIMIT_BACKOFF_BASE_SECS
            },
            max_delay: if self.max_delay > 0.0 {
                self.max_delay
            } else {
                RATE_LIMIT_MAX_DELAY_SECS
            },
            jitter: self.jitter,
        }
    }
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self::default_policy()
    }
}

/// Sleep seam so tests exercise retry counts without real backoff waits.
#[async_trait]
pub trait Sleeper: Send + Sync {
    /// Wait for `duration`.
    async fn sleep(&self, duration: Duration);
}

/// Production sleeper backed by the Tokio timer.
#[derive(Clone, Copy, Debug, Default)]
pub struct TokioSleeper;

#[async_trait]
impl Sleeper for TokioSleeper {
    async fn sleep(&self, duration: Duration) {
        tokio::time::sleep(duration).await;
    }
}

fn clamp(value: f64, low: f64, high: f64) -> f64 {
    value.clamp(low, high)
}

fn header_lookup<'a>(headers: &'a BTreeMap<String, String>, name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
}

/// Parse `retry-after-ms` / `retry-after` (seconds or HTTP-date), clamped to
/// `[0, max_delay]`.
///
/// Parity: `litellm.py::_parse_retry_after`.
pub fn parse_retry_after(headers: &BTreeMap<String, String>, max_delay: f64) -> Option<f64> {
    if let Some(raw) = header_lookup(headers, "retry-after-ms")
        && let Ok(value) = raw.trim().parse::<f64>()
    {
        return Some(clamp(value / 1000.0, 0.0, max_delay));
    }
    let raw = header_lookup(headers, "retry-after")?;
    let raw = raw.trim();
    if let Ok(value) = raw.parse::<f64>() {
        return Some(clamp(value, 0.0, max_delay));
    }
    if let Ok(when) = DateTime::parse_from_rfc2822(raw) {
        let seconds = when.with_timezone(&Utc) - Utc::now();
        return Some(clamp(
            seconds.num_milliseconds() as f64 / 1000.0,
            0.0,
            max_delay,
        ));
    }
    None
}

/// Compute the delay before attempt `attempt + 1`.
///
/// Priority: `Retry-After` header, proxy `backpressure` floor, then
/// exponential backoff (`base * 2^attempt`), all capped at `max_delay`.
///
/// Parity: `litellm.py::_compute_retry_delay`.
pub fn compute_retry_delay(
    attempt: u32,
    error: Option<&TransportError>,
    policy: RetryPolicy,
) -> f64 {
    let policy = policy.normalized();

    if let Some(error) = error {
        if let Some(headers) = error.headers()
            && let Some(delay) = parse_retry_after(headers, policy.max_delay)
        {
            if policy.jitter && delay < SHORT_RETRY_AFTER_THRESHOLD_SECS {
                let jittered = delay * (1.0 + random_unit(attempt) * 0.5)
                    + random_unit(attempt.wrapping_add(1)) * 0.5;
                return jittered.min(policy.max_delay);
            }
            return delay;
        }
        if error
            .to_string()
            .to_ascii_lowercase()
            .contains("backpressure")
        {
            let mut delay = BACKPRESSURE_RETRY_FLOOR_SECS;
            if policy.jitter {
                delay = delay * (1.0 + random_unit(attempt) * 0.5)
                    + random_unit(attempt.wrapping_add(1)) * 0.5;
            }
            return delay.min(policy.max_delay);
        }
    }

    let mut delay = policy.backoff_base * 2f64.powi(attempt as i32);
    delay = delay.min(policy.max_delay);
    if policy.jitter {
        delay *= 0.75 + random_unit(attempt) * 0.5;
    }
    delay
}

/// Deterministic-enough positive jitter in `[0, 1)` without a RNG dependency.
fn random_unit(salt: u32) -> f64 {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos() as u64)
        .unwrap_or(0);
    let mut state = nanos ^ (u64::from(salt).wrapping_mul(0x9E37_79B9_7F4A_7C15));
    state ^= state << 13;
    state ^= state >> 7;
    state ^= state << 17;
    (state >> 11) as f64 / (1u64 << 53) as f64
}

/// HTTP statuses upstream treats as transient stream failures.
///
/// Parity: Go `isStreamTransientStatus`.
pub fn is_stream_transient_status(status: u16) -> bool {
    matches!(status, 408 | 500 | 502 | 503 | 504)
}

/// Classify a failure into the client-facing category plus upstream status.
///
/// Parity: `litellm.py::_classify_llm_error`.
pub fn classify_llm_error(error: &TransportError) -> (Option<ErrorType>, Option<u16>) {
    if let Some(status) = error.status() {
        return match status {
            402 => (Some(ErrorType::PaymentRequired), Some(status)),
            429 => (Some(ErrorType::RateLimit), Some(status)),
            _ => (None, Some(status)),
        };
    }
    (None, None)
}

/// True for HTTP 429.
pub fn is_rate_limit_error(error: &TransportError) -> bool {
    error.status() == Some(429)
}

/// Classify whether a streaming failure is transient (recoverable).
///
/// Billing (402) and auth/request failures are permanent; timeouts, connect
/// failures and gateway/server statuses are retryable. A caller cancellation
/// is permanent.
///
/// Parity: `litellm.py::_is_stream_transient_error`.
pub fn is_stream_transient_error(error: &TransportError) -> bool {
    match error {
        TransportError::Http(http) => {
            if http.status == 402 {
                return false;
            }
            is_stream_transient_status(http.status)
        }
        TransportError::Request { source, .. } => {
            source.is_timeout() || source.is_connect() || source.is_body()
        }
        TransportError::Provider { detail, .. } => {
            !detail.to_ascii_lowercase().contains("insufficient_credits")
        }
        TransportError::Decode { .. } | TransportError::InvalidRequest(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::ProviderHttpError;

    fn headers(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(key, value)| ((*key).to_string(), (*value).to_string()))
            .collect()
    }

    fn http_error(status: u16, headers: BTreeMap<String, String>) -> TransportError {
        TransportError::Http(ProviderHttpError {
            label: "test".into(),
            status,
            headers,
            detail: String::new(),
        })
    }

    #[test]
    fn retry_after_milliseconds_wins_and_clamps() {
        let parsed = parse_retry_after(&headers(&[("retry-after-ms", "1500")]), 120.0);
        assert_eq!(parsed, Some(1.5));
        let clamped = parse_retry_after(
            &headers(&[("retry-after-ms", "999999"), ("retry-after", "2")]),
            120.0,
        );
        assert_eq!(clamped, Some(120.0));
    }

    #[test]
    fn retry_after_seconds_and_dates() {
        assert_eq!(
            parse_retry_after(&headers(&[("Retry-After", "3")]), 120.0),
            Some(3.0)
        );
        let date = parse_retry_after(
            &headers(&[("retry-after", "Wed, 21 Oct 2015 07:28:00 GMT")]),
            120.0,
        );
        assert_eq!(date, Some(0.0));
        assert_eq!(parse_retry_after(&headers(&[]), 120.0), None);
    }

    #[test]
    fn exponential_backoff_matches_upstream() {
        assert_eq!(
            compute_retry_delay(0, None, RetryPolicy::default_policy()),
            2.0
        );
        assert_eq!(
            compute_retry_delay(1, None, RetryPolicy::default_policy()),
            4.0
        );
        assert_eq!(
            compute_retry_delay(10, None, RetryPolicy::default_policy()),
            120.0
        );
    }

    #[test]
    fn retry_after_beats_backoff() {
        let error = http_error(429, headers(&[("retry-after", "7")]));
        assert_eq!(
            compute_retry_delay(3, Some(&error), RetryPolicy::default_policy()),
            7.0
        );
    }

    #[test]
    fn backpressure_floor_matches_upstream() {
        let error = TransportError::Http(ProviderHttpError {
            label: "hive".into(),
            status: 503,
            headers: BTreeMap::new(),
            detail: "backpressure".into(),
        });
        assert_eq!(
            compute_retry_delay(4, Some(&error), RetryPolicy::default_policy()),
            1.0
        );
    }

    #[test]
    fn classification_matches_upstream() {
        assert_eq!(
            classify_llm_error(&http_error(402, BTreeMap::new())),
            (Some(ErrorType::PaymentRequired), Some(402))
        );
        assert_eq!(
            classify_llm_error(&http_error(429, BTreeMap::new())),
            (Some(ErrorType::RateLimit), Some(429))
        );
        assert_eq!(
            classify_llm_error(&http_error(401, BTreeMap::new())),
            (None, Some(401))
        );
        assert!(is_rate_limit_error(&http_error(429, BTreeMap::new())));
    }

    #[test]
    fn transient_status_and_payment_classification() {
        assert!(is_stream_transient_status(500));
        assert!(is_stream_transient_status(503));
        assert!(!is_stream_transient_status(400));
        assert!(!is_stream_transient_error(&http_error(
            402,
            BTreeMap::new()
        )));
        assert!(is_stream_transient_error(&http_error(502, BTreeMap::new())));
        assert!(!is_stream_transient_error(&http_error(
            401,
            BTreeMap::new()
        )));
    }
}
