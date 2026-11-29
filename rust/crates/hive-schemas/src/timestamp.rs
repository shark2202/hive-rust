//! Python-datetime-compatible timestamp rendering and parsing.
//!
//! Trace: DATA-02. Upstream: every `datetime` field in `framework/schemas/`
//! serialized via Pydantic; reference: go_hive/go-hive/internal/schemas/types.go.

use chrono::{DateTime, FixedOffset, Local, NaiveDate, NaiveDateTime, Timelike};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::error::SchemaError;

/// A Python `datetime`: either naive (`datetime.now()`) or timezone-aware.
///
/// Python's `datetime.now()` is naive local time and `isoformat()` prints no
/// suffix; an aware value keeps its `+HH:MM` offset. Both are preserved.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Timestamp {
    /// Naive local time (`datetime.now()`).
    Naive(NaiveDateTime),
    /// Timezone-aware time.
    Aware(DateTime<FixedOffset>),
}

impl Timestamp {
    /// `datetime.now()` — naive local time.
    #[must_use]
    pub fn now() -> Self {
        Self::Naive(Local::now().naive_local())
    }

    /// Wrap a naive datetime.
    #[must_use]
    pub fn from_naive(datetime: NaiveDateTime) -> Self {
        Self::Naive(datetime)
    }

    /// Wrap a timezone-aware datetime.
    #[must_use]
    pub fn from_aware(datetime: DateTime<FixedOffset>) -> Self {
        Self::Aware(datetime)
    }

    /// The value as a naive datetime (aware values are converted to local time).
    #[must_use]
    pub fn as_naive(&self) -> NaiveDateTime {
        match self {
            Self::Naive(datetime) => *datetime,
            Self::Aware(datetime) => datetime.naive_local(),
        }
    }

    /// Whole milliseconds between `earlier` and `self`.
    ///
    /// Mirrors Python's `int((self - earlier).total_seconds() * 1000)`: the
    /// result truncates toward zero. Mixed naive/aware operands are compared in
    /// local time instead of raising `TypeError`.
    #[must_use]
    pub fn duration_ms_since(&self, earlier: &Self) -> i64 {
        (self.as_naive() - earlier.as_naive()).num_milliseconds()
    }

    /// Render exactly like `datetime.isoformat()`.
    ///
    /// Microseconds are six digits and trailing zeros are kept; a whole second
    /// carries no fraction. The UTC offset is appended only for aware values.
    #[must_use]
    pub fn to_iso_string(&self) -> String {
        match self {
            Self::Naive(datetime) => format_naive(datetime, None),
            Self::Aware(datetime) => {
                format_naive(&datetime.naive_local(), Some(*datetime.offset()))
            }
        }
    }
}

impl Serialize for Timestamp {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_iso_string())
    }
}

impl<'de> Deserialize<'de> for Timestamp {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        parse_iso(&text).map_err(serde::de::Error::custom)
    }
}

fn format_naive(datetime: &NaiveDateTime, offset: Option<FixedOffset>) -> String {
    let mut out = datetime.format("%Y-%m-%dT%H:%M:%S").to_string();
    let micros = datetime.nanosecond() / 1_000;
    if micros != 0 {
        out.push('.');
        out.push_str(&format!("{micros:06}"));
    }
    if let Some(offset) = offset {
        out.push_str(&offset.to_string());
    }
    out
}

