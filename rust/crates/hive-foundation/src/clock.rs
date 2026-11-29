//! Clock seam used by user-facing surfaces.
//!
//! Trace: FND-08. Reference: `go_hive/go-hive/internal/hiveclock`; upstream
//! monkeypatches `datetime.now` in LongMemEval. `HIVE_FAKE_NOW` (RFC 3339)
//! freezes the clock; a malformed value is ignored (R-021: never wedge).

use chrono::{DateTime, Utc};

/// Environment variable holding a frozen RFC 3339 instant.
pub const FROZEN_ENV: &str = "HIVE_FAKE_NOW";

/// Parse a frozen timestamp, if the environment supplies a valid one.
pub fn frozen_now(raw: &str) -> Option<DateTime<Utc>> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    DateTime::parse_from_rfc3339(trimmed)
        .ok()
        .map(|dt| dt.with_timezone(&Utc))
}

/// The current instant, or the frozen one when `HIVE_FAKE_NOW` parses.
pub fn now() -> DateTime<Utc> {
    std::env::var(FROZEN_ENV)
        .ok()
        .and_then(|raw| frozen_now(&raw))
        .unwrap_or_else(Utc::now)
}

/// Current epoch seconds as `f64` (upstream `time.time()` shape).
pub fn epoch_seconds() -> f64 {
    let now = now();
    now.timestamp_nanos_opt().unwrap_or_default() as f64 / 1e9
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_rfc3339_with_offset() {
        let parsed = frozen_now("2024-03-01T12:00:00+02:00").unwrap();
        assert_eq!(parsed.to_rfc3339(), "2024-03-01T10:00:00+00:00");
    }

    #[test]
    fn blank_and_invalid_are_ignored() {
        assert!(frozen_now("").is_none());
        assert!(frozen_now("   ").is_none());
        assert!(frozen_now("not-a-date").is_none());
    }

    #[test]
    fn epoch_seconds_is_plausible() {
        assert!(epoch_seconds() > 1_700_000_000.0);
    }
}
