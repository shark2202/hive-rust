//! Timestamp and random-id helpers matching the upstream string shapes.
//!
//! Trace: DATA-05. `tracker_db._now_iso` is
//! `datetime.now(UTC).isoformat(timespec="seconds")` (`+00:00`, no `Z`);
//! decision/run timestamps are naive local `datetime.now().isoformat()`;
//! runtime-log run ids use UTC `%Y%m%dT%H%M%S`.

use std::fmt;

use chrono::{DateTime, Local, NaiveDateTime, TimeZone, Utc};
use serde::de::{self, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// `tracker_db._now_iso()`: second-precision UTC with an explicit offset.
pub fn now_iso() -> String {
    hive_foundation::clock::now()
        .format("%Y-%m-%dT%H:%M:%S+00:00")
        .to_string()
}

/// `datetime.now(UTC).isoformat()`: microsecond precision with `+00:00`.
pub fn now_utc_iso() -> String {
    format_iso(Utc::now().naive_utc(), true)
}

/// Naive local `datetime.now().isoformat()` (no offset, microseconds omitted
/// when zero) — the run/decision ledger shape.
pub fn now_local_iso() -> String {
    format_iso(Local::now().naive_local(), false)
}

/// `datetime.now().strftime("%Y%m%d_%H%M%S")` (local time).
pub fn run_timestamp() -> String {
    Local::now().format("%Y%m%d_%H%M%S").to_string()
}

/// `datetime.now(UTC).strftime("%Y%m%dT%H%M%S")`.
pub fn utc_run_timestamp() -> String {
    Utc::now().format("%Y%m%dT%H%M%S").to_string()
}

fn format_iso(value: NaiveDateTime, utc_offset: bool) -> String {
    let base = value.format("%Y-%m-%dT%H:%M:%S").to_string();
    let micros = value.and_utc().timestamp_subsec_micros();
    let with_micros = if micros == 0 {
        base
    } else {
        format!("{base}.{micros:06}")
    };
    if utc_offset {
        format!("{with_micros}+00:00")
    } else {
        with_micros
    }
}

/// Random `uuid4().hex[:8]`.
pub fn random_hex8() -> String {
    uuid::Uuid::new_v4().simple().to_string()[..8].to_string()
}

/// Random `uuid4().hex[:16]` (OTel span id shape).
pub fn random_hex16() -> String {
    uuid::Uuid::new_v4().simple().to_string()[..16].to_string()
}

/// Random `uuid4().hex` (32 lowercase hex characters).
pub fn random_hex32() -> String {
    uuid::Uuid::new_v4().simple().to_string()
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
        "%Y-%m-%d %H:%M:%S%.f",
        "%Y-%m-%d %H:%M:%S",
    ] {
        if let Ok(parsed) = NaiveDateTime::parse_from_str(text, layout) {
            return Some(parsed);
        }
    }
    None
}

/// Parse the strict change-log timestamp `%Y-%m-%dT%H:%M:%SZ`.
pub fn parse_change_timestamp(text: &str) -> Option<DateTime<Utc>> {
    NaiveDateTime::parse_from_str(text, "%Y-%m-%dT%H:%M:%SZ")
        .ok()
        .map(|naive| Utc.from_utc_datetime(&naive))
}

/// `int((completed_at - started_at).total_seconds() * 1000)`; 0 when either
/// side is missing or unparsable.
pub fn duration_ms(started_at: &str, completed_at: Option<&str>) -> i64 {
    let Some(completed_text) = completed_at else {
        return 0;
    };
    let Some(started) = parse_python_datetime(started_at) else {
        return 0;
    };
    let Some(completed) = parse_python_datetime(completed_text) else {
        return 0;
    };
    completed.signed_duration_since(started).num_milliseconds()
}

/// An ISO-8601 timestamp string kept losslessly, like the Pydantic `str`
/// fields it stands in for (DATA-03 `Timestamp` equivalent).
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Timestamp(String);

impl Timestamp {
    /// Wrap an existing string.
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// `datetime.now().isoformat()` in local time.
    pub fn now() -> Self {
        Self(now_local_iso())
    }

    /// The raw string.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for Timestamp {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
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

#[cfg(test)]
mod tests {
    use super::*;

    // Parity: tracker_db.py::_now_iso
    #[test]
    fn now_iso_has_second_precision_and_offset() {
        let value = now_iso();
        assert_eq!(value.len(), "2026-01-01T00:00:00+00:00".len());
        assert!(value.ends_with("+00:00"));
        assert_eq!(&value[4..5], "-");
    }

    // Parity: Python datetime.now().isoformat().
    #[test]
    fn local_iso_omits_offset() {
        let value = now_local_iso();
        assert!(
            value.len() == 19 || value.len() == 26,
            "seconds or microsecond ISO: {value}"
        );
        assert_eq!(&value[10..11], "T");
        assert!(!value.contains('+'), "no offset: {value}");
    }

    // Parity: Python timedelta.total_seconds() * 1000 truncation.
    #[test]
    fn duration_is_truncated_to_milliseconds() {
        let ms = duration_ms("2025-01-01T00:00:00", Some("2025-01-01T00:00:01.234567"));
        assert_eq!(ms, 1234);
        assert_eq!(duration_ms("2025-01-01T00:00:00", None), 0);
        assert_eq!(duration_ms("not a date", Some("also not")), 0);
    }

    // Parity: Pydantic datetime serializes as an ISO string.
    #[test]
    fn timestamp_round_trips() {
        let ts = Timestamp::now();
        let json = serde_json::to_string(&ts).unwrap_or_default();
        let parsed: Timestamp = serde_json::from_str(&json).unwrap_or_default();
        assert_eq!(parsed, ts);
    }

    // Parity: uuid4().hex slicing shapes.
    #[test]
    fn random_hex_shapes() {
        assert_eq!(random_hex8().len(), 8);
        assert_eq!(random_hex16().len(), 16);
        assert_eq!(random_hex32().len(), 32);
    }
}