/// Parse an ISO-8601 timestamp the way `datetime.fromisoformat` accepts it.
///
/// A value with an offset (`Z`, `+00:00`, `+0000`) stays aware; a naive value
/// is interpreted as local time, exactly like Python.
pub fn parse_iso(text: &str) -> Result<Timestamp, SchemaError> {
    if text.is_empty() {
        return Err(SchemaError::Timestamp("empty timestamp".to_string()));
    }
    if let Ok(datetime) = DateTime::parse_from_rfc3339(text) {
        return Ok(Timestamp::Aware(datetime));
    }
    for layout in ["%Y-%m-%dT%H:%M:%S%.f%z", "%Y-%m-%dT%H:%M:%S%z"] {
        if let Ok(datetime) = DateTime::parse_from_str(text, layout) {
            return Ok(Timestamp::Aware(datetime));
        }
    }
    for layout in [
        "%Y-%m-%dT%H:%M:%S%.f",
        "%Y-%m-%dT%H:%M:%S",
        "%Y-%m-%dT%H:%M",
        "%Y-%m-%d %H:%M:%S%.f",
        "%Y-%m-%d %H:%M:%S",
    ] {
        if let Ok(datetime) = NaiveDateTime::parse_from_str(text, layout) {
            return Ok(Timestamp::Naive(datetime));
        }
    }
    if let Ok(date) = NaiveDate::parse_from_str(text, "%Y-%m-%d")
        && let Some(datetime) = date.and_hms_opt(0, 0, 0)
    {
        return Ok(Timestamp::Naive(datetime));
    }
    Err(SchemaError::Timestamp(format!(
        "invalid timestamp {text:?}"
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    // Parity: go_hive/internal/schemas/parity_test.go::
    //   TestTimestampMarshalMatchesPythonLocalISOFormat
    #[test]
    fn microsecond_precision_matches_isoformat() {
        let naive = NaiveDate::from_ymd_opt(2026, 11, 24)
            .unwrap()
            .and_hms_micro_opt(9, 30, 15, 123_456)
            .unwrap();
        assert_eq!(
            Timestamp::from_naive(naive).to_iso_string(),
            "2026-11-24T09:30:15.123456"
        );

        let whole = NaiveDate::from_ymd_opt(2026, 11, 24)
            .unwrap()
            .and_hms_opt(9, 30, 15)
            .unwrap();
        assert_eq!(
            Timestamp::from_naive(whole).to_iso_string(),
            "2026-11-24T09:30:15"
        );
    }

    // Parity: go_hive/internal/schemas/parity_test.go::
    //   TestTimestampMarshalMatchesPythonLocalISOFormat (aware offset).
    #[test]
    fn aware_timestamp_keeps_offset() {
        let aware = DateTime::parse_from_rfc3339("2026-11-24T01:30:15Z").unwrap();
        assert_eq!(
            Timestamp::from_aware(aware).to_iso_string(),
            "2026-11-24T01:30:15+00:00"
        );
    }

    // Parity: go_hive/internal/schemas/parity_test.go::TestParseISOTimeTreatsNaiveAsLocal
    #[test]
    fn parse_naive_and_aware() {
        match parse_iso("2026-11-24T09:30:15.123456").unwrap() {
            Timestamp::Naive(datetime) => {
                assert_eq!(datetime.nanosecond() / 1_000, 123_456);
            }
            Timestamp::Aware(_) => panic!("expected a naive timestamp"),
        }
        match parse_iso("2026-11-24T01:30:15Z").unwrap() {
            Timestamp::Aware(datetime) => {
                assert_eq!(datetime.offset().local_minus_utc(), 0);
            }
            Timestamp::Naive(_) => panic!("expected an aware timestamp"),
        }
    }

    // Parity-exempt: defensive parsing of malformed input; upstream raises
    // ValueError from datetime.fromisoformat.
    #[test]
    fn empty_and_garbage_are_rejected() {
        assert!(parse_iso("").is_err());
        assert!(parse_iso("not-a-timestamp").is_err());
    }

    // Parity: framework/schemas/*.py datetime fields serialize via
    // datetime.isoformat(); null is rejected.
    #[test]
    fn json_round_trip() {
        let original = parse_iso("2026-11-24T09:30:15.123456").unwrap();
        let encoded = serde_json::to_string(&original).unwrap();
        assert_eq!(encoded, "\"2026-11-24T09:30:15.123456\"");
        let decoded: Timestamp = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, original);
        // Pydantic rejects null for a datetime field.
        assert!(serde_json::from_str::<Timestamp>("null").is_err());
    }
}
