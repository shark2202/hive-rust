//! JSON repair and text-embedded tool-call extraction.
//!
//! Trace: RT-04. Parity: `framework/llm/litellm.py`
//! (`_close_truncated_json_fragment`, `_repair_truncated_tool_arguments`,
//! `_parse_tool_call_arguments`, `_extract_text_tool_calls`) and Go
//! `internal/llm/{provider,text_tool_calls}.go`.

use std::collections::BTreeMap;
use std::sync::OnceLock;

use regex::Regex;
use serde_json::{Map, Value};

/// One tool call recovered from `<tool_code>` text.
#[derive(Clone, Debug, PartialEq)]
pub struct TextToolCall {
    /// Deterministic `synth_<md5-prefix>` id.
    pub id: String,
    /// Recovered tool name.
    pub name: String,
    /// Compact JSON argument string.
    pub arguments: String,
    /// Parsed argument object (`{}` when the model sent a non-object).
    pub input: Map<String, Value>,
}

/// Close a truncated JSON fragment by balancing quotes and brackets.
///
/// The fragment is right-trimmed, then trailing `,`, `:`, `{`, `[` are
/// removed before the structural scan.
///
/// Parity: `litellm.py::_close_truncated_json_fragment`.
pub fn close_truncated_json_fragment(fragment: &str) -> String {
    let mut normalized = fragment.trim_end().to_string();

    while matches!(
        normalized.chars().last(),
        Some(',') | Some(':') | Some('{') | Some('[')
    ) {
        normalized.pop();
        normalized = normalized.trim_end().to_string();
    }

    let mut stack: Vec<char> = Vec::new();
    let mut in_string = false;
    let mut escaped = false;
    for character in normalized.chars() {
        if in_string {
            if escaped {
                escaped = false;
            } else if character == '\\' {
                escaped = true;
            } else if character == '"' {
                in_string = false;
            }
            continue;
        }
        match character {
            '"' => in_string = true,
            '{' | '[' => stack.push(character),
            '}' => {
                if stack.last() == Some(&'{') {
                    stack.pop();
                }
            }
            ']' if stack.last() == Some(&'[') => {
                stack.pop();
            }
            _ => {}
        }
    }

    if in_string {
        if escaped && normalized.ends_with('\\') {
            normalized.pop();
        }
        normalized.push('"');
    }
    for opener in stack.iter().rev() {
        normalized.push(if *opener == '{' { '}' } else { ']' });
    }
    normalized
}

/// Try to recover a truncated JSON object from tool-call arguments.
///
/// Parity: `litellm.py::_repair_truncated_tool_arguments`.
pub fn repair_truncated_tool_arguments(raw_arguments: &str) -> Option<Map<String, Value>> {
    let stripped = raw_arguments.trim();
    if stripped.is_empty() || !stripped.starts_with('{') {
        return None;
    }

    let boundaries: Vec<usize> = stripped.char_indices().map(|(index, _)| index).collect();
    let char_count = boundaries.len();
    let max_trim = char_count.min(256);

    for trim in 0..=max_trim {
        let keep = char_count - trim;
        let cut = if keep == char_count {
            stripped.len()
        } else {
            boundaries[keep]
        };
        let candidate = stripped[..cut].trim_end();
        if candidate.is_empty() {
            break;
        }
        let candidate = close_truncated_json_fragment(candidate);
        let Ok(parsed) = serde_json::from_str::<Value>(&candidate) else {
            continue;
        };
        if let Value::Object(object) = parsed {
            return Some(object);
        }
    }
    None
}

/// Parse streamed tool arguments, repairing truncation when possible.
///
/// Empty input parses as `{}`; unparseable non-empty input surfaces the
/// upstream error text.
///
/// Parity: `litellm.py::_parse_tool_call_arguments` (and Go
/// `ParseToolCallArguments`).
pub fn parse_tool_call_arguments(
    raw_arguments: &str,
    tool_name: &str,
) -> Result<Map<String, Value>, String> {
    if raw_arguments.is_empty() {
        return Ok(Map::new());
    }
    if let Ok(parsed) = serde_json::from_str::<Value>(raw_arguments)
        && let Value::Object(object) = parsed
    {
        return Ok(object);
    }
    if let Some(repaired) = repair_truncated_tool_arguments(raw_arguments) {
        return Ok(repaired);
    }
    Err(format!(
        "Failed to parse tool call arguments for '{tool_name}' (likely truncated JSON)."
    ))
}

fn text_tool_code_regex() -> &'static Regex {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    PATTERN.get_or_init(|| {
        Regex::new(r"(?s)<tool_code>\s*(.*?)\s*</tool_code>").expect("static tool_code regex")
    })
}

