//! Python-semantics helpers shared by the route handlers.
//!
//! The upstream handlers lean on Python's truthiness, `str()`/`repr()` and
//! `int()`/`float()` coercions. Keeping those rules in one place makes the
//! observable messages (error text, `invalid tiers: ...`) match the Python
//! source and keeps secret values out of them.
//!
//! Trace: SRV-05/SRV-07. Parity: `framework/server/routes_config.py`,
//! `routes_credentials.py`, `routes_models.py`, `routes_maintenance.py`,
//! `routes_sentinel.py`, `routes_logs.py`.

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

/// Python `repr(value)` for the JSON values the routes format into messages.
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
            // Python dict repr keeps insertion order; our maps preserve it.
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

/// `str(value or "")`, stripped.
pub fn trimmed_str(value: Option<&Value>) -> String {
    value.map(py_str).unwrap_or_default().trim().to_string()
}

/// `str(value)` for a present value, `""` for a missing one.
pub fn str_or_empty(value: Option<&Value>) -> String {
    value
        .filter(|value| truthy(value))
        .map(py_str)
        .unwrap_or_default()
}

/// `int(value)` with Python's coercions; `None` when Python raises.
pub fn python_int(value: &Value) -> Option<i64> {
    hive_ratelimit::coerce_int(value)
}

/// `float(value)` with Python's coercions; `None` when Python raises.
pub fn python_float(value: &Value) -> Option<f64> {
    match value {
        Value::Bool(flag) => Some(if *flag { 1.0 } else { 0.0 }),
        Value::Number(number) => number.as_f64(),
        Value::String(text) => text.trim().parse::<f64>().ok(),
        _ => None,
    }
}

/// The `llm` section as an object, or an empty map when absent.
pub fn section_object(config: &Map<String, Value>, name: &str) -> Map<String, Value> {
    match config.get(name) {
        Some(Value::Object(map)) => map.clone(),
        _ => Map::new(),
    }
}

/// A JSON object value for a key that is expected to be an object.
pub fn object_or_empty(value: Option<&Value>) -> Map<String, Value> {
    match value {
        Some(Value::Object(map)) => map.clone(),
        _ => Map::new(),
    }
}

/// Redact a secret from a message before it can reach a client or a log.
pub fn redact(message: &str, secret: &str) -> String {
    if secret.is_empty() {
        return message.to_string();
    }
    message.replace(secret, "[redacted]")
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
        assert_eq!(py_str(&json!(null)), "None");
    }

    #[test]
    fn coercions_match_python() {
        assert_eq!(python_int(&json!(5.9)), Some(5));
        assert_eq!(python_int(&json!("12")), Some(12));
        assert_eq!(python_int(&json!("x")), None);
        assert_eq!(python_float(&json!(true)), Some(1.0));
        assert_eq!(python_float(&json!("1.5")), Some(1.5));
        assert_eq!(python_float(&json!("nope")), None);
    }

    #[test]
    fn redaction_removes_secret() {
        assert_eq!(redact("bot123: failed", "bot123"), "[redacted]: failed");
        assert_eq!(redact("nothing", ""), "nothing");
    }
}
