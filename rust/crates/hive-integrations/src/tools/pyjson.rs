//! Python-compatible JSON text for the content-block tools.
//!
//! Trace: TOOL-03/TOOL-06. Upstream: `json.dumps(...)` inside
//! `attach_file_tool.py` and `image_gen_tool.py` (default separators and
//! `ensure_ascii=True`). `serde_json::to_string` differs in two observable
//! ways: it uses `,`/`:` without spaces and leaves non-ASCII characters raw.
//! The `TextContent.text` payloads are compared as text, so this helper keeps
//! `json.dumps`'s default spelling (R-015).

use serde_json::Value;

/// `json.dumps(value)` with Python's default separators and `ensure_ascii`.
pub fn dumps(value: &Value) -> String {
    let mut out = String::new();
    write(value, &mut out);
    out
}

fn write(value: &Value, out: &mut String) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(true) => out.push_str("true"),
        Value::Bool(false) => out.push_str("false"),
        Value::Number(number) => out.push_str(&number.to_string()),
        Value::String(text) => out.push_str(&quote_ascii(text)),
        Value::Array(items) => {
            if items.is_empty() {
                out.push_str("[]");
                return;
            }
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push_str(", ");
                }
                write(item, out);
            }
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
                    out.push_str(", ");
                }
                out.push_str(&quote_ascii(key));
                out.push_str(": ");
                write(item, out);
            }
            out.push('}');
        }
    }
}

/// Python `json.dumps` string escaping with `ensure_ascii=True`.
fn quote_ascii(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for character in text.chars() {
        match character {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            character if (character as u32) < 0x20 => {
                push_unicode_escape(&mut out, character as u32);
            }
            character if (character as u32) < 0x7f => out.push(character),
            character => push_unicode_escape(&mut out, character as u32),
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn matches_python_default_spelling() {
        assert_eq!(
            dumps(&json!({"a": 1, "b": ["x", true]})),
            r#"{"a": 1, "b": ["x", true]}"#
        );
        assert_eq!(dumps(&json!({})), "{}");
        assert_eq!(dumps(&json!([])), "[]");
    }

    #[test]
    fn escapes_non_ascii_like_ensure_ascii() {
        let quote = '"';
        let backslash = '\\';
        assert_eq!(
            dumps(&json!("hé😀")),
            format!("{quote}h{backslash}u00e9{backslash}ud83d{backslash}ude00{quote}")
        );
    }
}
