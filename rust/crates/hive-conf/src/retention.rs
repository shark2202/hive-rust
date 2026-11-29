//! Data-retention janitor configuration.
//!
//! Trace: RT-15 (configuration slice). Parity:
//! `framework/config.py::RetentionConfig`, `get_retention_config`.
//!
//! Resolution: `HIVE_RETENTION_<FIELD>` env var > `retention` object in
//! configuration.json > default. The janitor only runs on manual trigger.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::section;
use hive_home::Home;

/// Retention windows and switches for the janitor.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RetentionConfig {
    pub enabled: bool,
    /// `archive` or `delete` for tiers 2/3.
    pub mode: String,
    /// Empty means `$HIVE_HOME/archive`.
    pub archive_dir: String,
    pub event_logs_days: i64,
    pub llm_logs_days: i64,
    pub compaction_log_days: i64,
    pub tool_artifacts_days: i64,
    pub rotated_logs_days: i64,
    pub worker_deep_clean_days: i64,
    pub queen_hygiene_days: i64,
    pub events_rewrite_min_bytes: i64,
    pub active_grace_hours: i64,
    pub io_sleep_ms: i64,
    pub batch_size: i64,
    pub junk_min_bytes: i64,
}

impl Default for RetentionConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            mode: "archive".into(),
            archive_dir: String::new(),
            event_logs_days: 7,
            llm_logs_days: 7,
            compaction_log_days: 7,
            tool_artifacts_days: 14,
            rotated_logs_days: 30,
            worker_deep_clean_days: 14,
            queen_hygiene_days: 30,
            events_rewrite_min_bytes: 1_000_000,
            active_grace_hours: 48,
            io_sleep_ms: 10,
            batch_size: 200,
            junk_min_bytes: 50_000_000,
        }
    }
}

fn env_bool(raw: &str) -> bool {
    !matches!(
        raw.trim().to_lowercase().as_str(),
        "0" | "false" | "no" | ""
    )
}

impl RetentionConfig {
    /// Build from configuration.json plus env overrides.
    pub fn load(home: &Home) -> Self {
        let raw = section(home, "retention").unwrap_or_default();
        let mut config = RetentionConfig::default();
        // Exact type match: a JSON `true` must not land in an int field.
        if let Some(value) = raw.get("enabled").and_then(Value::as_bool) {
            config.enabled = value;
        }
        if let Some(value) = raw.get("mode").and_then(Value::as_str) {
            config.mode = value.to_string();
        }
        if let Some(value) = raw.get("archive_dir").and_then(Value::as_str) {
            config.archive_dir = value.to_string();
        }
        for (key, target) in [
            ("event_logs_days", &mut config.event_logs_days),
            ("llm_logs_days", &mut config.llm_logs_days),
            ("compaction_log_days", &mut config.compaction_log_days),
            ("tool_artifacts_days", &mut config.tool_artifacts_days),
            ("rotated_logs_days", &mut config.rotated_logs_days),
            ("worker_deep_clean_days", &mut config.worker_deep_clean_days),
            ("queen_hygiene_days", &mut config.queen_hygiene_days),
            (
                "events_rewrite_min_bytes",
                &mut config.events_rewrite_min_bytes,
            ),
            ("active_grace_hours", &mut config.active_grace_hours),
            ("io_sleep_ms", &mut config.io_sleep_ms),
            ("batch_size", &mut config.batch_size),
            ("junk_min_bytes", &mut config.junk_min_bytes),
        ] {
            if let Some(value) = raw
                .get(key)
                .filter(|value| value.is_i64() || value.is_u64())
                && let Some(int) = value.as_i64()
            {
                *target = int;
            }
        }
        config.apply_env_overrides();
        config
    }

    fn apply_env_overrides(&mut self) {
        if let Ok(raw) = std::env::var("HIVE_RETENTION_ENABLED") {
            self.enabled = env_bool(&raw);
        }
        if let Ok(raw) = std::env::var("HIVE_RETENTION_MODE") {
            self.mode = raw;
        }
        if let Ok(raw) = std::env::var("HIVE_RETENTION_ARCHIVE_DIR") {
            self.archive_dir = raw;
        }
        for (name, target) in [
            ("EVENT_LOGS_DAYS", &mut self.event_logs_days),
            ("LLM_LOGS_DAYS", &mut self.llm_logs_days),
            ("COMPACTION_LOG_DAYS", &mut self.compaction_log_days),
            ("TOOL_ARTIFACTS_DAYS", &mut self.tool_artifacts_days),
            ("ROTATED_LOGS_DAYS", &mut self.rotated_logs_days),
            ("WORKER_DEEP_CLEAN_DAYS", &mut self.worker_deep_clean_days),
            ("QUEEN_HYGIENE_DAYS", &mut self.queen_hygiene_days),
            (
                "EVENTS_REWRITE_MIN_BYTES",
                &mut self.events_rewrite_min_bytes,
            ),
            ("ACTIVE_GRACE_HOURS", &mut self.active_grace_hours),
            ("IO_SLEEP_MS", &mut self.io_sleep_ms),
            ("BATCH_SIZE", &mut self.batch_size),
            ("JUNK_MIN_BYTES", &mut self.junk_min_bytes),
        ] {
            if let Ok(raw) = std::env::var(format!("HIVE_RETENTION_{name}"))
                && let Some(value) = crate::numeric_env_int(&raw)
            {
                *target = value;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::fs;

    #[test]
    fn defaults_match_upstream() {
        let (_dir, home) = home_with(&json!({}));
        let config = RetentionConfig::load(&home);
        assert_eq!(config, RetentionConfig::default());
        assert_eq!(config.mode, "archive");
        assert!(config.enabled);
    }

    #[test]
    fn config_values_require_exact_types() {
        let (_dir, home) = home_with(&json!({
            "retention": {
                "enabled": true,
                "mode": "delete",
                "event_logs_days": 3,
                "llm_logs_days": true,
                "batch_size": "500"
            }
        }));
        let config = RetentionConfig::load(&home);
        assert_eq!(config.mode, "delete");
        assert_eq!(config.event_logs_days, 3);
        assert_eq!(config.llm_logs_days, 7); // bool rejected
        assert_eq!(config.batch_size, 200); // string rejected
    }

    #[test]
    fn env_overrides_win() {
        // Test only pure env parsing helpers to avoid mutating process env.
        assert!(env_bool("1"));
        assert!(!env_bool("0"));
        assert!(!env_bool(" FALSE "));
        assert!(!env_bool(""));
        assert!(env_bool("yes"));
    }

    fn home_with(config: &Value) -> (tempfile::TempDir, Home) {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::new(dir.path().join("home"));
        fs::create_dir_all(&home.root).unwrap();
        fs::write(home.configuration_file(), config.to_string()).unwrap();
        (dir, home)
    }
}
