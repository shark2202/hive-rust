//! Python-compatible JSON text and `repr`/`str`/`int` coercions.
//!
//! Trace: TOOL-07 (GAP-05). Upstream: `json.dump` in `rotation.py` (default
//! separators, no indent) and `threads.py` (`indent=2`), plus the dynamic
//! coercions in `registry.SenderConfig.from_dict` and the `f"{data}"` /
//! `!r` error fragments in `providers.py` / `setup.py`.
//!
//! `serde_json` differs from Python in three observable ways this module fixes:
//!
//! - `json.dumps` defaults to `ensure_ascii=True`, so non-ASCII strings are
//!   written as `\uXXXX` (including surrogate pairs);
//! - the default separators are `", "` / `": "` rather than `","` / `":"`;
//! - `json.dumps(..., indent=2)` uses a bare comma before the newline and an
//!   empty container stays on one line (`{}` / `[]`).
//!
//! `repr` is only used inside error strings (`Mailjet did not accept the
//! message: {data}`, `f"Invalid from_email: {from_email!r}"`).

use serde_json::{Map, Value};

/// `json.dumps(value)` (compact separators, ASCII-only output).
pub fn dumps(value: &Value, indent: Option<usize>) -> String {
    let mut out = String::new();
    write_dumps(value, indent, 0, &mut out);
    out
}

fn write_dumps(value: &Value, indent: Option<usize>, level: usize, out: &mut String) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(true) => out.push_str("true"),
        Value::Bool(false) => out.push_str("false"),
        Value::Number(number) => out.push_str(&number_text(number)),
        Value::String(text) => out.push_str(&quote_ascii(text)),
        Value::Array(items) => {
            if items.is_empty() {
                out.push_str("[]");
                return;
            }
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                begin_item(indent, level + 1, index > 0, out);
                write_dumps(item, indent, level + 1, out);
            }
            end_container(indent, level, out);
            out.push(']');
        }
        Value::Object(map) => {
            if map.is_empty() {
                out.push_str("{}");
                return;
            }
            out.push('{');
            for (index, (key, item)) in map.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                begin_item(indent, level + 1, index > 0, out);
                out.push_str(&quote_ascii(key));
                out.push_str(": ");
                write_dumps(item, indent, level + 1, out);
            }
            end_container(indent, level, out);
            out.push('}');
        }
    }
}

fn begin_item(indent: Option<usize>, level: usize, after_comma: bool, out: &mut String) {
    match indent {
        Some(width) => {
            out.push('\n');
            push_spaces(out, width.saturating_mul(level));
        }
        None => {
            if after_comma {
                out.push(' ');
            }
        }
    }
}

fn end_container(indent: Option<usize>, level: usize, out: &mut String) {
    if let Some(width) = indent {
        out.push('\n');
        push_spaces(out, width.saturating_mul(level));
    }
}

fn push_spaces(out: &mut String, count: usize) {
    out.extend(std::iter::repeat_n(' ', count));
}

fn number_text(number: &serde_json::Number) -> String {
    // serde_json preserves the original integer/float spelling for values built
    // with `from`, and Python's ints are exact; floats only appear in
    // caller-supplied values, where `Value::to_string` already matches Python's
    // shortest round-trip representation for ordinary magnitudes.
    number.to_string()
}

/// Python `json.dumps` string escaping with `ensure_ascii=True`.
fn quote_ascii(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            ch if (ch as u32) < 0x20 => push_unicode_escape(&mut out, ch as u32),
            ch if (ch as u32) < 0x7f => out.push(ch),
            ch => push_unicode_escape(&mut out, ch as u32),
        }
    }
    out.push('"');
    out
}

fn push_unicode_escape(out: &mut String, code: u32) {
    if code <= 0xffff {
        out.push_str(&format!("\\u{code:04x}"));
    } else {
        let value = code - 0x1_0000;
        let high = 0xd800 + (value >> 10);
        let low = 0xdc00 + (value & 0x3ff);
        out.push_str(&format!("\\u{high:04x}\\u{low:04x}"));
    }
}

/// Python `repr(value)` for the JSON-shaped values the senders package uses.
pub fn repr(value: &Value) -> String {
    match value {
        Value::Null => "None".to_string(),
        Value::Bool(true) => "True".to_string(),
        Value::Bool(false) => "False".to_string(),
        Value::Number(number) => number_text(number),
        Value::String(text) => repr_string(text),
        Value::Array(items) => {
            let parts: Vec<String> = items.iter().map(repr).collect();
            format!("[{}]", parts.join(", "))
        }
        Value::Object(map) => {
            let parts: Vec<String> = map
                .iter()
                .map(|(key, item)| format!("{}: {}", repr_string(key), repr(item)))
                .collect();
            format!("{{{}}}", parts.join(", "))
        }
    }
}

