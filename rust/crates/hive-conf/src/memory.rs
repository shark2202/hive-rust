//! Memory reflection and recall configuration.
//!
//! Trace: DATA-08 (configuration slice). Parity:
//! `framework/config.py::get_memory_reflection_config`,
//! `get_memory_recall_config`, `get_memory_recall_env_mode`.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::section;
use hive_home::Home;

pub const MEMORY_REFLECTION_MODELS: &[&str] = &["worker", "main"];
pub const MEMORY_RECALL_MODES: &[&str] = &["index", "wait", "background"];

/// How often a queen's memory reflection runs and on which model.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MemoryReflectionConfig {
    pub every_turns: i64,
    pub long_every: i64,
    pub model: String,
}

impl Default for MemoryReflectionConfig {
    fn default() -> Self {
        Self {
            every_turns: 6,
            long_every: 4,
            model: "worker".into(),
        }
    }
}

fn positive_int(value: Option<&Value>, fallback: i64) -> i64 {
    // Python's `isinstance(value, int) and not isinstance(value, bool)`:
    // `2.0` is not an int, so an integral float falls back (verifier V6).
    match value {
        Some(Value::Number(number)) => number
            .as_i64()
            .filter(|value| *value >= 1)
            .unwrap_or(fallback),
        _ => fallback,
    }
}

/// The `memory_reflection` section with defaults for missing/invalid values.
pub fn memory_reflection_config(home: &Home) -> MemoryReflectionConfig {
    let raw = section(home, "memory_reflection").unwrap_or_default();
    let default = MemoryReflectionConfig::default();
    let model = raw
        .get("model")
        .and_then(Value::as_str)
        .filter(|model| MEMORY_REFLECTION_MODELS.contains(model))
        .unwrap_or(&default.model)
        .to_string();
    MemoryReflectionConfig {
        every_turns: positive_int(raw.get("every_turns"), default.every_turns),
        long_every: positive_int(raw.get("long_every"), default.long_every),
        model,
    }
}

/// How a queen's memory notes reach her.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MemoryRecallConfig {
    pub mode: String,
    pub wait_seconds: f64,
}

impl Default for MemoryRecallConfig {
    fn default() -> Self {
        Self {
            mode: "index".into(),
            wait_seconds: 10.0,
        }
    }
}

/// The mode `HIVE_MEMORY_RECALL` sets, when it names one.
pub fn memory_recall_env_mode() -> Option<String> {
    let mode = std::env::var("HIVE_MEMORY_RECALL")
        .ok()?
        .trim()
        .to_lowercase();
    MEMORY_RECALL_MODES.contains(&mode.as_str()).then_some(mode)
}

/// The `memory_recall` section: env var > config > defaults.
pub fn memory_recall_config(home: &Home) -> MemoryRecallConfig {
    let raw = section(home, "memory_recall").unwrap_or_default();
    let default = MemoryRecallConfig::default();
    let mode = memory_recall_env_mode()
        .or_else(|| raw.get("mode").and_then(Value::as_str).map(str::to_string))
        .filter(|mode| MEMORY_RECALL_MODES.contains(&mode.as_str()))
        .unwrap_or(default.mode);
    let wait = raw.get("wait_seconds").and_then(Value::as_f64);
    let wait_seconds = match wait {
        Some(value) if value > 0.0 => value,
        _ => default.wait_seconds,
    };
    MemoryRecallConfig { mode, wait_seconds }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::fs;

    fn home_with(config: &Value) -> (tempfile::TempDir, Home) {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::new(dir.path().join("home"));
        fs::create_dir_all(&home.root).unwrap();
        fs::write(home.configuration_file(), config.to_string()).unwrap();
        (dir, home)
    }

    #[test]
    fn reflection_uses_defaults_for_missing_and_invalid() {
        let (_dir, home) = home_with(&json!({}));
        assert_eq!(
            memory_reflection_config(&home),
            MemoryReflectionConfig::default()
        );

        let (_dir, home) = home_with(&json!({
            "memory_reflection": {"every_turns": 0, "long_every": true, "model": "nope"}
        }));
        assert_eq!(
            memory_reflection_config(&home),
            MemoryReflectionConfig::default()
        );

        // Integral floats are floats, not ints: Python rejects them.
        let (_dir, home) = home_with(&json!({
            "memory_reflection": {"every_turns": 2.0, "long_every": 3.0}
        }));
        assert_eq!(
            memory_reflection_config(&home),
            MemoryReflectionConfig::default()
        );

        let (_dir, home) = home_with(&json!({
            "memory_reflection": {"every_turns": 3, "long_every": 2, "model": "main"}
        }));
        assert_eq!(
            memory_reflection_config(&home),
            MemoryReflectionConfig {
                every_turns: 3,
                long_every: 2,
                model: "main".into()
            }
        );
    }

    #[test]
    fn recall_config_validates_mode_and_wait() {
        let (_dir, home) = home_with(&json!({
            "memory_recall": {"mode": "wait", "wait_seconds": 2.5}
        }));
        assert_eq!(
            memory_recall_config(&home),
            MemoryRecallConfig {
                mode: "wait".into(),
                wait_seconds: 2.5
            }
        );

        let (_dir, home) = home_with(&json!({
            "memory_recall": {"mode": "bogus", "wait_seconds": -1}
        }));
        assert_eq!(memory_recall_config(&home), MemoryRecallConfig::default());
    }
}
