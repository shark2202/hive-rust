//! ISO-8601 timestamps with Python `datetime.fromisoformat` semantics.
//!
//! Trace: DATA-13. Parity: `framework/host/triggers.py::_parse_iso` and
//! Python's `.astimezone(UTC).isoformat()`.
//!
//! `_parse_iso` replaces `Z` with `+00:00`, accepts every form
//! `datetime.fromisoformat` accepts (with at most six fractional digits),
//! treats naive input as UTC and returns `None` on `ValueError`.
//! Formatting always emits UTC with a `+00:00` suffix and a six-digit
//! fraction only when the microsecond part is non-zero.

use chrono::{DateTime, Datelike, NaiveDate, NaiveDateTime, TimeZone, Timelike, Utc};

/// Fraction of a second with more than six digits is rejected upstream.
const MAX_FRACTION_DIGITS: usize = 6;

/// Parse an upstream timestamp string.
///
/// An empty string, a missing argument and any unparseable value yield
/// `None`, matching `_parse_iso`. Offsets are converted to UTC; naive values
/// are interpreted as UTC.
pub fn parse_iso(ts: Option<&str>) -> Option<DateTime<Utc>> {
    let ts = ts?;
    if ts.is_empty() {
        return None;
    }
    if !fraction_is_valid(ts) {
        return None;
    }
    let normalized = ts.replace('Z', "+00:00");

    let offset_formats = [
        "%Y-%m-%dT%H:%M:%S%.f%:z",
        "%Y-%m-%d %H:%M:%S%.f%:z",
        "%Y-%m-%dT%H:%M%:z",
        "%Y-%m-%d %H:%M%:z",
        "%Y-%m-%dT%H:%M:%S%.f%z",
        "%Y-%m-%d %H:%M:%S%.f%z",
        "%Y-%m-%dT%H:%M%z",
        "%Y-%m-%d %H:%M%z",
    ];
    for fmt in offset_formats {
        if let Ok(dt) = DateTime::parse_from_str(&normalized, fmt) {
            return Some(dt.with_timezone(&Utc));
        }
    }

    let naive_formats = [
        "%Y-%m-%dT%H:%M:%S%.f",
        "%Y-%m-%d %H:%M:%S%.f",
        "%Y-%m-%dT%H:%M",
        "%Y-%m-%d %H:%M",
    ];
    for fmt in naive_formats {
        if let Ok(naive) = NaiveDateTime::parse_from_str(&normalized, fmt) {
            return Utc.from_local_datetime(&naive).single();
        }
    }
    if let Ok(date) = NaiveDate::parse_from_str(&normalized, "%Y-%m-%d") {
        return date.and_hms_opt(0, 0, 0).map(|n| Utc.from_utc_datetime(&n));
    }
    None
}

/// Python rejects fractions longer than six digits and an empty fraction.
fn fraction_is_valid(ts: &str) -> bool {
    let Some(dot) = ts.find('.') else {
        return true;
    };
    let digits = ts[dot + 1..]
        .chars()
        .take_while(char::is_ascii_digit)
        .count();
    (1..=MAX_FRACTION_DIGITS).contains(&digits)
}

/// Format a UTC instant the way `datetime.isoformat()` does after
/// `astimezone(UTC)`: `YYYY-MM-DDTHH:MM:SS[.ffffff]+00:00`.
pub fn format_iso(dt: DateTime<Utc>) -> String {
    let micros = dt.nanosecond() / 1_000 % 1_000_000;
    let mut out = format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}",
        dt.year(),
        dt.month(),
        dt.day(),
        dt.hour(),
        dt.minute(),
        dt.second()
    );
    if micros != 0 {
        out.push_str(&format!(".{micros:06}"));
    }
    out.push_str("+00:00");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_z_and_offsets() {
        assert_eq!(
            format_iso(parse_iso(Some("2026-05-22T16:00:00Z")).unwrap()),
            "2026-05-22T16:00:00+00:00"
        );
        assert_eq!(
            format_iso(parse_iso(Some("2026-05-22T18:00:00+02:00")).unwrap()),
            "2026-05-22T16:00:00+00:00"
        );
        assert_eq!(
            format_iso(parse_iso(Some("2026-05-22 16:00:00+00:00")).unwrap()),
            "2026-05-22T16:00:00+00:00"
        );
    }

    #[test]
    fn parses_microseconds() {
        let dt = parse_iso(Some("2026-05-18T09:00:00.500000+00:00")).unwrap();
        assert_eq!(dt.nanosecond(), 500_000_000);
        assert_eq!(format_iso(dt), "2026-05-18T09:00:00.500000+00:00");
        // Trailing zeros are not emitted by Python's isoformat.
        assert_eq!(
            format_iso(parse_iso(Some("2026-05-18T09:00:00.100000+00:00")).unwrap()),
            "2026-05-18T09:00:00.100000+00:00"
        );
        assert_eq!(
            format_iso(parse_iso(Some("2026-05-18T09:00:00.000001Z")).unwrap()),
            "2026-05-18T09:00:00.000001+00:00"
        );
    }

    #[test]
    fn naive_and_date_only_inputs_are_utc() {
        assert_eq!(
            format_iso(parse_iso(Some("2026-05-18T09:00:00")).unwrap()),
            "2026-05-18T09:00:00+00:00"
        );
        assert_eq!(
            format_iso(parse_iso(Some("2026-05-18T09:00")).unwrap()),
            "2026-05-18T09:00:00+00:00"
        );
        assert_eq!(
            format_iso(parse_iso(Some("2026-05-18")).unwrap()),
            "2026-05-18T00:00:00+00:00"
        );
    }

    #[test]
    fn rejects_garbage_and_long_fractions() {
        assert!(parse_iso(None).is_none());
        assert!(parse_iso(Some("")).is_none());
        assert!(parse_iso(Some("not-a-date")).is_none());
        assert!(parse_iso(Some("2026-05-18T09:00:00.1234567+00:00")).is_none());
        assert!(parse_iso(Some("2026-05-18T09:00:00.")).is_none());
        assert!(parse_iso(Some("2026-13-01T00:00:00+00:00")).is_none());
    }
}