/// Python `repr(str)`: single quotes unless the string contains a single quote
/// but no double quote.
fn repr_string(text: &str) -> String {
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
            ch if ch == quote => {
                out.push('\\');
                out.push(ch);
            }
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            ch if (ch as u32) < 0x20 || ch as u32 == 0x7f => {
                out.push_str(&format!("\\x{:02x}", ch as u32));
            }
            ch => out.push(ch),
        }
    }
    out.push(quote);
    out
}

/// Python `str(value)` for the values that reach the sender code.
pub fn py_str(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => repr(other),
    }
}

/// `Value::String(str(value))`, used where upstream wraps a field in `str()`.
pub fn py_string_value(value: &Value) -> Value {
    Value::String(py_str(value))
}

/// Python truthiness.
pub fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().is_some_and(|number| number != 0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
    }
}

/// Python `int(value)`, returning `None` where Python would raise.
pub fn int_of(value: &Value) -> Option<i64> {
    match value {
        Value::Null => None,
        Value::Bool(true) => Some(1),
        Value::Bool(false) => Some(0),
        Value::Number(number) => {
            if let Some(integer) = number.as_i64() {
                Some(integer)
            } else if let Some(unsigned) = number.as_u64() {
                i64::try_from(unsigned).ok()
            } else {
                let float = number.as_f64()?;
                if float.is_finite() {
                    // Python int(float) truncates toward zero; `as i64` does the
                    // same and saturates instead of overflowing.
                    Some(float as i64)
                } else {
                    None
                }
            }
        }
        Value::String(text) => text.trim().parse::<i64>().ok(),
        Value::Array(_) | Value::Object(_) => None,
    }
}

/// Read a JSON object field with Python `dict.get`.
pub fn get<'a>(map: &'a Map<String, Value>, key: &str) -> Option<&'a Value> {
    map.get(key)
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::{dumps, int_of, py_str, repr, truthy};

    #[test]
    fn dumps_matches_python_compact_and_pretty_layout() {
        let value = json!({"date": "2026-11-30", "usage": {"a": 2}});
        assert_eq!(
            dumps(&value, None),
            r#"{"date": "2026-11-30", "usage": {"a": 2}}"#
        );
        let pretty = dumps(&value, Some(2));
        assert_eq!(
            pretty,
            "{\n  \"date\": \"2026-11-30\",\n  \"usage\": {\n    \"a\": 2\n  }\n}"
        );
        assert_eq!(dumps(&json!([]), Some(2)), "[]");
        assert_eq!(dumps(&json!({}), Some(2)), "{}");
    }

    #[test]
    fn dumps_escapes_non_ascii_like_ensure_ascii() {
        let backslash = '\\';
        assert_eq!(
            dumps(&json!({"subject": "你好 😀"}), None),
            format!(
                r#"{{"subject": "{b}u4f60{b}u597d {b}ud83d{b}ude00"}}"#,
                b = backslash
            )
        );
        assert_eq!(
            dumps(&Value::String("line\nbreak".into()), None),
            "\"line\\nbreak\""
        );
    }

    #[test]
    fn repr_and_str_match_python_forms() {
        assert_eq!(
            repr(&json!({"Messages": [], "ok": false})),
            "{'Messages': [], 'ok': False}"
        );
        assert_eq!(py_str(&Value::Null), "None");
        assert_eq!(py_str(&json!(3)), "3");
        assert_eq!(repr(&Value::String("it's".into())), "\"it's\"");
        assert_eq!(repr(&Value::String("a'b\"c".into())), "'a\\'b\"c'");
    }

    #[test]
    fn int_and_truthiness_follow_python() {
        assert_eq!(int_of(&json!(" 42 ")), Some(42));
        assert_eq!(int_of(&json!(3.9)), Some(3));
        assert_eq!(int_of(&json!(-3.9)), Some(-3));
        assert_eq!(int_of(&json!("3.5")), None);
        assert_eq!(int_of(&Value::Null), None);
        assert!(!truthy(&json!(0)));
        assert!(!truthy(&json!("")));
        assert!(truthy(&json!("0")));
        assert!(truthy(&json!([0])));
    }
}
