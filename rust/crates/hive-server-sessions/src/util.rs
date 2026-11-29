//! Small Python-semantics helpers shared by the route modules.
//!
//! Trace: SRV-03/08. Parity: `framework/config.py` / Go `routeutil.go`
//! helpers (`pyTruthy`, `round1`, `parsePythonInt`).

use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;

/// The path itself followed by every ancestor (`Path::parents` includes self).
pub fn ancestors(path: &Path) -> impl Iterator<Item = &Path> {
    std::iter::successors(Some(path), |current| current.parent())
}

/// Python truthiness for JSON values.
pub fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::String(text) => !text.is_empty(),
        Value::Number(number) => number.as_f64().is_some_and(|value| value != 0.0),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
    }
}

/// `truthy(map.get(key))`.
pub fn truthy_key(map: &serde_json::Map<String, Value>, key: &str) -> bool {
    map.get(key).is_some_and(truthy)
}

/// Wall-clock seconds as `f64` (Python `time.time()`).
pub fn now_secs() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs_f64())
        .unwrap_or(0.0)
}

/// `round(value, 1)` with Python/Go banker's rounding.
///
/// Parity: `routes_sessions.py::_session_to_live_dict` (`round(..., 1)`),
/// `routes_sessions.go::round1` (`math.RoundToEven`).
pub fn round1(value: f64) -> f64 {
    if !value.is_finite() {
        return value;
    }
    (value * 10.0).round_ties_even() / 10.0
}

/// Python `int(text)` for the forms the query parser accepts.
///
/// Accepts surrounding whitespace, an optional sign and single underscores
/// between ASCII digits (`int("1_000") == 1000`). Returns `None` for anything
/// Python would reject.
pub fn parse_python_int(raw: &str) -> Option<i64> {
    let text = raw.trim();
    let (negative, digits) = match text.as_bytes().first() {
        Some(b'+') => (false, &text[1..]),
        Some(b'-') => (true, &text[1..]),
        _ => (false, text),
    };
    if digits.is_empty() {
        return None;
    }
    let mut value: i64 = 0;
    let mut previous_was_digit = false;
    for (index, byte) in digits.bytes().enumerate() {
        if byte == b'_' {
            let next_is_digit = digits
                .as_bytes()
                .get(index + 1)
                .is_some_and(u8::is_ascii_digit);
            if index == 0 || index + 1 == digits.len() || !previous_was_digit || !next_is_digit {
                return None;
            }
            previous_was_digit = false;
            continue;
        }
        if !byte.is_ascii_digit() {
            return None;
        }
        value = value.checked_mul(10)?.checked_add(i64::from(byte - b'0'))?;
        previous_was_digit = true;
    }
    if !previous_was_digit {
        return None;
    }
    Some(if negative { -value } else { value })
}

/// Read `name` from a query string, falling back when absent/invalid.
pub fn query_int(query: Option<&str>, name: &str, default: Option<i64>) -> Option<i64> {
    let Some(query) = query else {
        return default;
    };
    for pair in query.split('&') {
        let (key, raw) = match pair.split_once('=') {
            Some((key, raw)) => (key, raw),
            None => (pair, ""),
        };
        if percent_decode(key) == name {
            return parse_python_int(&percent_decode(raw)).or(default);
        }
    }
    default
}

/// Minimal query-string percent decoding (`%XX` and `+`).
fn percent_decode(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'+' => {
                out.push(b' ');
                index += 1;
            }
            b'%' if index + 2 < bytes.len() => {
                let high = (bytes[index + 1] as char).to_digit(16);
                let low = (bytes[index + 2] as char).to_digit(16);
                match (high, low) {
                    (Some(high), Some(low)) => {
                        out.push((high * 16 + low) as u8);
                        index += 3;
                    }
                    _ => {
                        out.push(bytes[index]);
                        index += 1;
                    }
                }
            }
            byte => {
                out.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn truthiness_matches_python() {
        assert!(!truthy(&Value::Null));
        assert!(!truthy(&json!(0)));
        assert!(!truthy(&json!("")));
        assert!(!truthy(&json!([])));
        assert!(!truthy(&json!({})));
        assert!(truthy(&json!(1)));
        assert!(truthy(&json!("x")));
        assert!(truthy(&json!([0])));
    }

    #[test]
    fn round1_uses_bankers_rounding() {
        assert_eq!(round1(1.25), 1.2);
        assert_eq!(round1(1.35), 1.4);
        assert_eq!(round1(0.25), 0.2);
        assert_eq!(round1(0.75), 0.8);
    }

    #[test]
    fn python_int_accepts_underscores_and_signs() {
        assert_eq!(parse_python_int("42"), Some(42));
        assert_eq!(parse_python_int("  -7 "), Some(-7));
        assert_eq!(parse_python_int("+12"), Some(12));
        assert_eq!(parse_python_int("1_000"), Some(1000));
        assert_eq!(parse_python_int("1__0"), None);
        assert_eq!(parse_python_int("_1"), None);
        assert_eq!(parse_python_int("12abc"), None);
        assert_eq!(parse_python_int(""), None);
        assert_eq!(parse_python_int("-"), None);
    }

    #[test]
    fn query_ints_follow_int_param_semantics() {
        assert_eq!(query_int(Some("limit=25"), "limit", Some(500)), Some(25));
        assert_eq!(query_int(Some("limit=x"), "limit", Some(500)), Some(500));
        assert_eq!(query_int(Some("other=1"), "limit", Some(500)), Some(500));
        assert_eq!(query_int(None, "limit", Some(500)), Some(500));
        assert_eq!(
            query_int(Some("before_offset=1_0"), "before_offset", None),
            Some(10)
        );
        assert_eq!(query_int(Some("limit=7"), "limit", None), Some(7));
    }
}
