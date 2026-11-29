//! `configuration.json` readers with the upstream type-strict rules.
//!
//! Trace: FND-05. Parity: `framework/config.py::get_hive_config`,
//! `get_max_tool_result_chars`, `get_worker_max_context_tokens`; reference
//! `go_hive/go-hive/internal/hiveconf`.
//!
//! A missing file, bad JSON or a non-object document reads as `{}`, so every
//! caller falls back to its default.

#![forbid(unsafe_code)]

use std::fs;

use hive_home::Home;
use serde_json::{Map, Value};

/// Read the global configuration object.
pub fn load(home: &Home) -> Map<String, Value> {
    let Ok(bytes) = fs::read(home.configuration_file()) else {
        return Map::new();
    };
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(&bytes);
    match serde_json::from_slice::<Value>(bytes) {
        Ok(Value::Object(map)) => map,
        _ => Map::new(),
    }
}

/// One object-valued section (`nil` when missing or not an object).
pub fn section(home: &Home, name: &str) -> Option<Map<String, Value>> {
    match load(home).remove(name) {
        Some(Value::Object(map)) => Some(map),
        _ => None,
    }
}

/// Python's numeric-reading rule: JSON integers, integral floats and booleans
/// (True is an int subclass upstream) count; strings, null and fractional
/// floats do not.
pub fn json_int(value: &Value) -> Option<i64> {
    match value {
        Value::Bool(flag) => Some(i64::from(*flag)),
        Value::Number(number) => {
            if let Some(int) = number.as_i64() {
                return Some(int);
            }
            if let Some(uint) = number.as_u64() {
                return i64::try_from(uint).ok();
            }
            let float = number.as_f64()?;
            if float.trunc() == float && float >= i64::MIN as f64 && float <= i64::MAX as f64 {
                return Some(float as i64);
            }
            None
        }
        _ => None,
    }
}

fn numeric_config_int(value: &Value) -> Option<i64> {
    if let Some(int) = json_int(value) {
        return Some(int);
    }
    let text = value.as_str()?.trim();
    if text.is_empty() {
        return None;
    }
    crate::numeric_env_int(text)
}

// Kept here to avoid a dependency cycle with hive-foundation's env reader.
fn numeric_env_int(text: &str) -> Option<i64> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    let (negative, digits) = match text.as_bytes()[0] {
        b'+' => (false, &text[1..]),
        b'-' => (true, &text[1..]),
        _ => (false, text),
    };
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let value: i64 = digits.parse().ok()?;
    Some(if negative { -value } else { value })
}

/// `loop.max_tool_result_chars`, or `fallback` when unset/unacceptable.
///
/// Parity: `framework/config.py::get_max_tool_result_chars`.
pub fn max_tool_result_chars(home: &Home, fallback: i64) -> i64 {
    section(home, "loop")
        .and_then(|section| {
            section
                .get("max_tool_result_chars")
                .and_then(numeric_config_int)
        })
        .unwrap_or(fallback)
}

/// `worker_llm.max_context_tokens`, else `llm.max_context_tokens`, else
/// `fallback`.
///
/// The catalogue-window lookup (`worker_llm.provider/model`) lands with the
/// LLM catalogue in `hive-llm` (RT-02); until then this reader covers the
/// explicit-token paths exactly.
///
/// Parity: `framework/config.py::get_worker_max_context_tokens`.
pub fn worker_max_context_tokens(home: &Home, fallback: i64) -> i64 {
    if let Some(worker) = section(home, "worker_llm")
        && let Some(value) = worker.get("max_context_tokens").and_then(json_int)
    {
        return value;
    }
    if let Some(llm) = section(home, "llm")
        && let Some(value) = llm.get("max_context_tokens").and_then(json_int)
    {
        return value;
    }
    fallback
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::fs;

    fn home_with(config: &str) -> (tempfile::TempDir, Home) {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::new(dir.path().join("home"));
        fs::create_dir_all(home.root.clone()).unwrap();
        fs::write(home.configuration_file(), config).unwrap();
        (dir, home)
    }

    #[test]
    fn missing_or_bad_json_reads_as_empty() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::new(dir.path());
        assert!(load(&home).is_empty());

        let dir = tempfile::tempdir().unwrap();
        let home = Home::new(dir.path());
        fs::write(home.configuration_file(), "{not json").unwrap();
        assert!(load(&home).is_empty());

        let (_dir, home) = home_with("[1,2,3]");
        assert!(load(&home).is_empty());
    }

    #[test]
    fn bom_is_stripped_and_sections_read() {
        let config = format!(
            "\u{feff}{}",
            json!({"loop": {"max_tool_result_chars": 4096}})
        );
        let (_dir, home) = home_with(&config);
        assert_eq!(
            section(&home, "loop").unwrap()["max_tool_result_chars"],
            4096
        );
        assert!(section(&home, "missing").is_none());
    }

    #[test]
    fn json_int_matches_python_type_rules() {
        assert_eq!(json_int(&json!(3)), Some(3));
        assert_eq!(json_int(&json!(3.0)), Some(3));
        assert_eq!(json_int(&json!(true)), Some(1));
        assert_eq!(json_int(&json!(false)), Some(0));
        assert_eq!(json_int(&json!(3.5)), None);
        assert_eq!(json_int(&json!("3")), None);
        assert_eq!(json_int(&json!(null)), None);
    }

    #[test]
    fn max_tool_result_chars_accepts_numeric_strings() {
        for (value, expected) in [
            (json!(4096), 4096),
            (json!(4096.0), 4096),
            (json!(true), 1),
            (json!("4096"), 4096),
            (json!(" 4096 "), 4096),
            (json!("not-a-number"), 99),
            (json!(4096.5), 99),
            (json!(""), 99),
            (json!(null), 99),
        ] {
            let (_dir, home) =
                home_with(&json!({"loop": {"max_tool_result_chars": value}}).to_string());
            assert_eq!(max_tool_result_chars(&home, 99), expected, "value={value}");
        }
    }

    #[test]
    fn worker_context_prefers_worker_section_then_llm() {
        let (_dir, home) = home_with(
            &json!({"worker_llm": {"max_context_tokens": 32000}, "llm": {"max_context_tokens": 64000}})
                .to_string(),
        );
        assert_eq!(worker_max_context_tokens(&home, 1000), 32000);

        let (_dir, home) = home_with(&json!({"llm": {"max_context_tokens": 64000}}).to_string());
        assert_eq!(worker_max_context_tokens(&home, 1000), 64000);

        let (_dir, home) = home_with("{}");
        assert_eq!(worker_max_context_tokens(&home, 1000), 1000);
    }
}
