//! Argument extraction helpers for the builtin tools.
//!
//! Trace: RT-07. Parity: `go_hive/internal/tools/builtin/args.go`. JSON
//! numbers arrive as `serde_json::Number`; direct Rust callers may use `i64`,
//! `u64` or `f64`. Strings are only coerced where an integer/number is
//! declared (the registry's coercer handles schema-driven conversion; these
//! helpers are the final read).

use serde_json::{Map, Value};

/// A present, non-null string argument.
pub fn string_arg<'a>(input: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    input.get(key).and_then(Value::as_str)
}

/// A finite numeric argument, accepting numbers and numeric strings.
pub fn number_arg(input: &Map<String, Value>, key: &str) -> Option<f64> {
    match input.get(key)? {
        Value::Number(number) => number.as_f64(),
        Value::String(text) => {
            let parsed: f64 = text.trim().parse().ok()?;
            if parsed.is_finite() {
                Some(parsed)
            } else {
                None
            }
        }
        _ => None,
    }
}

/// An integer argument, truncating a finite float representation.
pub fn int_arg(input: &Map<String, Value>, key: &str) -> Option<i64> {
    let value = number_arg(input, key)?;
    if value.is_finite() {
        Some(value as i64)
    } else {
        None
    }
}

/// An integer-valued `serde_json` value (used by the coerce/search helpers).
pub fn value_as_i64(value: &Value) -> Option<i64> {
    match value {
        Value::Number(number) => number
            .as_i64()
            .or_else(|| number.as_u64().and_then(|n| i64::try_from(n).ok()))
            .or_else(|| number.as_f64().map(|n| n as i64)),
        Value::String(text) => text.trim().parse::<f64>().ok().map(|n| n as i64),
        _ => None,
    }
}

/// A boolean argument with a fallback for missing or unparseable values.
pub fn bool_arg_or(input: &Map<String, Value>, key: &str, fallback: bool) -> bool {
    match input.get(key) {
        None | Some(Value::Null) => fallback,
        Some(Value::Bool(value)) => *value,
        Some(Value::Number(number)) => number.as_f64().is_some_and(|value| value != 0.0),
        Some(Value::String(text)) => match text.trim().to_ascii_lowercase().as_str() {
            "true" | "1" | "yes" | "on" => true,
            "false" | "0" | "no" | "off" => false,
            _ => fallback,
        },
        _ => fallback,
    }
}

#[cfg(test)]
mod tests {
    // Parity: go_hive/internal/tools/builtin/args.go.
    use super::*;
    use serde_json::json;

    fn map(value: Value) -> Map<String, Value> {
        value.as_object().cloned().expect("object")
    }

    #[test]
    fn string_requires_a_json_string() {
        assert_eq!(string_arg(&map(json!({"p": "x"})), "p"), Some("x"));
        assert_eq!(string_arg(&map(json!({"p": 1})), "p"), None);
        assert_eq!(string_arg(&map(json!({"p": null})), "p"), None);
    }

    #[test]
    fn int_truncates_floats_and_parses_strings() {
        assert_eq!(int_arg(&map(json!({"n": 3.9})), "n"), Some(3));
        assert_eq!(int_arg(&map(json!({"n": "42"})), "n"), Some(42));
        assert_eq!(int_arg(&map(json!({"n": "soon"})), "n"), None);
    }

    #[test]
    fn bool_accepts_json_and_string_spellings() {
        assert!(bool_arg_or(&map(json!({"b": "True"})), "b", false));
        assert!(!bool_arg_or(&map(json!({"b": "false"})), "b", true));
        assert!(bool_arg_or(&map(json!({"b": 1})), "b", false));
        assert!(bool_arg_or(&map(json!({})), "b", true));
        assert!(!bool_arg_or(&map(json!({"b": "nope"})), "b", false));
    }
}