/// Extract tool calls emitted as `<tool_code>{...}</tool_code>` text.
///
/// Returns the recovered calls and the text with every `<tool_code>` block
/// removed (trimmed). When nothing parses, the text is returned unchanged.
///
/// The synthetic id is `synth_` + the first 12 hex chars of
/// `md5("<name>:<python-sorted-json>")`, matching upstream's key derivation.
///
/// Parity: `litellm.py::_extract_text_tool_calls`.
pub fn extract_text_tool_calls(text: &str) -> (Vec<TextToolCall>, String) {
    let pattern = text_tool_code_regex();
    let mut calls = Vec::new();
    for captured in pattern.captures_iter(text) {
        let Some(raw) = captured.get(1) else {
            continue;
        };
        let Ok(payload) = serde_json::from_str::<Value>(raw.as_str()) else {
            continue;
        };
        let Value::Object(object) = payload else {
            continue;
        };
        // serde_json preserves insertion order (workspace `preserve_order`),
        // matching Python's dict order for the event list.
        for (name, arguments) in object {
            let input = match &arguments {
                Value::Object(map) => map.clone(),
                _ => Map::new(),
            };
            let key = format!("{name}:{}", python_json_dumps_sorted(&arguments));
            let digest = md5_hex(key.as_bytes());
            let arguments_string = match &arguments {
                Value::Object(_) => serde_json::to_string(&arguments).unwrap_or_default(),
                _ => String::new(),
            };
            calls.push(TextToolCall {
                id: format!("synth_{}", &digest[..12]),
                name,
                arguments: arguments_string,
                input,
            });
        }
    }
    if calls.is_empty() {
        return (calls, text.to_string());
    }
    let cleaned = pattern.replace_all(text, "").trim().to_string();
    (calls, cleaned)
}

/// Python `json.dumps(value, sort_keys=True)` shape (default separators).
fn python_json_dumps_sorted(value: &Value) -> String {
    match value {
        Value::Null => "null".to_string(),
        Value::Bool(true) => "true".to_string(),
        Value::Bool(false) => "false".to_string(),
        Value::Number(number) => number.to_string(),
        Value::String(text) => serde_json::to_string(text).unwrap_or_default(),
        Value::Array(items) => {
            let rendered: Vec<String> = items.iter().map(python_json_dumps_sorted).collect();
            format!("[{}]", rendered.join(", "))
        }
        Value::Object(object) => {
            let mut sorted: BTreeMap<&String, &Value> = BTreeMap::new();
            for (key, item) in object {
                sorted.insert(key, item);
            }
            let rendered: Vec<String> = sorted
                .into_iter()
                .map(|(key, item)| {
                    let key = serde_json::to_string(key).unwrap_or_default();
                    format!("{key}: {}", python_json_dumps_sorted(item))
                })
                .collect();
            format!("{{{}}}", rendered.join(", "))
        }
    }
}

