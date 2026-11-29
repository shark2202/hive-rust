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

pub mod memory;
pub mod retention;

/// Terminal output-token default (`DEFAULT_MAX_TOKENS`).
pub const DEFAULT_MAX_TOKENS: i64 = 8192;
/// Terminal context-window default (`DEFAULT_MAX_CONTEXT_TOKENS`).
pub const DEFAULT_MAX_CONTEXT_TOKENS: i64 = 32_000;
/// OpenRouter API base.
pub const OPENROUTER_API_BASE: &str = "https://openrouter.ai/api/v1";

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
pub(crate) fn numeric_env_int(text: &str) -> Option<i64> {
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

/// The `llm` model section.
pub fn llm_section(home: &Home) -> Option<Map<String, Value>> {
    section(home, "llm")
}

/// The `worker_llm` model section.
pub fn worker_llm_section(home: &Home) -> Option<Map<String, Value>> {
    section(home, "worker_llm")
}

/// A queen's own model section under `queen_llm`, when it names a provider
/// and a non-blank model.
///
/// Parity: `framework/config.py::get_queen_llm_section`.
pub fn queen_llm_section(home: &Home, queen_id: Option<&str>) -> Option<Map<String, Value>> {
    let queen_id = queen_id?;
    let sections = section(home, "queen_llm")?;
    let section = sections.get(queen_id)?.as_object()?.clone();
    let provider = section.get("provider")?.as_str().unwrap_or_default();
    let model = section.get("model")?.as_str().unwrap_or_default();
    if provider.is_empty() || model.trim().is_empty() {
        return None;
    }
    Some(section)
}

/// `provider/model` for a model section (OpenRouter's redundant prefix
/// stripped), as LiteLLM takes it.
///
/// Parity: `framework/config.py::section_model`.
pub fn section_model(section: &Map<String, Value>) -> Option<String> {
    let provider = section.get("provider")?.as_str()?;
    let mut model = section.get("model")?.as_str()?.trim().to_string();
    if provider.eq_ignore_ascii_case("openrouter")
        && model.to_lowercase().starts_with("openrouter/")
    {
        model = model["openrouter/".len()..].to_string();
    }
    Some(format!("{provider}/{model}"))
}

/// A model section's non-empty `extra_body` object.
///
/// Parity: `framework/config.py::section_extra_body`.
pub fn section_extra_body(section: &Map<String, Value>) -> Option<Map<String, Value>> {
    match section.get("extra_body") {
        Some(Value::Object(map)) if !map.is_empty() => Some(map.clone()),
        _ => None,
    }
}

/// `llm.max_tokens`, else the terminal default.
///
/// The model-catalogue fallback lands with `hive-llm` (RT-02).
///
/// Parity: `framework/config.py::get_max_tokens`.
pub fn max_tokens(home: &Home) -> i64 {
    llm_section(home)
        .and_then(|section| section.get("max_tokens").and_then(numeric_config_int))
        .unwrap_or(DEFAULT_MAX_TOKENS)
}

/// `llm.max_context_tokens`, else `fallback`.
///
/// Parity: `framework/config.py::get_max_context_tokens`.
pub fn max_context_tokens(home: &Home, fallback: i64) -> i64 {
    llm_section(home)
        .and_then(|section| {
            section
                .get("max_context_tokens")
                .and_then(numeric_config_int)
        })
        .unwrap_or(fallback)
}

/// `worker_llm.max_tokens`, else the main `max_tokens`.
///
/// Parity: `framework/config.py::get_worker_max_tokens`.
pub fn worker_max_tokens(home: &Home) -> i64 {
    worker_llm_section(home)
        .and_then(|section| section.get("max_tokens").and_then(numeric_config_int))
        .unwrap_or_else(|| max_tokens(home))
}

/// `llm.aux_max_tokens`, else `min(DEFAULT_MAX_TOKENS, max_tokens)`.
///
/// Parity: `framework/config.py::get_aux_max_tokens`.
pub fn aux_max_tokens(home: &Home) -> i64 {
    llm_section(home)
        .and_then(|section| section.get("aux_max_tokens").and_then(numeric_config_int))
        .unwrap_or_else(|| DEFAULT_MAX_TOKENS.min(max_tokens(home)))
}

/// Non-empty `llm.api_keys` entries, or `None`.
///
/// Parity: `framework/config.py::get_api_keys`.
pub fn api_keys(home: &Home) -> Option<Vec<String>> {
    let keys = llm_section(home)?.get("api_keys")?.as_array()?.clone();
    let keys: Vec<String> = keys
        .iter()
        .filter_map(|value| value.as_str())
        .filter(|key| !key.is_empty())
        .map(str::to_string)
        .collect();
    if keys.is_empty() { None } else { Some(keys) }
}

/// Default preferred model when `llm` names no provider/model.
pub const DEFAULT_PREFERRED_MODEL: &str = "anthropic/claude-sonnet-5-5";

fn provider_model(section: &Map<String, Value>) -> Option<String> {
    section_model(section).filter(|value| !value.ends_with('/'))
}

/// The user's preferred model (`provider/model`), or the default.
///
/// Parity: `framework/config.py::get_preferred_model`.
pub fn preferred_model(home: &Home) -> String {
    llm_section(home)
        .and_then(|section| provider_model(&section))
        .unwrap_or_else(|| DEFAULT_PREFERRED_MODEL.to_string())
}

/// The worker model, or `None` when unset.
///
/// Parity: `framework/config.py::get_preferred_worker_model`.
pub fn preferred_worker_model(home: &Home) -> Option<String> {
    worker_llm_section(home).and_then(|section| provider_model(&section))
}

/// The vision-fallback model, or `None` when unset.
///
/// Parity: `framework/config.py::get_vision_fallback_model`.
pub fn vision_fallback_model(home: &Home) -> Option<String> {
    section(home, "vision_fallback").and_then(|section| provider_model(&section))
}

fn api_base_for(section: &Map<String, Value>) -> Option<String> {
    if section.get("use_codex_subscription") == Some(&Value::Bool(true)) {
        return Some("https://chatgpt.com/backend-api/codex".into());
    }
    if section.get("use_kimi_code_subscription") == Some(&Value::Bool(true)) {
        return Some("https://api.kimi.com/coding".into());
    }
    if section.get("use_antigravity_subscription") == Some(&Value::Bool(true)) {
        return None;
    }
    if let Some(base) = section.get("api_base").and_then(Value::as_str)
        && !base.is_empty()
    {
        return Some(base.to_string());
    }
    if section
        .get("provider")
        .and_then(Value::as_str)
        .is_some_and(|provider| provider.eq_ignore_ascii_case("openrouter"))
    {
        return Some(OPENROUTER_API_BASE.into());
    }
    None
}

/// The main `api_base` (subscription routes included).
///
/// Parity: `framework/config.py::get_api_base`.
pub fn api_base(home: &Home) -> Option<String> {
    llm_section(home).and_then(|section| api_base_for(&section))
}

/// The worker `api_base`, falling back to the main one.
///
/// Parity: `framework/config.py::get_worker_api_base`.
pub fn worker_api_base(home: &Home) -> Option<String> {
    match worker_llm_section(home) {
        Some(section) => api_base_for(&section),
        None => api_base(home),
    }
}

/// The vision-fallback `api_base`.
///
/// Parity: `framework/config.py::get_vision_fallback_api_base`.
pub fn vision_fallback_api_base(home: &Home) -> Option<String> {
    let section = section(home, "vision_fallback")?;
    if let Some(base) = section.get("api_base").and_then(Value::as_str)
        && !base.is_empty()
    {
        return Some(base.to_string());
    }
    if section
        .get("provider")
        .and_then(Value::as_str)
        .is_some_and(|provider| provider.eq_ignore_ascii_case("openrouter"))
    {
        return Some(OPENROUTER_API_BASE.into());
    }
    None
}

/// The raw `loop.max_tool_result_chars` value, exactly as Python returns it.
///
/// Parity: `framework/config.py::get_max_tool_result_chars`.
pub fn max_tool_result_chars_raw(home: &Home) -> Option<Value> {
    section(home, "loop")?.get("max_tool_result_chars").cloned()
}

/// Integer convenience for callers that need a count.
///
/// Python returns the raw value; downstream `int` fields accept JSON integers
/// and booleans (bool is an int subclass). Strings and floats are not coerced
/// here — call [`max_tool_result_chars_raw`] when the raw value matters.
pub fn max_tool_result_chars(home: &Home, fallback: i64) -> i64 {
    match max_tool_result_chars_raw(home) {
        Some(Value::Number(number)) => number
            .as_i64()
            .or_else(|| number.as_u64().and_then(|value| i64::try_from(value).ok()))
            .unwrap_or(fallback),
        Some(Value::Bool(flag)) => i64::from(flag),
        _ => fallback,
    }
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
    fn max_tool_result_chars_matches_python_raw_value() {
        // Python returns the raw value; the int helper accepts only JSON
        // integers/bools and otherwise keeps the caller's fallback.
        for (value, expected) in [
            (json!(4096), 4096),
            (json!(true), 1),
            (json!(false), 0),
            (json!(4096.0), 99),
            (json!("4096"), 99),
            (json!(" 4096 "), 99),
            (json!("not-a-number"), 99),
            (json!(4096.5), 99),
            (json!(""), 99),
            (json!(null), 99),
        ] {
            let (_dir, home) =
                home_with(&json!({"loop": {"max_tool_result_chars": value}}).to_string());
            assert_eq!(max_tool_result_chars(&home, 99), expected, "value={value}");
            assert_eq!(
                max_tool_result_chars_raw(&home),
                Some(value.clone()),
                "raw value={value}"
            );
        }
        let (_dir, home) = home_with("{}");
        assert_eq!(max_tool_result_chars(&home, 99), 99);
        assert_eq!(max_tool_result_chars_raw(&home), None);
    }

    #[test]
    fn token_and_context_readers_use_config_then_defaults() {
        let (_dir, home) = home_with(
            &json!({"llm": {"max_tokens": 4096, "max_context_tokens": 64000, "aux_max_tokens": 512}})
                .to_string(),
        );
        assert_eq!(max_tokens(&home), 4096);
        assert_eq!(max_context_tokens(&home, 32000), 64000);
        assert_eq!(aux_max_tokens(&home), 512);

        let (_dir, home) = home_with("{}");
        assert_eq!(max_tokens(&home), DEFAULT_MAX_TOKENS);
        assert_eq!(max_context_tokens(&home, 180_000), 180_000);
        assert_eq!(aux_max_tokens(&home), DEFAULT_MAX_TOKENS);
    }

    #[test]
    fn worker_max_tokens_falls_back_to_main() {
        let (_dir, home) = home_with(&json!({"llm": {"max_tokens": 2048}}).to_string());
        assert_eq!(worker_max_tokens(&home), 2048);
        let (_dir, home) = home_with(
            &json!({"llm": {"max_tokens": 2048}, "worker_llm": {"max_tokens": 4096}}).to_string(),
        );
        assert_eq!(worker_max_tokens(&home), 4096);
    }

    #[test]
    fn api_keys_filters_empty_entries() {
        let (_dir, home) = home_with(&json!({"llm": {"api_keys": ["a", "", "b"]}}).to_string());
        assert_eq!(api_keys(&home), Some(vec!["a".into(), "b".into()]));
        let (_dir, home) = home_with(&json!({"llm": {"api_keys": []}}).to_string());
        assert_eq!(api_keys(&home), None);
        let (_dir, home) = home_with("{}");
        assert_eq!(api_keys(&home), None);
    }

    #[test]
    fn queen_section_and_model_shape() {
        let (_dir, home) = home_with(
            &json!({"queen_llm": {
                "q1": {"provider": "openrouter", "model": "openrouter/anthropic/claude-3", "extra_body": {"x": 1}},
                "q2": {"provider": "", "model": "m"},
                "q3": {"provider": "openai", "model": "  "}
            }})
            .to_string(),
        );
        let section = queen_llm_section(&home, Some("q1")).unwrap();
        assert_eq!(
            section_model(&section).as_deref(),
            Some("openrouter/anthropic/claude-3")
        );
        assert_eq!(section_extra_body(&section).unwrap()["x"], 1);
        assert!(queen_llm_section(&home, Some("q2")).is_none());
        assert!(queen_llm_section(&home, Some("q3")).is_none());
        assert!(queen_llm_section(&home, None).is_none());
    }

    #[test]
    fn model_and_api_base_readers() {
        let (_dir, home) = home_with(
            &json!({"llm": {"provider": "openrouter", "model": "openrouter/anthropic/claude-3"}})
                .to_string(),
        );
        assert_eq!(preferred_model(&home), "openrouter/anthropic/claude-3");
        assert_eq!(api_base(&home).as_deref(), Some(OPENROUTER_API_BASE));

        let (_dir, home) = home_with("{}");
        assert_eq!(preferred_model(&home), DEFAULT_PREFERRED_MODEL);
        assert_eq!(api_base(&home), None);
        assert_eq!(preferred_worker_model(&home), None);
        assert_eq!(vision_fallback_model(&home), None);

        let (_dir, home) = home_with(
            &json!({
                "llm": {"use_codex_subscription": true},
                "worker_llm": {"provider": "openai", "model": "gpt-x", "api_base": "http://w"},
                "vision_fallback": {"provider": "openrouter", "model": "a/b"}
            })
            .to_string(),
        );
        assert_eq!(
            api_base(&home).as_deref(),
            Some("https://chatgpt.com/backend-api/codex")
        );
        assert_eq!(worker_api_base(&home).as_deref(), Some("http://w"));
        assert_eq!(
            vision_fallback_api_base(&home).as_deref(),
            Some(OPENROUTER_API_BASE)
        );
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
