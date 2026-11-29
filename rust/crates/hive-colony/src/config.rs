//! Colony configuration, the worker loop profile and its override whitelist.
//!
//! Trace: RT-11. Parity: `framework/host/colony_runtime.py` (module constants,
//! `ColonyConfig`, `TriggerSpec`, `_build_worker_loop_config`,
//! `_ALLOWED_WORKER_LOOP_OVERRIDES`, `_LOOP_OVERRIDE_BOUNDS`) and
//! `framework/agents/queen/worker_definition.py::DEFAULT_LOOP_CONFIG`.
//! Reference: `go_hive/go-hive/internal/colony/{worker_definition,
//! worker_loop_config}.go`.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::error::LoopOverrideError;

/// Laptop-safe default concurrent-worker cap. Upstream reads
/// `HIVE_MAX_CONCURRENT_WORKERS`; [`ColonyConfig::default`] keeps the fixed
/// value so tests are hermetic, and [`ColonyConfig::from_env`] applies the
/// environment override for production parity.
pub const DEFAULT_MAX_CONCURRENT_WORKERS: i64 = 4;

/// Rolling adaptive-budget sample window (bounded-deque precedent).
pub const ADAPTIVE_BUDGET_SAMPLE_WINDOW: usize = 50;
/// Headroom over the typical success before a worker is wound down.
pub const ADAPTIVE_BUDGET_MULTIPLIER: f64 = 2.0;
/// Anti-death-spiral guard against the most expensive observed success.
pub const ADAPTIVE_BUDGET_MAX_GUARD: f64 = 1.25;
/// Skip shrinking when the colony is visibly heterogeneous.
pub const ADAPTIVE_BUDGET_DISPERSION_LIMIT: f64 = 4.0;

/// A single worker's grace/unwind timeout (`STOP_TIMEOUT_SEC`).
pub const STOP_TIMEOUT_SEC: f64 = 10.0;
/// Default `wait_for_worker_reports` timeout.
pub const DEFAULT_REPORT_WAIT_SEC: f64 = 600.0;
/// Per-worker browser-reap bound during colony shutdown.
pub const BROWSER_REAP_TIMEOUT_SEC: f64 = 5.0;
/// Maximum chars of an assistant turn surfaced on a stopped-worker report.
pub const STOP_TAIL_MAX_CHARS: usize = 500;

/// Fields a queen may tune per worker. Everything else on the loop config
/// stays framework-controlled (`tool_call_hard_multiple` in particular).
pub const ALLOWED_WORKER_LOOP_OVERRIDES: [&str; 5] = [
    "grace_iterations",
    "max_context_tokens",
    "max_iterations",
    "tool_call_budget",
    "tool_call_lifetime_budget",
];

/// Inclusive sanity bounds for each overridable field.
pub const LOOP_OVERRIDE_BOUNDS: [(&str, i64, i64); 5] = [
    ("max_iterations", 1, 1000),
    ("grace_iterations", 0, 3),
    ("tool_call_budget", 0, 200),
    ("tool_call_lifetime_budget", 0, 2000),
    ("max_context_tokens", 1000, 1_000_000),
];

/// Runtime configuration for a colony.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ColonyConfig {
    /// Concurrent workers admitted before the rest queue.
    pub max_concurrent_workers: i64,
    /// Colony-adaptive worker operating budget.
    pub adaptive_tool_budget: bool,
    pub cache_ttl: f64,
    pub batch_interval: f64,
    pub max_history: i64,
    pub result_retention_max: i64,
    pub result_retention_ttl_seconds: Option<f64>,
    pub idempotency_ttl_seconds: f64,
    pub idempotency_max_keys: i64,
    pub webhook_host: String,
    pub webhook_port: i64,
    /// Each entry: `{source_id, path, methods, secret}`.
    pub webhook_routes: Vec<Map<String, Value>>,
    pub max_resurrections: i64,
}

impl Default for ColonyConfig {
    fn default() -> Self {
        Self {
            max_concurrent_workers: DEFAULT_MAX_CONCURRENT_WORKERS,
            adaptive_tool_budget: true,
            cache_ttl: 60.0,
            batch_interval: 0.1,
            max_history: 1000,
            result_retention_max: 1000,
            result_retention_ttl_seconds: None,
            idempotency_ttl_seconds: 300.0,
            idempotency_max_keys: 10_000,
            webhook_host: "127.0.0.1".to_string(),
            webhook_port: 8080,
            webhook_routes: Vec::new(),
            max_resurrections: 3,
        }
    }
}

impl ColonyConfig {
    /// Apply the upstream environment overrides
    /// (`HIVE_MAX_CONCURRENT_WORKERS`, `HIVE_ADAPTIVE_TOOL_BUDGET`).
    pub fn from_env() -> Self {
        Self {
            max_concurrent_workers: env_int("HIVE_MAX_CONCURRENT_WORKERS")
                .filter(|value| *value > 0)
                .unwrap_or(DEFAULT_MAX_CONCURRENT_WORKERS),
            adaptive_tool_budget: env_flag("HIVE_ADAPTIVE_TOOL_BUDGET", true),
            ..Self::default()
        }
    }
}

