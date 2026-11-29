//! Python-compatible ISO-8601 timestamps.
//!
//! Trace: DATA-03. Upstream schemas type these as `str` and write
//! `datetime.now().isoformat()` (naive local time, microsecond precision, no
//! offset). The newtype keeps the original string for lossless round-trips and
//! parses on demand for duration/pruning comparisons.

use std::fmt;

use chrono::{DateTime, NaiveDateTime, TimeZone};
use serde::de::{self, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// An ISO-8601 timestamp string, as stored by the upstream schemas.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct Timestamp(String);

impl Timestamp {
    /// Wrap an existing timestamp string (no validation, like Pydantic's `str`).
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// Current local time rendered like Python's `datetime.now().isoformat()`.
    pub fn now() -> Self {
        Self::from_naive_local(chrono::Local::now().naive_local())
    }

    /// Render a naive datetime like Python's `datetime.isoformat()`.
    pub fn from_naive_local(value: NaiveDateTime) -> Self {
        let base = value.format("%Y-%m-%dT%H:%M:%S").to_string();
        // NaiveDateTime has no `microsecond()` helper; go through the format.
        let micros = value.and_utc().timestamp_subsec_micros();
        if micros == 0 {
            Self(base)
        } else {
            Self(format!("{base}.{micros:06}"))
        }
    }

    /// The raw string.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Parse to a naive local datetime (accepting an explicit offset).
    pub fn to_naive_local(&self) -> Option<NaiveDateTime> {
        parse_python_datetime(&self.0)
    }
}

impl fmt::Display for Timestamp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<String> for Timestamp {
    fn from(value: String) -> Self {
        Self(value)
    }
}

impl From<&str> for Timestamp {
    fn from(value: &str) -> Self {
        Self(value.to_string())
    }
}

impl Serialize for Timestamp {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

struct TimestampVisitor;

impl Visitor<'_> for TimestampVisitor {
    type Value = Timestamp;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("an ISO-8601 timestamp string")
    }

    fn visit_str<E: de::Error>(self, value: &str) -> Result<Self::Value, E> {
        Ok(Timestamp(value.to_string()))
    }

    fn visit_string<E: de::Error>(self, value: String) -> Result<Self::Value, E> {
        Ok(Timestamp(value))
    }
}

impl<'de> Deserialize<'de> for Timestamp {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_str(TimestampVisitor)
    }
}

/// Parse the ISO-8601 shapes Python's `datetime.fromisoformat` accepts.
pub fn parse_python_datetime(text: &str) -> Option<NaiveDateTime> {
    if text.is_empty() {
        return None;
    }
    if let Ok(parsed) = DateTime::parse_from_rfc3339(text) {
        return Some(parsed.naive_local());
    }
    for layout in [
        "%Y-%m-%dT%H:%M:%S%.f%:z",
        "%Y-%m-%dT%H:%M:%S%.f%z",
        "%Y-%m-%d %H:%M:%S%.f%:z",
        "%Y-%m-%d %H:%M:%S%.f%z",
    ] {
        if let Ok(parsed) = DateTime::parse_from_str(text, layout) {
            return Some(parsed.naive_local());
        }
    }
    for layout in [
        "%Y-%m-%dT%H:%M:%S%.f",
        "%Y-%m-%dT%H:%M:%S",
        "%Y-%m-%dT%H:%M",
        "%Y-%m-%d %H:%M:%S%.f",
        "%Y-%m-%d %H:%M:%S",
        "%Y-%m-%d",
    ] {
        if let Ok(parsed) = NaiveDateTime::parse_from_str(text, layout) {
            return Some(parsed);
        }
        if let Ok(parsed) = chrono::NaiveDate::parse_from_str(text, layout)
            && layout == "%Y-%m-%d"
        {
            return parsed.and_hms_opt(0, 0, 0);
        }
    }
    None
}

/// Convert a UNIX timestamp (seconds, fractional allowed) into a local naive
/// datetime, as used for filesystem mtimes.
pub fn naive_from_unix_seconds(seconds: f64) -> Option<NaiveDateTime> {
    if !seconds.is_finite() {
        return None;
    }
    let secs = seconds.trunc() as i64;
    let nanos = ((seconds.fract()) * 1e9).round() as u32;
    let nanos = nanos.min(999_999_999);
    chrono::Local
        .timestamp_opt(secs, nanos)
        .single()
        .map(|value| value.naive_local())
}

#[cfg(test)]
mod tests {
    // Parity: framework/schemas/types (datetime.isoformat) and go_hive internal/schemas/types.go
    use super::*;

    #[test]
    fn now_has_python_shape() {
        let now = Timestamp::now();
        let text = now.as_str();
        assert!(text.len() >= 19);
        assert!(text.contains('T'));
        assert!(now.to_naive_local().is_some());
    }

    #[test]
    fn from_naive_keeps_six_microsecond_digits() {
        let naive = chrono::NaiveDate::from_ymd_opt(2026, 1, 2)
            .unwrap()
            .and_hms_micro_opt(3, 4, 5, 120_000)
            .unwrap();
        assert_eq!(
            Timestamp::from_naive_local(naive).as_str(),
            "2026-01-02T03:04:05.120000"
        );
        let whole = chrono::NaiveDate::from_ymd_opt(2026, 1, 2)
            .unwrap()
            .and_hms_opt(3, 4, 5)
            .unwrap();
        assert_eq!(
            Timestamp::from_naive_local(whole).as_str(),
            "2026-01-02T03:04:05"
        );
    }

    #[test]
    fn parses_offsets_and_naive_values() {
        assert!(parse_python_datetime("2026-01-02T03:04:05+00:00").is_some());
        assert!(parse_python_datetime("2026-01-02T03:04:05.123456").is_some());
        assert!(parse_python_datetime("2026-01-02 03:04:05").is_some());
        assert!(parse_python_datetime("2026-01-02").is_some());
        assert!(parse_python_datetime("not-a-time").is_none());
    }

    #[test]
    fn serde_roundtrip_preserves_text() {
        let text = serde_json::to_string(&Timestamp::new("2026-01-02T03:04:05.123456")).unwrap();
        assert_eq!(text, "\"2026-01-02T03:04:05.123456\"");
        let back: Timestamp = serde_json::from_str(&text).unwrap();
        assert_eq!(back.as_str(), "2026-01-02T03:04:05.123456");
    }
}
