//! Python-compatible JSON rendering.
//!
//! Trace: DATA-03. Upstream writes two distinct formats and both are part of
//! the on-disk contract (ADR-004):
//!
//! * Pydantic `model_dump_json(indent=2)` — two-space indentation, raw UTF-8,
//!   **no** trailing newline. `serde_json::to_vec_pretty` reproduces it.
//! * `json.dump(obj, f)` — default separators (`, ` / `: `), `ensure_ascii=True`
//!   and **no** trailing newline. Serde has no such formatter, so
//!   [`python_json_dumps`] implements Python's encoder (including `\uXXXX`
//!   escapes and surrogate pairs).

use std::path::Path;

use serde::Serialize;
use serde_json::{Map, Value};

use crate::error::StorageResult;

/// Serialize with Pydantic `model_dump_json(indent=2)` formatting.
pub fn to_pydantic_json<T: Serialize>(value: &T) -> serde_json::Result<Vec<u8>> {
    serde_json::to_vec_pretty(value)
}

/// Serialize with Python `json.dump(value, file)` formatting.
pub fn to_python_json<T: Serialize>(value: &T) -> serde_json::Result<Vec<u8>> {
    let value = serde_json::to_value(value)?;
    Ok(python_json_dumps(&value).into_bytes())
}

/// Render a JSON value exactly as Python's default `json.dumps` does.
pub fn python_json_dumps(value: &Value) -> String {
    let mut out = String::new();
    write_value(&mut out, value);
    out
}

/// Render a JSON value exactly as Python's `json.dumps(value, indent=2)` does
/// (including `ensure_ascii=True`).
pub fn python_json_dumps_indent(value: &Value, indent: usize) -> String {
    let mut out = String::new();
    write_value_pretty(&mut out, value, 0, indent);
    out
}

fn write_value_pretty(out: &mut String, value: &Value, level: usize, indent: usize) {
    match value {
        Value::Array(items) if !items.is_empty() => {
            out.push_str("[\n");
            for (index, item) in items.iter().enumerate() {
                push_indent(out, level + indent);
                write_value_pretty(out, item, level + indent, indent);
                if index + 1 < items.len() {
                    out.push(',');
                }
                out.push('\n');
            }
            push_indent(out, level);
            out.push(']');
        }
        Value::Object(map) if !map.is_empty() => {
            out.push_str("{\n");
            for (index, (key, item)) in map.iter().enumerate() {
                push_indent(out, level + indent);
                out.push_str(&escape_python_string(key));
                out.push_str(": ");
                write_value_pretty(out, item, level + indent, indent);
                if index + 1 < map.len() {
                    out.push(',');
                }
                out.push('\n');
            }
            push_indent(out, level);
            out.push('}');
        }
        other => write_value(out, other),
    }
}

fn push_indent(out: &mut String, level: usize) {
    for _ in 0..level {
        out.push(' ');
    }
}

fn write_value(out: &mut String, value: &Value) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(true) => out.push_str("true"),
        Value::Bool(false) => out.push_str("false"),
        Value::Number(number) => out.push_str(&render_number(number)),
        Value::String(text) => out.push_str(&escape_python_string(text)),
        Value::Array(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push_str(", ");
                }
                write_value(out, item);
            }
            out.push(']');
        }
        Value::Object(map) => {
            out.push('{');
            for (index, (key, item)) in map.iter().enumerate() {
                if index > 0 {
                    out.push_str(", ");
                }
                out.push_str(&escape_python_string(key));
                out.push_str(": ");
                write_value(out, item);
            }
            out.push('}');
        }
    }
}

fn render_number(number: &serde_json::Number) -> String {
    if let Some(int) = number.as_i64() {
        return int.to_string();
    }
    if let Some(uint) = number.as_u64() {
        return uint.to_string();
    }
    number
        .as_f64()
        .map(python_float_repr)
        .unwrap_or_else(|| number.to_string())
}

/// Python's `repr(float)`: shortest round-trip, `.0` for integral values and a
/// signed, at-least-two-digit exponent.
pub fn python_float_repr(value: f64) -> String {
    if value.is_nan() {
        return "NaN".to_string();
    }
    if value.is_infinite() {
        return if value.is_sign_negative() {
            "-Infinity".to_string()
        } else {
            "Infinity".to_string()
        };
    }
    let debug = format!("{value:?}");
    if let Some((mantissa, exponent)) = debug.split_once(['e', 'E']) {
        let exp: i32 = exponent.parse().unwrap_or(0);
        let sign = if exp < 0 { '-' } else { '+' };
        return format!("{mantissa}e{sign}{:02}", exp.abs());
    }
    if debug.contains('.') {
        debug
    } else {
        format!("{debug}.0")
    }
}

/// Python `json.encoder.py_encode_basestring_ascii` (the default
/// `ensure_ascii=True` string encoder).
pub fn escape_python_string(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            ch if (ch as u32) < 0x20 || (ch as u32) >= 0x7f => {
                push_unicode_escape(&mut out, ch as u32);
            }
            ch => out.push(ch),
        }
    }
    out.push('"');
    out
}