/// `_env_int`: a positive integer from the environment, else `None`.
fn env_int(name: &str) -> Option<i64> {
    let raw = std::env::var(name).ok()?;
    if raw.is_empty() {
        return None;
    }
    raw.parse::<i64>().ok()
}

/// `_env_flag`: `"0"/"false"/"no"/"off"` are false.
fn env_flag(name: &str, default: bool) -> bool {
    match std::env::var(name) {
        Ok(raw) if !raw.is_empty() => !matches!(
            raw.trim().to_ascii_lowercase().as_str(),
            "0" | "false" | "no" | "off"
        ),
        _ => default,
    }
}

/// Specification for a trigger that auto-spawns workers.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TriggerSpec {
    pub id: String,
    pub name: String,
    /// `"webhook"`, `"api"`, `"timer"`, `"event"`, `"manual"`.
    pub trigger_type: String,
    pub trigger_config: Map<String, Value>,
    pub isolation_level: String,
    pub priority: i64,
    pub max_concurrent: i64,
    pub max_resurrections: i64,
}

impl TriggerSpec {
    /// Construct a trigger with upstream defaults.
    pub fn new(
        id: impl Into<String>,
        name: impl Into<String>,
        trigger_type: impl Into<String>,
    ) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            trigger_type: trigger_type.into(),
            trigger_config: Map::new(),
            isolation_level: "shared".to_string(),
            priority: 0,
            max_concurrent: 10,
            max_resurrections: 3,
        }
    }
}

/// The worker-profile loop knobs (the subset a worker actually uses).
///
/// Parity: `DEFAULT_LOOP_CONFIG` in
/// `framework/agents/queen/worker_definition.py`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkerLoopConfig {
    pub max_iterations: i64,
    pub grace_iterations: i64,
    pub tool_call_budget: i64,
    pub tool_call_hard_multiple: i64,
    pub tool_call_lifetime_budget: i64,
    pub max_context_tokens: i64,
}

impl Default for WorkerLoopConfig {
    fn default() -> Self {
        Self {
            max_iterations: 3,
            grace_iterations: 1,
            tool_call_budget: 30,
            tool_call_hard_multiple: 3,
            tool_call_lifetime_budget: 200,
            max_context_tokens: 180_000,
        }
    }
}

impl WorkerLoopConfig {
    /// Read one field by its override key.
    pub fn get(&self, key: &str) -> Option<i64> {
        match key {
            "max_iterations" => Some(self.max_iterations),
            "grace_iterations" => Some(self.grace_iterations),
            "tool_call_budget" => Some(self.tool_call_budget),
            "tool_call_lifetime_budget" => Some(self.tool_call_lifetime_budget),
            "max_context_tokens" => Some(self.max_context_tokens),
            _ => None,
        }
    }

    /// Write one whitelisted field.
    pub fn set(&mut self, key: &str, value: i64) {
        match key {
            "max_iterations" => self.max_iterations = value,
            "grace_iterations" => self.grace_iterations = value,
            "tool_call_budget" => self.tool_call_budget = value,
            "tool_call_lifetime_budget" => self.tool_call_lifetime_budget = value,
            "max_context_tokens" => self.max_context_tokens = value,
            _ => {}
        }
    }
}

fn override_bounds(key: &str) -> Option<(i64, i64)> {
    LOOP_OVERRIDE_BOUNDS
        .iter()
        .find(|(name, _, _)| *name == key)
        .map(|(_, lo, hi)| (*lo, *hi))
}

/// Construct a worker [`WorkerLoopConfig`] with queen-supplied overrides.
///
/// Unknown keys are silently dropped (a typo must not kill the spawn); a
/// non-integer value or an out-of-range value raises, mirroring upstream.
pub fn build_worker_loop_config(
    overrides: &Map<String, Value>,
) -> Result<WorkerLoopConfig, LoopOverrideError> {
    let mut config = WorkerLoopConfig::default();
    for (key, value) in overrides {
        if !ALLOWED_WORKER_LOOP_OVERRIDES.contains(&key.as_str()) {
            continue;
        }
        let Some((lo, hi)) = override_bounds(key) else {
            continue;
        };
        let Some(integer) = py_int(value) else {
            return Err(LoopOverrideError::NotInt {
                key: key.clone(),
                type_name: python_type_name(value).to_string(),
            });
        };
        if integer < lo || integer > hi {
            return Err(LoopOverrideError::OutOfRange {
                key: key.clone(),
                value: integer,
                lo,
                hi,
            });
        }
        config.set(key, integer);
    }
    Ok(config)
}

