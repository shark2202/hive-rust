//! Injectable clocks and Python-compatible timestamps.
//!
//! Parity: `framework/sentinel/escalation_source.py` uses `time.monotonic`
//! for the evaluation window; `store.py` stamps records with
//! `datetime.now(UTC).isoformat()`. Tests drive [`ManualClock`] so thresholds,
//! cooldowns and recent-chat expiry are deterministic.

use std::sync::Mutex;

use chrono::{DateTime, Duration, Utc};

/// The clock every Sentinel component reads time from.
pub trait Clock: Send + Sync {
    /// Current wall-clock instant.
    fn now(&self) -> DateTime<Utc>;
}

/// The production clock.
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> DateTime<Utc> {
        Utc::now()
    }
}

/// A manually advanced clock for tests.
#[derive(Debug)]
pub struct ManualClock {
    current: Mutex<DateTime<Utc>>,
}

impl ManualClock {
    /// A clock pinned at `at`.
    pub fn new(at: DateTime<Utc>) -> Self {
        Self {
            current: Mutex::new(at),
        }
    }

    /// Advance by `seconds` (fractional seconds are rounded to milliseconds).
    pub fn advance(&self, seconds: f64) {
        let millis = (seconds * 1000.0).round() as i64;
        let mut current = self
            .current
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *current += Duration::milliseconds(millis);
    }
}

impl Clock for ManualClock {
    fn now(&self) -> DateTime<Utc> {
        *self
            .current
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// Python `datetime.now(UTC).isoformat()`: `2026-01-02T03:04:05+00:00` when the
/// microsecond field is zero, `...05.123456+00:00` otherwise.
pub fn python_isoformat(timestamp: DateTime<Utc>) -> String {
    let timestamp = timestamp.with_timezone(&Utc);
    if timestamp.timestamp_subsec_micros() == 0 {
        timestamp.format("%Y-%m-%dT%H:%M:%S+00:00").to_string()
    } else {
        timestamp.format("%Y-%m-%dT%H:%M:%S%.6f+00:00").to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn at() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 1, 2, 3, 4, 5)
            .single()
            .expect("valid")
    }

    // Parity: store.py::EscalationRecord.created_at (datetime.now(UTC).isoformat)
    #[test]
    fn isoformat_matches_python_shape() {
        assert_eq!(python_isoformat(at()), "2026-01-02T03:04:05+00:00");
        let micros = at() + Duration::microseconds(123_456);
        assert_eq!(python_isoformat(micros), "2026-01-02T03:04:05.123456+00:00");
    }

    #[test]
    fn manual_clock_advances() {
        let clock = ManualClock::new(at());
        clock.advance(90.5);
        assert_eq!(
            python_isoformat(clock.now()),
            "2026-01-02T03:05:35.500000+00:00"
        );
    }
}
