//! Small Python-semantics helpers for JSON values read back from the bridge.
//!
//! Python's dynamic truthiness/int/len rules are observable at the route
//! boundary, so they are mirrored explicitly instead of relying on Rust types
//! (ADR-003). Reference: `go_hive/go-hive/internal/server/routeutil/routeutil.go`.

use serde_json::Value;

/// Python truthiness over a decoded JSON value.
pub(crate) fn py_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::String(text) => !text.is_empty(),
        Value::Number(number) => number.as_f64().is_some_and(|float| float != 0.0),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
    }
}

/// Python `isinstance(value, int)` over a decoded JSON value.
///
/// Python's `bool` is a subclass of `int`, so `true` counts as `1`.
pub(crate) fn py_int_value(value: &Value) -> Option<i64> {
    match value {
        Value::Bool(flag) => Some(i64::from(*flag)),
        Value::Number(number) => number.as_i64().or_else(|| {
            let float = number.as_f64()?;
            if float.fract() == 0.0 && float >= i64::MIN as f64 && float <= i64::MAX as f64 {
                Some(float as i64)
            } else {
                None
            }
        }),
        _ => None,
    }
}

/// Python `float(value)` for the values bridge payloads carry.
pub(crate) fn py_float(value: &Value) -> Option<f64> {
    match value {
        Value::Number(number) => number.as_f64(),
        Value::Bool(flag) => Some(if *flag { 1.0 } else { 0.0 }),
        Value::String(text) => text.trim().parse::<f64>().ok(),
        _ => None,
    }
}

/// Python `len(value)` for strings (characters), arrays and objects.
pub(crate) fn py_len(value: &Value) -> Option<usize> {
    match value {
        Value::String(text) => Some(text.chars().count()),
        Value::Array(items) => Some(items.len()),
        Value::Object(map) => Some(map.len()),
        _ => None,
    }
}

/// Python `str.title()`: upper-case the first cased character of each word and
/// lower-case the rest, where a non-cased character ends the word.
pub(crate) fn python_title(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut previous_is_cased = false;
    for ch in text.chars() {
        let cased = ch.is_uppercase() || ch.is_lowercase() || ch.is_alphabetic();
        if cased {
            if previous_is_cased {
                out.extend(ch.to_lowercase());
            } else {
                out.extend(ch.to_uppercase());
            }
            previous_is_cased = true;
        } else {
            out.push(ch);
            previous_is_cased = false;
        }
    }
    out
}

/// Python's `set.add` key for the scalar JSON values a run record can carry.
/// Returns `None` for unhashable values (list/object), which abort the file.
pub(crate) fn py_set_key(value: &Value) -> Option<String> {
    match value {
        Value::Null => Some("none".to_string()),
        Value::String(text) => Some(format!("s:{text}")),
        Value::Bool(flag) => Some(if *flag { "n:1" } else { "n:0" }.to_string()),
        Value::Number(number) => number.as_f64().map(|float| format!("n:{float}")),
        Value::Array(_) | Value::Object(_) => None,
    }
}

/// Python `str.strip()` including the 0x1c–0x1f control separators.
pub(crate) fn py_strip(text: &str) -> &str {
    text.trim_matches(|ch: char| ch.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&ch))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn truthiness_matches_python() {
        assert!(!py_truthy(&json!(null)));
        assert!(!py_truthy(&json!(false)));
        assert!(!py_truthy(&json!(0)));
        assert!(!py_truthy(&json!("")));
        assert!(!py_truthy(&json!([])));
        assert!(!py_truthy(&json!({})));
        assert!(py_truthy(&json!(1)));
        assert!(py_truthy(&json!("x")));
        assert!(py_truthy(&json!([0])));
    }

    #[test]
    fn bool_is_an_int() {
        assert_eq!(py_int_value(&json!(true)), Some(1));
        assert_eq!(py_int_value(&json!(7)), Some(7));
        assert_eq!(py_int_value(&json!(7.0)), Some(7));
        assert_eq!(py_int_value(&json!(7.5)), None);
        assert_eq!(py_int_value(&json!("7")), None);
    }

    #[test]
    fn title_cases_words() {
        assert_eq!(python_title("my agent"), "My Agent");
        assert_eq!(python_title("my-agent-2x"), "My-Agent-2X");
    }

    #[test]
    fn set_keys_distinguish_strings_from_numbers() {
        assert_ne!(py_set_key(&json!("1")), py_set_key(&json!(1)));
        assert_eq!(py_set_key(&json!(1.0)), py_set_key(&json!(1)));
        assert_eq!(py_set_key(&json!(["x"])), None);
    }

    #[test]
    fn len_counts_string_characters() {
        assert_eq!(py_len(&json!("héllo")), Some(5));
        assert_eq!(py_len(&json!([1, 2])), Some(2));
        assert_eq!(py_len(&json!(3)), None);
    }
}