/// Python's `isinstance(value, int)` rule: JSON integers and booleans count;
/// strings, `null`, fractional floats and containers do not.
pub(crate) fn py_int(value: &Value) -> Option<i64> {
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
                Some(float as i64)
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Python `type(value).__name__` for the override error text.
pub(crate) fn python_type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(number) => {
            if number.is_i64() || number.is_u64() {
                "int"
            } else {
                "float"
            }
        }
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

/// Python truthiness for a JSON payload field.
pub(crate) fn py_truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(flag)) => *flag,
        Some(Value::Number(number)) => number.as_f64().is_some_and(|n| n != 0.0),
        Some(Value::String(text)) => !text.is_empty(),
        Some(Value::Array(items)) => !items.is_empty(),
        Some(Value::Object(map)) => !map.is_empty(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // Parity: default worker profile is the single source of truth.
    #[test]
    fn worker_loop_config_defaults_match_profile() {
        let config = WorkerLoopConfig::default();
        assert_eq!(config.max_iterations, 3);
        assert_eq!(config.grace_iterations, 1);
        assert_eq!(config.tool_call_budget, 30);
        assert_eq!(config.tool_call_hard_multiple, 3);
        assert_eq!(config.tool_call_lifetime_budget, 200);
        assert_eq!(config.max_context_tokens, 180_000);
    }

    // Parity: _build_worker_loop_config applies whitelisted overrides.
    #[test]
    fn overrides_apply_and_unknown_keys_drop() {
        let overrides = json!({
            "max_iterations": 10,
            "grace_iterations": 0,
            "tool_call_budget": 50,
            "tool_call_lifetime_budget": 300,
            "max_context_tokens": 5000,
            "tool_call_hard_multiple": 9,
            "bogus": "x",
        });
        let config =
            build_worker_loop_config(overrides.as_object().unwrap_or_else(|| panic!("object")))
                .unwrap_or_else(|error| panic!("config: {error}"));
        assert_eq!(config.max_iterations, 10);
        assert_eq!(config.grace_iterations, 0);
        assert_eq!(config.tool_call_budget, 50);
        assert_eq!(config.tool_call_lifetime_budget, 300);
        assert_eq!(config.max_context_tokens, 5000);
        // Hard multiple stays framework-locked.
        assert_eq!(config.tool_call_hard_multiple, 3);
    }

    // Parity: upstream rejects non-int and out-of-range values.
    #[test]
    fn override_validation_messages_match_upstream() {
        let not_int = json!({"max_iterations": "ten"});
        let error =
            build_worker_loop_config(not_int.as_object().unwrap_or_else(|| panic!("object")))
                .unwrap_err();
        assert_eq!(
            error.to_string(),
            "loop_config override 'max_iterations' must be int, got str"
        );

        let float = json!({"max_iterations": 10.5});
        let error = build_worker_loop_config(float.as_object().unwrap_or_else(|| panic!("object")))
            .unwrap_err();
        assert_eq!(
            error.to_string(),
            "loop_config override 'max_iterations' must be int, got float"
        );

        let range = json!({"max_iterations": 2000});
        let error = build_worker_loop_config(range.as_object().unwrap_or_else(|| panic!("object")))
            .unwrap_err();
        assert_eq!(
            error.to_string(),
            "loop_config override 'max_iterations'=2000 out of range [1, 1000]"
        );

        let null = json!({"grace_iterations": null});
        let error = build_worker_loop_config(null.as_object().unwrap_or_else(|| panic!("object")))
            .unwrap_err();
        assert_eq!(
            error.to_string(),
            "loop_config override 'grace_iterations' must be int, got NoneType"
        );
    }

    // Parity: booleans are ints upstream (bool is an int subclass).
    #[test]
    fn booleans_count_as_ints() {
        let overrides = json!({"grace_iterations": true});
        let config =
            build_worker_loop_config(overrides.as_object().unwrap_or_else(|| panic!("object")))
                .unwrap_or_else(|error| panic!("config: {error}"));
        assert_eq!(config.grace_iterations, 1);
    }

    #[test]
    fn colony_config_defaults_match_upstream() {
        let config = ColonyConfig::default();
        assert_eq!(config.max_concurrent_workers, 4);
        assert!(config.adaptive_tool_budget);
        assert_eq!(config.idempotency_max_keys, 10_000);
        assert_eq!(config.idempotency_ttl_seconds, 300.0);
        assert_eq!(config.max_history, 1000);
        assert_eq!(config.max_resurrections, 3);
        assert!(config.webhook_routes.is_empty());
    }

    #[test]
    fn py_truthiness_matches_python() {
        assert!(!py_truthy(None));
        assert!(!py_truthy(Some(&Value::Null)));
        assert!(!py_truthy(Some(&json!(0))));
        assert!(py_truthy(Some(&json!(1))));
        assert!(!py_truthy(Some(&json!(""))));
        assert!(py_truthy(Some(&json!("x"))));
    }
}
