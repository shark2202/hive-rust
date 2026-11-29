//! Global feature flags for the dashboard's developer options.
//!
//! Trace: SRV-02. Parity: `framework/server/routes_config.py::handle_get_features`
//! and the getters in `framework/config.py`:
//! `get_adaptive_tool_budget_enabled`, `get_email_senders_enabled`,
//! `get_memory_timeline_enabled`, `get_stall_check_enabled`.
//! Reference: `go_hive/go-hive/internal/server/config_features.go`.
//!
//! Resolution order per flag (env wins over file wins over default):
//!
//! | flag | env | configuration.json key | default |
//! | --- | --- | --- | --- |
//! | adaptive_tool_budget | `HIVE_ADAPTIVE_TOOL_BUDGET` | `adaptive_tool_budget` | true |
//! | email_senders | `HIVE_EMAIL_SENDERS` | `email_senders` | false |
//! | memory_timeline | `HIVE_MEMORY_TIMELINE` | `memory_timeline` | false |
//! | stall_check | `HIVE_STALL_CHECK` | `stall_check` | false |
//!
//! A non-boolean configuration value falls through to the default, exactly
//! like Python's `isinstance(value, bool)` checks.

use hive_home::Home;
use serde_json::{Map, Value};

/// The four whitelisted boolean keys (`_FEATURE_KEYS`), in upstream order.
pub const FEATURE_KEYS: [&str; 4] = [
    "adaptive_tool_budget",
    "email_senders",
    "memory_timeline",
    "stall_check",
];

/// Python's env-boolean rule: trimmed value counts as true unless it is one of
/// `0/false/no/off` (case-insensitive). Blank values fall through to config.
pub fn parse_env_bool(raw: &str) -> Option<bool> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(!matches!(
        trimmed.to_lowercase().as_str(),
        "0" | "false" | "no" | "off"
    ))
}

/// Resolve one flag from an explicit env value and the configuration map.
pub fn resolve_flag_with_env(
    config: &Map<String, Value>,
    key: &str,
    env: Option<&str>,
    default: bool,
) -> bool {
    if let Some(value) = env.and_then(parse_env_bool) {
        return value;
    }
    match config.get(key) {
        Some(Value::Bool(flag)) => *flag,
        _ => default,
    }
}

fn json_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().is_some_and(|value| value != 0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
    }
}

/// `stall_check` upstream uses `bool(config.get(...))`, not a strict bool.
fn resolve_truthy_with_env(
    config: &Map<String, Value>,
    key: &str,
    env: Option<&str>,
    default: bool,
) -> bool {
    if let Some(value) = env.and_then(parse_env_bool) {
        return value;
    }
    config.get(key).map(json_truthy).unwrap_or(default)
}

fn resolve_flag(config: &Map<String, Value>, key: &str, env_name: &str, default: bool) -> bool {
    let env = std::env::var(env_name).ok();
    resolve_flag_with_env(config, key, env.as_deref(), default)
}

/// The `{"features": {...}}` body for `GET /api/config/features`.
pub fn feature_flags(home: &Home) -> Map<String, Value> {
    let config = hive_conf::load(home);
    let mut features = Map::new();
    features.insert(
        "adaptive_tool_budget".to_string(),
        Value::Bool(resolve_flag(
            &config,
            "adaptive_tool_budget",
            "HIVE_ADAPTIVE_TOOL_BUDGET",
            true,
        )),
    );
    features.insert(
        "email_senders".to_string(),
        Value::Bool(resolve_flag(
            &config,
            "email_senders",
            "HIVE_EMAIL_SENDERS",
            false,
        )),
    );
    features.insert(
        "memory_timeline".to_string(),
        Value::Bool(resolve_flag(
            &config,
            "memory_timeline",
            "HIVE_MEMORY_TIMELINE",
            false,
        )),
    );
    features.insert(
        "stall_check".to_string(),
        Value::Bool(resolve_truthy_with_env(
            &config,
            "stall_check",
            std::env::var("HIVE_STALL_CHECK").ok().as_deref(),
            false,
        )),
    );
    features
}

/// The full response value (`{"features": {...}}`), insertion-ordered.
pub fn features_response(home: &Home) -> Value {
    let mut body = Map::new();
    body.insert("features".to_string(), Value::Object(feature_flags(home)));
    Value::Object(body)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(entries: &[(&str, Value)]) -> Map<String, Value> {
        let mut map = Map::new();
        for (key, value) in entries {
            map.insert((*key).to_string(), value.clone());
        }
        map
    }

    #[test]
    fn env_boolean_rules() {
        assert_eq!(parse_env_bool("1"), Some(true));
        assert_eq!(parse_env_bool(" TRUE "), Some(true));
        assert_eq!(parse_env_bool("0"), Some(false));
        assert_eq!(parse_env_bool("False"), Some(false));
        assert_eq!(parse_env_bool("no"), Some(false));
        assert_eq!(parse_env_bool("off"), Some(false));
        assert_eq!(parse_env_bool("anything-else"), Some(true));
        assert_eq!(parse_env_bool("   "), None);
    }

    #[test]
    fn env_wins_over_file_and_default() {
        let config = config(&[("email_senders", Value::Bool(true))]);
        assert!(!resolve_flag_with_env(
            &config,
            "email_senders",
            Some("0"),
            false
        ));
        assert!(resolve_flag_with_env(
            &config,
            "email_senders",
            Some("1"),
            false
        ));
        assert!(resolve_flag_with_env(&config, "email_senders", None, false));
    }

    #[test]
    fn non_boolean_file_values_fall_through_to_default() {
        let config = config(&[("memory_timeline", Value::String("true".to_string()))]);
        assert!(!resolve_flag_with_env(
            &config,
            "memory_timeline",
            None,
            false
        ));
    }

    #[test]
    fn stall_check_uses_python_truthiness() {
        for (value, expected) in [
            (Value::from(1), true),
            (Value::from(0), false),
            (Value::String("true".into()), true),
            (Value::String(String::new()), false),
            (Value::Null, false),
            (Value::Array(vec![Value::Bool(true)]), true),
        ] {
            let config = config(&[("stall_check", value.clone())]);
            assert_eq!(
                resolve_truthy_with_env(&config, "stall_check", None, false),
                expected,
                "{value}"
            );
        }
        let config = config(&[("stall_check", Value::Bool(true))]);
        assert!(!resolve_truthy_with_env(
            &config,
            "stall_check",
            Some("0"),
            false
        ));
    }

    #[test]
    fn defaults_match_upstream() {
        let config = Map::new();
        assert!(resolve_flag_with_env(
            &config,
            "adaptive_tool_budget",
            None,
            true
        ));
        assert!(!resolve_flag_with_env(
            &config,
            "email_senders",
            None,
            false
        ));
        assert!(!resolve_flag_with_env(
            &config,
            "memory_timeline",
            None,
            false
        ));
        assert!(!resolve_flag_with_env(&config, "stall_check", None, false));
    }

    #[test]
    fn features_map_keeps_upstream_order() {
        let home = Home::new(std::env::temp_dir().join("hive-server-features-test-does-not-exist"));
        let value = features_response(&home);
        let keys: Vec<&str> = value["features"]
            .as_object()
            .expect("features object")
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(keys, FEATURE_KEYS.to_vec());
        assert_eq!(value["features"]["adaptive_tool_budget"], Value::Bool(true));
    }
}