/// RFC 1321 MD5, hex-encoded.
///
/// Upstream's synthetic tool-call id is an MD5 prefix; implementing it locally
/// keeps the exact id without adding a dependency.
fn md5_hex(input: &[u8]) -> String {
    const SHIFTS: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20, 5,
        9, 14, 20, 5, 9, 14, 20, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 6, 10,
        15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];
    const K: [u32; 64] = [
        0xd76a_a478,
        0xe8c7_b756,
        0x2420_70db,
        0xc1bd_ceee,
        0xf57c_0faf,
        0x4787_c62a,
        0xa830_4613,
        0xfd46_9501,
        0x6980_98d8,
        0x8b44_f7af,
        0xffff_5bb1,
        0x895c_d7be,
        0x6b90_1122,
        0xfd98_7193,
        0xa679_438e,
        0x49b4_0821,
        0xf61e_2562,
        0xc040_b340,
        0x265e_5a51,
        0xe9b6_c7aa,
        0xd62f_105d,
        0x0244_1453,
        0xd8a1_e681,
        0xe7d3_fbc8,
        0x21e1_cde6,
        0xc337_07d6,
        0xf4d5_0d87,
        0x455a_14ed,
        0xa9e3_e905,
        0xfcef_a3f8,
        0x676f_02d9,
        0x8d2a_4c8a,
        0xfffa_3942,
        0x8771_f681,
        0x6d9d_6122,
        0xfde5_380c,
        0xa4be_ea44,
        0x4bde_cfa9,
        0xf6bb_4b60,
        0xbebf_bc70,
        0x289b_7ec6,
        0xeaa1_27fa,
        0xd4ef_3085,
        0x0488_1d05,
        0xd9d4_d039,
        0xe6db_99e5,
        0x1fa2_7cf8,
        0xc4ac_5665,
        0xf429_2244,
        0x432a_ff97,
        0xab94_23a7,
        0xfc93_a039,
        0x655b_59c3,
        0x8f0c_cc92,
        0xffef_f47d,
        0x8584_5dd1,
        0x6fa8_7e4f,
        0xfe2c_e6e0,
        0xa301_4314,
        0x4e08_11a1,
        0xf753_7e82,
        0xbd3a_f235,
        0x2ad7_d2bb,
        0xeb86_d391,
    ];

    let mut state: [u32; 4] = [0x6745_2301, 0xefcd_ab89, 0x98ba_dcfe, 0x1032_5476];
    let bit_len = (input.len() as u64).wrapping_mul(8);

    let mut padded = input.to_vec();
    padded.push(0x80);
    while padded.len() % 64 != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_le_bytes());

    for chunk in padded.chunks_exact(64) {
        let mut words = [0u32; 16];
        for (index, word) in words.iter_mut().enumerate() {
            let start = index * 4;
            *word = u32::from_le_bytes([
                chunk[start],
                chunk[start + 1],
                chunk[start + 2],
                chunk[start + 3],
            ]);
        }

        let [mut a, mut b, mut c, mut d] = state;
        for index in 0..64 {
            let (mixed, word_index) = match index {
                0..=15 => ((b & c) | (!b & d), index),
                16..=31 => ((d & b) | (!d & c), (5 * index + 1) % 16),
                32..=47 => (b ^ c ^ d, (3 * index + 5) % 16),
                _ => (c ^ (b | !d), (7 * index) % 16),
            };
            let rotated = a
                .wrapping_add(mixed)
                .wrapping_add(K[index])
                .wrapping_add(words[word_index])
                .rotate_left(SHIFTS[index]);
            a = d;
            d = c;
            c = b;
            b = b.wrapping_add(rotated);
        }
        state[0] = state[0].wrapping_add(a);
        state[1] = state[1].wrapping_add(b);
        state[2] = state[2].wrapping_add(c);
        state[3] = state[3].wrapping_add(d);
    }

    let mut out = String::with_capacity(32);
    for word in state {
        for byte in word.to_le_bytes() {
            out.push_str(&format!("{byte:02x}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn md5_known_vectors() {
        assert_eq!(md5_hex(b""), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(md5_hex(b"abc"), "900150983cd24fb0d6963f7d28e17f72");
        assert_eq!(
            md5_hex(b"The quick brown fox jumps over the lazy dog"),
            "9e107d9d372bb6826bd81d3542a419d6"
        );
    }

    #[test]
    fn closes_truncated_objects_and_strings() {
        assert_eq!(close_truncated_json_fragment(r#"{"a": 1"#), r#"{"a": 1}"#);
        assert_eq!(
            close_truncated_json_fragment(r#"{"a": "x"#),
            r#"{"a": "x"}"#
        );
        assert_eq!(
            close_truncated_json_fragment(r#"{"a": [1, 2"#),
            r#"{"a": [1, 2]}"#
        );
        assert_eq!(close_truncated_json_fragment(r#"{"a": 1,"#), r#"{"a": 1}"#);
    }

    #[test]
    fn repairs_truncated_tool_arguments() {
        let repaired = repair_truncated_tool_arguments(r#"{"path": "notes.txt", "line"#).unwrap();
        assert_eq!(repaired.get("path"), Some(&json!("notes.txt")));
        assert!(repair_truncated_tool_arguments("not json").is_none());
        assert!(repair_truncated_tool_arguments("[1,2]").is_none());
    }

    #[test]
    fn parses_and_reports_tool_arguments() {
        assert_eq!(parse_tool_call_arguments("", "read").unwrap(), Map::new());
        assert_eq!(
            parse_tool_call_arguments(r#"{"path":"x"}"#, "read")
                .unwrap()
                .get("path"),
            Some(&json!("x"))
        );
        let error = parse_tool_call_arguments("{bad", "read").unwrap_err();
        assert_eq!(
            error,
            "Failed to parse tool call arguments for 'read' (likely truncated JSON)."
        );
    }

    #[test]
    fn extracts_text_tool_calls_and_strips_blocks() {
        let text = "before <tool_code>{\"read\": {\"path\": \"a\"}}</tool_code> after";
        let (calls, cleaned) = extract_text_tool_calls(text);
        assert_eq!(cleaned, "before  after");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].name, "read");
        assert_eq!(calls[0].input.get("path"), Some(&json!("a")));
        assert!(calls[0].id.starts_with("synth_"));
        assert_eq!(calls[0].id.len(), 18);
    }

    #[test]
    fn text_tool_ids_are_deterministic() {
        let (first, _) = extract_text_tool_calls(
            "<tool_code>{\"read\": {\"path\": \"a\", \"n\": 2}}</tool_code>",
        );
        let (second, _) = extract_text_tool_calls(
            "<tool_code>{\"read\": {\"n\": 2, \"path\": \"a\"}}</tool_code>",
        );
        assert_eq!(first[0].id, second[0].id);
    }

    #[test]
    fn invalid_text_tool_blocks_leave_text_untouched() {
        let text = "<tool_code>not json</tool_code>";
        let (calls, cleaned) = extract_text_tool_calls(text);
        assert!(calls.is_empty());
        assert_eq!(cleaned, text);
    }
}
