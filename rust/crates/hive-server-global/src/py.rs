//! Python-semantics helpers for the global/CRM route group.
//!
//! Trace: SRV-04/SRV-07. The upstream handlers lean on Python truthiness,
//! `str()`/`repr()`, `int()` coercions and `dict.get(key)` defaults. Keeping
//! those rules here makes the observable error text (`invalid identifier: …`,
//! `unknown columns: [...]`, `missing primary key columns: [...]`) match the
//! Python source (ADR-003).
//!
//! Parity: `framework/server/routes_colony_workers.py` and
//! `framework/global_db/grid_query.py`.

use serde_json::{Map, Value};

/// Python truthiness over a decoded JSON value.
pub fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().is_some_and(|value| value != 0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
    }
}

/// Python `str(value)` for JSON values.
pub fn py_str(value: &Value) -> String {
    match value {
        Value::Null => "None".to_string(),
        Value::Bool(true) => "True".to_string(),
        Value::Bool(false) => "False".to_string(),
        Value::Number(number) => number.to_string(),
        Value::String(text) => text.clone(),
        Value::Array(_) | Value::Object(_) => py_repr_value(value),
    }
}

/// Python `repr(value)` for the JSON values that reach formatted messages.
pub fn py_repr_value(value: &Value) -> String {
    match value {
        Value::Null => "None".to_string(),
        Value::Bool(true) => "True".to_string(),
        Value::Bool(false) => "False".to_string(),
        Value::Number(number) => number.to_string(),
        Value::String(text) => py_repr_str(text),
        Value::Array(items) => {
            let parts: Vec<String> = items.iter().map(py_repr_value).collect();
            format!("[{}]", parts.join(", "))
        }
        Value::Object(map) => {
            let parts: Vec<String> = map
                .iter()
                .map(|(key, value)| format!("{}: {}", py_repr_str(key), py_repr_value(value)))
                .collect();
            format!("{{{}}}", parts.join(", "))
        }
    }
}

/// Python `repr(str)`: single quotes unless the value itself has one and no
/// double quote.
pub fn py_repr_str(text: &str) -> String {
    let quote = if text.contains('\'') && !text.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::with_capacity(text.len() + 2);
    out.push(quote);
    for ch in text.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            ch if ch == quote => {
                out.push('\\');
                out.push(ch);
            }
            ch => out.push(ch),
        }
    }
    out.push(quote);
    out
}

/// `repr(list[str])`, e.g. `['lead_id', 'email']`.
pub fn py_list_repr(items: &[String]) -> String {
    let parts: Vec<String> = items.iter().map(|item| py_repr_str(item)).collect();
    format!("[{}]", parts.join(", "))
}

/// Python `int(value)` with its coercions; `None` where Python raises.
///
/// Floats truncate toward zero, numeric strings are accepted, and `None`,
/// arrays and objects raise (`None` here). Magnitudes beyond `i64` saturate;
/// every caller clamps or only compares against a small cap.
pub fn py_int(value: &Value) -> Option<i64> {
    match value {
        Value::Bool(flag) => Some(i64::from(*flag)),
        Value::Number(number) => {
            if let Some(int) = number.as_i64() {
                Some(int)
            } else if let Some(uint) = number.as_u64() {
                Some(i64::try_from(uint).unwrap_or(i64::MAX))
            } else {
                number.as_f64().map(|float| float as i64)
            }
        }
        Value::String(text) => text.trim().parse::<i64>().ok(),
        Value::Null | Value::Array(_) | Value::Object(_) => None,
    }
}

/// `int(value)` with a default for a **missing** key (`dict.get(key, default)`).
///
/// A present `null` is an error, matching Python (`int(None)` raises).
pub fn py_int_with_default(body: &Map<String, Value>, key: &str, default: i64) -> Option<i64> {
    match body.get(key) {
        None => Some(default),
        Some(value) => py_int(value),
    }
}

/// The first value for `key` in an ordered query-string pair list.
///
/// Parity: aiohttp `MultiDict.get`, which returns the first occurrence.
pub fn first_param<'a>(pairs: &'a [(String, String)], key: &str) -> Option<&'a str> {
    pairs
        .iter()
        .find(|(candidate, _)| candidate == key)
        .map(|(_, value)| value.as_str())
}

