//! Small Python-compatibility helpers shared by the port.
//!
//! Trace: DATA-07. These exist because several observable strings and
//! lengths are computed with Python semantics: `str()` of YAML scalars,
//! `str.strip()`/`str.rstrip()` whitespace (which includes U+001C–U+001F),
//! `len()` over characters (R-013), Python truthiness, and
//! `datetime.isoformat()`.

use chrono::{DateTime, Datelike, FixedOffset, NaiveDate, NaiveDateTime, Timelike, Utc};
use serde_json::Value as JsonValue;
use serde_yaml::Value as YamlValue;

/// Python's `str.isspace()` / `str.strip()` character set.
pub fn py_is_space(ch: char) -> bool {
    matches!(ch, '\u{1c}'..='\u{1f}') || ch.is_whitespace()
}

/// Python `str.strip()`.
pub fn py_strip(text: &str) -> &str {
    text.trim_matches(py_is_space)
}

/// Python `str.rstrip()`.
pub fn py_rstrip(text: &str) -> &str {
    text.trim_end_matches(py_is_space)
}

/// Python `str.lstrip()`.
pub fn py_lstrip(text: &str) -> &str {
    text.trim_start_matches(py_is_space)
}

/// Python `len(text)` for `str` (code points, not bytes; R-013).
pub fn py_len(text: &str) -> usize {
    text.chars().count()
}

/// Python `bool(value)` for JSON values.
pub fn json_truthy(value: &JsonValue) -> bool {
    match value {
        JsonValue::Null => false,
        JsonValue::Bool(flag) => *flag,
        JsonValue::Number(number) => number.as_f64().is_some_and(|float| float != 0.0),
        JsonValue::String(text) => !text.is_empty(),
        JsonValue::Array(items) => !items.is_empty(),
        JsonValue::Object(map) => !map.is_empty(),
    }
}

/// Python `bool(value)` for YAML values.
pub fn yaml_truthy(value: &YamlValue) -> bool {
    match value {
        YamlValue::Null => false,
        YamlValue::Bool(flag) => *flag,
        YamlValue::Number(number) => number.as_f64().is_some_and(|float| float != 0.0),
        YamlValue::String(text) => !text.is_empty(),
        YamlValue::Sequence(items) => !items.is_empty(),
        YamlValue::Mapping(map) => !map.is_empty(),
        YamlValue::Tagged(tagged) => yaml_truthy(&tagged.value),
    }
}

/// Python `str(value)` for the YAML scalar types the frontmatter uses.
pub fn py_str_yaml(value: &YamlValue) -> String {
    match value {
        YamlValue::Null => "None".to_string(),
        YamlValue::Bool(true) => "True".to_string(),
        YamlValue::Bool(false) => "False".to_string(),
        YamlValue::Number(number) => {
            if let Some(int) = number.as_i64() {
                int.to_string()
            } else if let Some(uint) = number.as_u64() {
                uint.to_string()
            } else {
                number.as_f64().map(py_float_str).unwrap_or_default()
            }
        }
        YamlValue::String(text) => text.clone(),
        YamlValue::Sequence(items) => format!(
            "[{}]",
            items
                .iter()
                .map(py_repr_yaml)
                .collect::<Vec<_>>()
                .join(", ")
        ),
        YamlValue::Mapping(map) => {
            let mut parts = Vec::with_capacity(map.len());
            for (key, item) in map {
                parts.push(format!("{}: {}", py_repr_yaml(key), py_repr_yaml(item)));
            }
            format!("{{{}}}", parts.join(", "))
        }
        YamlValue::Tagged(tagged) => py_str_yaml(&tagged.value),
    }
}

/// Python `repr(value)` for the validator's diagnostic messages.
pub fn py_repr_yaml(value: &YamlValue) -> String {
    match value {
        YamlValue::String(text) => format!("'{text}'"),
        YamlValue::Null => "None".to_string(),
        _ => py_str_yaml(value),
    }
}

/// Python `str(value)` for JSON values (registry/install request fields).
pub fn py_str_json(value: &JsonValue) -> String {
    match value {
        JsonValue::Null => "None".to_string(),
        JsonValue::Bool(true) => "True".to_string(),
        JsonValue::Bool(false) => "False".to_string(),
        JsonValue::Number(number) => {
            if let Some(int) = number.as_i64() {
                int.to_string()
            } else if let Some(uint) = number.as_u64() {
                uint.to_string()
            } else {
                number.as_f64().map(py_float_str).unwrap_or_default()
            }
        }
        JsonValue::String(text) => text.clone(),
        JsonValue::Array(items) => format!(
            "[{}]",
            items
                .iter()
                .map(py_repr_json)
                .collect::<Vec<_>>()
                .join(", ")
        ),
        JsonValue::Object(map) => {
            let mut parts = Vec::with_capacity(map.len());
            for (key, item) in map {
                parts.push(format!("'{key}': {}", py_repr_json(item)));
            }
            format!("{{{}}}", parts.join(", "))
        }
    }
}

/// Python `repr(value)` for JSON values.
pub fn py_repr_json(value: &JsonValue) -> String {
    match value {
        JsonValue::String(text) => format!("'{text}'"),
        _ => py_str_json(value),
    }
}

fn py_float_str(value: f64) -> String {
    if value.is_nan() {
        return "nan".to_string();
    }
    if value.is_infinite() {
        return if value.is_sign_negative() {
            "-inf".to_string()
        } else {
            "inf".to_string()
        };
    }
    if value == value.trunc() && value.abs() < 1e16 {
        return format!("{value:.1}");
    }
    format!("{value}")
}

