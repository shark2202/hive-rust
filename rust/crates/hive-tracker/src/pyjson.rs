//! Python-compatible JSON rendering helpers.
//!
//! Trace: DATA-05. Upstream writes JSON in three shapes:
//!
//! * `json.dumps(value)` / `json.dumps(value, ensure_ascii=False)` — default
//!   separators `", "` / `": "` (tracker registry columns, upsert values,
//!   runtime-log JSONL lines with `ensure_ascii=True`).
//! * `json.dumps(value, indent=2, ensure_ascii=False)` — run ledgers, worker
//!   configs and runtime-log summaries.
//! * `json.dumps(value, sort_keys=True, ensure_ascii=False)` — the content
//!   hashes in [`crate::llm_debug`].
//!
//! `serde_json` alone emits compact separators, so the helpers here reproduce
//! Python's observable bytes (R-015).

use serde_json::{Map, Value};

/// `json.dumps(value, ensure_ascii=...)` with Python's default separators.
pub fn dumps(value: &Value, ensure_ascii: bool) -> String {
    let mut out = String::new();
    write_value(&mut out, value, ensure_ascii, true, false);
    out
}

/// `json.dumps(value, sort_keys=True, ensure_ascii=...)`, default separators.
pub fn dumps_sorted(value: &Value, ensure_ascii: bool) -> String {
    let mut out = String::new();
    write_value(&mut out, value, ensure_ascii, true, true);
    out
}

/// `json.dumps(value, indent=2, ensure_ascii=False)` (no trailing newline).
///
/// `serde_json`'s pretty printer matches Python's two-space layout, keeps
/// non-ASCII characters raw and emits `": "` after keys.
pub fn pretty(value: &Value) -> String {
    // INFALLIBLE: serializing an in-memory `Value` cannot fail.
    serde_json::to_string_pretty(value).unwrap_or_default()
}

/// `json.dumps(list_of_strings)` with Python's default separators.
pub fn string_array(items: &[String]) -> String {
    let value = Value::Array(items.iter().cloned().map(Value::String).collect());
    dumps(&value, false)
}

/// Python `repr()` of a `str` (single quotes, backslash and quote escaped).
pub fn repr_string(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('\'');
    for ch in text.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\'' => out.push_str("\\'"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            other => out.push(other),
        }
    }
    out.push('\'');
    out
}

/// Python `repr()` of a list of strings, e.g. `['a', 'b']`.
pub fn repr_string_list(items: &[String]) -> String {
    let body = items
        .iter()
        .map(|item| repr_string(item))
        .collect::<Vec<_>>()
        .join(", ");
    format!("[{body}]")
}

fn write_value(out: &mut String, value: &Value, ensure_ascii: bool, spaced: bool, sort_keys: bool) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(true) => out.push_str("true"),
        Value::Bool(false) => out.push_str("false"),
        Value::Number(number) => out.push_str(&number.to_string()),
        Value::String(text) => write_string(out, text, ensure_ascii),
        Value::Array(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                    if spaced {
                        out.push(' ');
                    }
                }
                write_value(out, item, ensure_ascii, spaced, sort_keys);
            }
            out.push(']');
        }
        Value::Object(map) => write_object(out, map, ensure_ascii, spaced, sort_keys),
    }
}

fn write_object(
    out: &mut String,
    map: &Map<String, Value>,
    ensure_ascii: bool,
    spaced: bool,
    sort_keys: bool,
) {
    let separator = if spaced { ": " } else { ":" };
    let item_separator = if spaced { ", " } else { "," };
    out.push('{');
    let mut first = true;
    let write_entry = |out: &mut String, first: &mut bool, key: &str, value: &Value| {
        if !*first {
            out.push_str(item_separator);
        }
        *first = false;
        write_string(out, key, ensure_ascii);
        out.push_str(separator);
        write_value(out, value, ensure_ascii, spaced, sort_keys);
    };
    if sort_keys {
        let mut keys: Vec<&String> = map.keys().collect();
        keys.sort();
        for key in keys {
            if let Some(value) = map.get(key) {
                write_entry(out, &mut first, key, value);
            }
        }
    } else {
        for (key, value) in map {
            write_entry(out, &mut first, key, value);
        }
    }
    out.push('}');
}

fn write_string(out: &mut String, text: &str, ensure_ascii: bool) {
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
            ch if (ch as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", ch as u32)),
            ch if ensure_ascii && !ch.is_ascii() => write_unicode_escape(out, ch),
            ch => out.push(ch),
        }
    }
    out.push('"');
}

fn write_unicode_escape(out: &mut String, ch: char) {
    let code = ch as u32;
    if code <= 0xffff {
        out.push_str(&format!("\\u{code:04x}"));
        return;
    }
    let adjusted = code - 0x1_0000;
    let high = 0xd800 + (adjusted >> 10);
    let low = 0xdc00 + (adjusted & 0x3ff);
    out.push_str(&format!("\\u{high:04x}\\u{low:04x}"));
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // Parity: Python json.dumps default separators (R-015).
    #[test]
    fn default_separators_match_python() {
        let value = json!({"id": 1, "name": "Ada", "tags": ["x", "y"]});
        assert_eq!(
            dumps(&value, false),
            r#"{"id": 1, "name": "Ada", "tags": ["x", "y"]}"#
        );
        assert_eq!(
            string_array(&["title".into(), "owner".into()]),
            r#"["title", "owner"]"#
        );
    }

    // Parity: Python json.dumps(ensure_ascii=True) escaping.
    // The expected escapes are concatenated from parts (`"\\"` + "u00e9") so
    // an editor/tool cannot decode the `\u` sequence into the raw character.
    #[test]
    fn ensure_ascii_escapes_non_ascii_and_lone_surrogates_pairs() {
        assert_eq!(
            dumps(&json!("héllo"), true),
            concat!("\"h", "\\", "u00e9llo\"")
        );
        assert_eq!(dumps(&json!("héllo"), false), "\"héllo\"");
        assert_eq!(
            dumps(&json!("😀"), true),
            concat!("\"", "\\", "ud83d", "\\", "ude00", "\"")
        );
    }

    // Parity: Python json.dumps(sort_keys=True).
    #[test]
    fn sorted_keys_are_recursive_and_spaced() {
        let value = json!({"b": 1, "a": {"d": 2, "c": 3}});
        assert_eq!(
            dumps_sorted(&value, false),
            r#"{"a": {"c": 3, "d": 2}, "b": 1}"#
        );
    }

    // Parity: Python repr() of str/list.
    #[test]
    fn repr_matches_python_shape() {
        assert_eq!(repr_string("O'Brien"), r#"'O\'Brien'"#);
        assert_eq!(
            repr_string_list(&["id".into(), "a'c".into()]),
            r#"['id', 'a\'c']"#
        );
    }

    // Parity: Python json.dumps(indent=2).
    #[test]
    fn pretty_keeps_two_space_indent_without_trailing_newline() {
        let rendered = pretty(&json!({"a": 1, "b": [true]}));
        assert_eq!(rendered, "{\n  \"a\": 1,\n  \"b\": [\n    true\n  ]\n}");
    }
}