/// Parse a raw query string into ordered `(key, value)` pairs.
///
/// `+` decodes to a space and `%XX` to its byte; invalid escapes are kept
/// verbatim and invalid UTF-8 is replaced, so a malformed query never panics.
pub fn parse_query(raw: Option<&str>) -> Vec<(String, String)> {
    let Some(raw) = raw else {
        return Vec::new();
    };
    raw.split('&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| match pair.split_once('=') {
            Some((key, value)) => (form_decode(key), form_decode(value)),
            None => (form_decode(pair), String::new()),
        })
        .collect()
}

fn form_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'+' => {
                out.push(b' ');
                index += 1;
            }
            b'%' if index + 2 < bytes.len() => {
                match (hex_digit(bytes[index + 1]), hex_digit(bytes[index + 2])) {
                    (Some(high), Some(low)) => {
                        out.push((high << 4) | low);
                        index += 3;
                    }
                    _ => {
                        out.push(b'%');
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

fn hex_digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn python_truthiness() {
        assert!(!truthy(&Value::Null));
        assert!(!truthy(&json!(0)));
        assert!(!truthy(&json!("")));
        assert!(!truthy(&json!([])));
        assert!(!truthy(&json!({})));
        assert!(truthy(&json!(0.1)));
        assert!(truthy(&json!("x")));
        assert!(truthy(&json!([0])));
        assert!(truthy(&json!({"a": null})));
    }

    #[test]
    fn repr_matches_python_shapes() {
        assert_eq!(
            py_repr_value(&json!([1, "a", true, null])),
            "[1, 'a', True, None]"
        );
        assert_eq!(
            py_repr_value(&json!({"a": 1, "b": "x"})),
            "{'a': 1, 'b': 'x'}"
        );
        assert_eq!(py_repr_str("it's"), "\"it's\"");
        assert_eq!(py_repr_str("a'b\"c"), "'a\\'b\"c'");
        assert_eq!(py_list_repr(&["lead_id".to_string()]), "['lead_id']");
        assert_eq!(py_list_repr(&[]), "[]");
        assert_eq!(py_str(&Value::Null), "None");
    }

    #[test]
    fn int_coercions_match_python() {
        assert_eq!(py_int(&json!(5.9)), Some(5));
        assert_eq!(py_int(&json!(-5.9)), Some(-5));
        assert_eq!(py_int(&json!("12")), Some(12));
        assert_eq!(py_int(&json!(" 12 ")), Some(12));
        assert_eq!(py_int(&json!("x")), None);
        assert_eq!(py_int(&json!(true)), Some(1));
        assert_eq!(py_int(&Value::Null), None);
        assert_eq!(py_int(&json!([1])), None);
        assert_eq!(
            py_int_with_default(&json!({}).as_object().unwrap().clone(), "limit", 100),
            Some(100)
        );
        assert_eq!(
            py_int_with_default(
                &json!({"limit": null}).as_object().unwrap().clone(),
                "limit",
                100
            ),
            None
        );
    }

    #[test]
    fn query_parsing_is_ordered_and_first_wins() {
        let pairs = parse_query(Some("since=a+b%2Bc&limit=5&limit=9&flag"));
        assert_eq!(
            pairs,
            vec![
                ("since".to_string(), "a b+c".to_string()),
                ("limit".to_string(), "5".to_string()),
                ("limit".to_string(), "9".to_string()),
                ("flag".to_string(), String::new()),
            ]
        );
        assert_eq!(first_param(&pairs, "limit"), Some("5"));
        assert_eq!(first_param(&pairs, "since"), Some("a b+c"));
        assert_eq!(first_param(&pairs, "missing"), None);
        assert!(parse_query(None).is_empty());
    }

    #[test]
    fn query_decoding_never_panics_on_bad_input() {
        assert_eq!(
            parse_query(Some("a=%zz&b=%E4%BD")),
            vec![
                ("a".to_string(), "%zz".to_string()),
                ("b".to_string(), "\u{fffd}".to_string()),
            ]
        );
    }
}