/// Python `int(value)` where the value is numeric, boolean or numeric text.
pub fn json_as_int(value: &JsonValue, fallback: i64) -> i64 {
    match value {
        JsonValue::Bool(flag) => i64::from(*flag),
        JsonValue::Number(number) => {
            if let Some(int) = number.as_i64() {
                int
            } else if let Some(uint) = number.as_u64() {
                i64::try_from(uint).unwrap_or(fallback)
            } else {
                number
                    .as_f64()
                    .map(|float| float as i64)
                    .unwrap_or(fallback)
            }
        }
        JsonValue::String(text) => text.trim().parse().unwrap_or(fallback),
        _ => fallback,
    }
}

/// Current time as an aware UTC datetime.
pub fn utc_now() -> DateTime<FixedOffset> {
    Utc::now().fixed_offset()
}

/// Python `datetime.isoformat()` with microsecond precision and a numeric
/// offset (`+00:00`, never `Z`).
pub fn python_isoformat(value: DateTime<FixedOffset>) -> String {
    let mut rendered = format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}",
        value.year(),
        value.month(),
        value.day(),
        value.hour(),
        value.minute(),
        value.second()
    );
    let micros = value.nanosecond() / 1_000;
    if micros != 0 {
        rendered.push_str(&format!(".{micros:06}"));
    }
    rendered.push_str(&value.format("%:z").to_string());
    rendered
}

/// Parse the ISO-8601 shapes `datetime.fromisoformat()` accepts in this port
/// (RFC 3339 with offset, or a naive timestamp interpreted as UTC).
pub fn parse_python_iso(raw: &str) -> Option<DateTime<FixedOffset>> {
    let text = raw.trim();
    if let Ok(parsed) = DateTime::parse_from_rfc3339(text) {
        return Some(parsed);
    }
    let formats = [
        "%Y-%m-%dT%H:%M:%S%.f",
        "%Y-%m-%dT%H:%M:%S",
        "%Y-%m-%d %H:%M:%S%.f",
        "%Y-%m-%d %H:%M:%S",
    ];
    for format in formats {
        if let Ok(naive) = NaiveDateTime::parse_from_str(text, format) {
            let offset = FixedOffset::east_opt(0)?;
            return Some(naive.and_utc().with_timezone(&offset));
        }
    }
    if let Ok(date) = NaiveDate::parse_from_str(text, "%Y-%m-%d") {
        let offset = FixedOffset::east_opt(0)?;
        return Some(date.and_hms_opt(0, 0, 0)?.and_utc().with_timezone(&offset));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn python_whitespace_includes_c0_separators() {
        assert_eq!(py_strip("\u{1c} a \u{1f}"), "a");
        assert_eq!(py_strip("\u{a0}a\u{a0}"), "a");
        assert_eq!(py_rstrip("a \n\t"), "a");
        assert_eq!(py_lstrip(" \n a"), "a");
    }

    #[test]
    fn python_str_of_yaml_scalars() {
        assert_eq!(py_str_yaml(&YamlValue::Null), "None");
        assert_eq!(py_str_yaml(&YamlValue::Bool(true)), "True");
        assert_eq!(py_str_yaml(&serde_yaml::from_str("7").unwrap()), "7");
        assert_eq!(py_str_yaml(&serde_yaml::from_str("1.5").unwrap()), "1.5");
        assert_eq!(py_str_yaml(&serde_yaml::from_str("1.0").unwrap()), "1.0");
        assert_eq!(
            py_str_yaml(&serde_yaml::from_str("[a, 2]").unwrap()),
            "['a', 2]"
        );
    }

    #[test]
    fn truthiness_matches_python() {
        assert!(!json_truthy(&JsonValue::Null));
        assert!(!json_truthy(&serde_json::json!(0)));
        assert!(json_truthy(&serde_json::json!(1)));
        assert!(!json_truthy(&serde_json::json!("")));
        assert!(!json_truthy(&serde_json::json!([])));
        assert!(!yaml_truthy(&YamlValue::Null));
        assert!(!yaml_truthy(&YamlValue::Sequence(vec![])));
    }

    #[test]
    fn isoformat_uses_numeric_utc_offset_and_microseconds() {
        let value = DateTime::parse_from_rfc3339("2026-04-21T00:00:00+00:00").unwrap();
        assert_eq!(python_isoformat(value), "2026-04-21T00:00:00+00:00");
        let with_micros = DateTime::parse_from_rfc3339("2026-04-21T00:00:00.123456+00:00").unwrap();
        assert_eq!(
            python_isoformat(with_micros),
            "2026-04-21T00:00:00.123456+00:00"
        );
        let offset = DateTime::parse_from_rfc3339("2026-04-21T10:00:00.5+05:30").unwrap();
        assert_eq!(python_isoformat(offset), "2026-04-21T10:00:00.500000+05:30");
    }

    #[test]
    fn parse_iso_accepts_naive_and_offset_forms() {
        assert!(parse_python_iso("2026-04-21T00:00:00+00:00").is_some());
        assert!(parse_python_iso("2026-04-21T00:00:00").is_some());
        assert!(parse_python_iso("2026-04-21").is_some());
        assert!(parse_python_iso("not-a-date").is_none());
    }
}