fn push_unicode_escape(out: &mut String, code: u32) {
    if code <= 0xffff {
        out.push_str(&format!("\\u{code:04x}"));
        return;
    }
    let code = code - 0x1_0000;
    let high = 0xd800 + (code >> 10);
    let low = 0xdc00 + (code & 0x3ff);
    out.push_str(&format!("\\u{high:04x}\\u{low:04x}"));
}

/// Atomically write a Pydantic-format document (`0600`).
pub fn write_pydantic_json<T: Serialize>(path: &Path, value: &T) -> StorageResult<()> {
    let data = to_pydantic_json(value)?;
    hive_foundation::atomicfs::write_file(path, &data, Some(0o600))?;
    Ok(())
}

/// Atomically write a `json.dump`-format document (`0600`).
pub fn write_python_json<T: Serialize>(path: &Path, value: &T) -> StorageResult<()> {
    let data = to_python_json(value)?;
    hive_foundation::atomicfs::write_file(path, &data, Some(0o600))?;
    Ok(())
}

/// Read a JSON document, returning `None` when the file is absent.
pub fn read_json_value(path: &Path) -> StorageResult<Option<Value>> {
    if !path.exists() {
        return Ok(None);
    }
    let data = std::fs::read(path)?;
    Ok(Some(serde_json::from_slice(&data)?))
}

/// Read a JSON object, returning `None` when the file is absent or not an
/// object (Go's `json.Unmarshal` into a map behaves the same way).
pub fn read_json_map(path: &Path) -> StorageResult<Option<Map<String, Value>>> {
    match read_json_value(path)? {
        Some(Value::Object(map)) => Ok(Some(map)),
        _ => Ok(None),
    }
}

/// A mutable ordered JSON object, matching Python's insertion-ordered dict.
pub type JsonMap = Map<String, Value>;

#[cfg(test)]
mod tests {
    // Parity: framework/utils/io.py::atomic_write, Pydantic model_dump_json(indent=2)
    use super::*;
    use serde_json::json;

    #[test]
    fn pydantic_format_matches_upstream_shape() {
        let value = json!({"a": "你好", "b": [1, 2], "c": {}});
        let text = String::from_utf8(to_pydantic_json(&value).unwrap()).unwrap();
        assert_eq!(
            text,
            "{\n  \"a\": \"你好\",\n  \"b\": [\n    1,\n    2\n  ],\n  \"c\": {}\n}"
        );
        assert!(!text.ends_with('\n'));
    }

    #[test]
    fn python_dump_format_matches_upstream_shape() {
        let value = json!({"a": "你好", "b": [1, 2], "c": {}});
        assert_eq!(
            python_json_dumps(&value),
            "{\"a\": \"\\u4f60\\u597d\", \"b\": [1, 2], \"c\": {}}"
        );
    }

    #[test]
    fn python_indented_dump_matches_upstream_shape() {
        let value = json!({"a": "你好", "b": [1, 2], "c": {}, "d": []});
        assert_eq!(
            python_json_dumps_indent(&value, 2),
            "{\n  \"a\": \"\\u4f60\\u597d\",\n  \"b\": [\n    1,\n    2\n  ],\n  \"c\": {},\n  \"d\": []\n}"
        );
    }

    #[test]
    fn python_string_escapes_control_and_non_ascii() {
        assert_eq!(
            escape_python_string("\x1f\x7f\u{80}你"),
            "\"\\u001f\\u007f\\u0080\\u4f60\""
        );
        assert_eq!(escape_python_string("😀"), "\"\\ud83d\\ude00\"");
        assert_eq!(escape_python_string("a\n\t\\\""), "\"a\\n\\t\\\\\\\"\"");
    }

    #[test]
    fn python_float_repr_matches_python() {
        assert_eq!(python_float_repr(1.0), "1.0");
        assert_eq!(python_float_repr(0.5), "0.5");
        assert_eq!(python_float_repr(1e15), "1000000000000000.0");
        assert_eq!(python_float_repr(1e16), "1e+16");
        assert_eq!(python_float_repr(1e-5), "1e-05");
        assert_eq!(python_float_repr(1e-7), "1e-07");
        assert_eq!(python_float_repr(1.5e300), "1.5e+300");
        assert_eq!(python_float_repr(-0.0), "-0.0");
        assert_eq!(python_float_repr(f64::NAN), "NaN");
        assert_eq!(python_float_repr(f64::INFINITY), "Infinity");
    }

    #[test]
    fn python_number_rendering_distinguishes_integers_and_floats() {
        assert_eq!(python_json_dumps(&json!(42)), "42");
        assert_eq!(python_json_dumps(&json!(42.0)), "42.0");
        assert_eq!(python_json_dumps(&json!(-7)), "-7");
    }
}
