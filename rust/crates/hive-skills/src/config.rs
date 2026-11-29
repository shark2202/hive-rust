//! Skill configuration dataclasses (upstream `config.py`).
//!
//! Trace: DATA-07. Built from an agent's `default_skills` module variable:
//! `{"hive.writing-hive-skills": {"enabled": True}, "_all": {"enabled": False}}`.

use std::collections::BTreeMap;

use serde_json::{Map, Value};

use crate::pyutil::json_truthy;

/// Configuration for a single default skill.
#[derive(Clone, Debug, PartialEq)]
pub struct DefaultSkillConfig {
    pub enabled: bool,
    /// Every key except `enabled`, preserved for `{{placeholder}}` overrides.
    pub overrides: Map<String, Value>,
}

impl Default for DefaultSkillConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            overrides: Map::new(),
        }
    }
}

impl DefaultSkillConfig {
    pub fn from_value(data: &Map<String, Value>) -> Self {
        let enabled = data.get("enabled").map(json_truthy).unwrap_or(true);
        let overrides = data
            .iter()
            .filter(|(key, _)| key.as_str() != "enabled")
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect();
        Self { enabled, overrides }
    }
}

/// Agent-level skill configuration.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SkillsConfig {
    /// Per-default-skill config, keyed by skill name.
    pub default_skills: BTreeMap<String, DefaultSkillConfig>,
    /// Master switch: disable all default skills at once.
    pub all_defaults_disabled: bool,
}

impl SkillsConfig {
    pub fn new() -> Self {
        Self::default()
    }

    /// Check whether a default skill is enabled (unknown names default on).
    pub fn is_default_enabled(&self, skill_name: &str) -> bool {
        if self.all_defaults_disabled {
            return false;
        }
        self.default_skills
            .get(skill_name)
            .map(|config| config.enabled)
            .unwrap_or(true)
    }

    /// Skill-specific `{{placeholder}}` values.
    pub fn get_default_overrides(&self, skill_name: &str) -> Map<String, Value> {
        self.default_skills
            .get(skill_name)
            .map(|config| config.overrides.clone())
            .unwrap_or_default()
    }

    /// Build config from the agent's `default_skills` mapping.
    pub fn from_agent_vars(default_skills: Option<&Map<String, Value>>) -> Self {
        let mut config = Self::default();
        let Some(default_skills) = default_skills else {
            return config;
        };
        for (name, value) in default_skills {
            if name == "_all" {
                if let Some(map) = value.as_object() {
                    let enabled = map.get("enabled").map(json_truthy).unwrap_or(true);
                    if !enabled {
                        config.all_defaults_disabled = true;
                    }
                }
                continue;
            }
            match value {
                Value::Object(map) => {
                    config
                        .default_skills
                        .insert(name.clone(), DefaultSkillConfig::from_value(map));
                }
                Value::Bool(enabled) => {
                    config.default_skills.insert(
                        name.clone(),
                        DefaultSkillConfig {
                            enabled: *enabled,
                            overrides: Map::new(),
                        },
                    );
                }
                _ => {}
            }
        }
        config
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vars(value: Value) -> Map<String, Value> {
        value.as_object().cloned().unwrap_or_default()
    }

    // Parity: tests/test_default_skills.py::TestSkillsConfig::test_default_is_enabled
    #[test]
    fn unknown_default_is_enabled() {
        assert!(SkillsConfig::new().is_default_enabled("hive.writing-hive-skills"));
    }

    // Parity: tests/test_default_skills.py::TestSkillsConfig::test_explicit_disable
    #[test]
    fn explicit_disable() {
        let config = SkillsConfig::from_agent_vars(Some(&vars(serde_json::json!({
            "hive.writing-hive-skills": {"enabled": false}
        }))));
        assert!(!config.is_default_enabled("hive.writing-hive-skills"));
        assert!(config.is_default_enabled("hive.browser-automation"));
    }

    // Parity: tests/test_default_skills.py::TestSkillsConfig::test_all_disabled_flag
    #[test]
    fn master_switch_disables_everything() {
        let config = SkillsConfig::from_agent_vars(Some(&vars(serde_json::json!({
            "_all": {"enabled": false}
        }))));
        assert!(config.all_defaults_disabled);
        assert!(!config.is_default_enabled("anything"));
    }

    // Parity: tests/test_default_skills.py::TestSkillsConfig::test_from_agent_vars_bool_shorthand
    #[test]
    fn bool_shorthand() {
        let config = SkillsConfig::from_agent_vars(Some(&vars(serde_json::json!({
            "hive.writing-hive-skills": false
        }))));
        assert!(!config.is_default_enabled("hive.writing-hive-skills"));
    }

    // Parity: tests/test_default_skills.py::TestSkillsConfig::test_get_default_overrides_returns_arbitrary_keys
    #[test]
    fn overrides_keep_arbitrary_keys() {
        let config = SkillsConfig::from_agent_vars(Some(&vars(serde_json::json!({
            "hive.browser-automation": {"enabled": true, "custom_knob": 7}
        }))));
        let overrides = config.get_default_overrides("hive.browser-automation");
        assert_eq!(overrides.len(), 1);
        assert_eq!(overrides["custom_knob"], 7);
        assert!(config.get_default_overrides("unknown").is_empty());
    }

    // Parity: tests/test_default_skills.py::TestSkillsConfig::test_from_agent_vars_none_inputs
    #[test]
    fn none_input_is_empty() {
        let config = SkillsConfig::from_agent_vars(None);
        assert!(config.default_skills.is_empty());
        assert!(!config.all_defaults_disabled);
    }

    #[test]
    fn non_mapping_and_non_bool_entries_are_ignored() {
        let config = SkillsConfig::from_agent_vars(Some(&vars(serde_json::json!({
            "stringy": "yes",
            "number": 3,
            "_all": "no"
        }))));
        assert!(config.default_skills.is_empty());
        assert!(!config.all_defaults_disabled);
    }

    #[test]
    fn enabled_non_bool_uses_python_truthiness() {
        let config = SkillsConfig::from_agent_vars(Some(&vars(serde_json::json!({
            "off-zero": {"enabled": 0},
            "off-empty": {"enabled": ""},
            "on-text": {"enabled": "false"}
        }))));
        assert!(!config.is_default_enabled("off-zero"));
        assert!(!config.is_default_enabled("off-empty"));
        // A non-empty string is truthy in Python (and in the Go port).
        assert!(config.is_default_enabled("on-text"));
    }
}
