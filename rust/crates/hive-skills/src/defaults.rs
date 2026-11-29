//! DefaultSkillManager — load and configure the bundled default skills.
//!
//! Trace: DATA-07. Parity: `framework/skills/defaults.py`.
//!
//! Default skills are discovered through the framework scope and rendered by
//! the catalog (progressive disclosure); this manager keeps the upstream
//! config, status lines and placeholder-substitution contract.

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde_json::{Map, Value};

use crate::bundled;
use crate::config::SkillsConfig;
use crate::models::ParsedSkill;
use crate::parser::parse_skill_md;
use crate::pyutil::py_str_json;

/// Ordered default skills (name → directory).
pub const DEFAULT_SKILL_REGISTRY: &[(&str, &str)] = &[
    ("hive.writing-hive-skills", "writing-hive-skills"),
    ("hive.browser-automation", "browser-automation"),
    ("hive.pdf", "pdf"),
];

/// Shared buffer keys default skills used to read/write. None remain.
pub const DATA_BUFFER_KEYS: &[&str] = &[];

/// Static `{{placeholder}}` defaults per skill (upstream `_SKILL_DEFAULTS`);
/// currently empty.
fn skill_defaults(_skill_name: &str) -> Map<String, Value> {
    Map::new()
}

/// Loads, configures and renders the bundled default skills.
#[derive(Debug)]
pub struct DefaultSkillManager {
    config: SkillsConfig,
    skills: BTreeMap<String, ParsedSkill>,
    order: Vec<String>,
    loaded: bool,
    error_count: usize,
    /// Test/host override for the bundled `_default_skills` directory.
    pub skills_dir: Option<PathBuf>,
}

impl DefaultSkillManager {
    pub fn new(config: Option<SkillsConfig>) -> Self {
        Self {
            config: config.unwrap_or_default(),
            skills: BTreeMap::new(),
            order: Vec::new(),
            loaded: false,
            error_count: 0,
            skills_dir: None,
        }
    }

    /// Build a manager reading from an explicit `_default_skills` directory.
    pub fn with_skills_dir(config: Option<SkillsConfig>, skills_dir: PathBuf) -> Self {
        let mut manager = Self::new(config);
        manager.skills_dir = Some(skills_dir);
        manager
    }

    /// Load all enabled default skill SKILL.md files (idempotent).
    pub fn load(&mut self) {
        if self.loaded {
            return;
        }
        let mut error_count = 0;
        for (skill_name, dir_name) in DEFAULT_SKILL_REGISTRY {
            if !self.config.is_default_enabled(skill_name) {
                continue;
            }
            let Some(base) = self.default_skills_dir() else {
                error_count += 1;
                continue;
            };
            let skill_path = base.join(dir_name).join("SKILL.md");
            if !skill_path.is_file() {
                error_count += 1;
                continue;
            }
            let Some(parsed) = parse_skill_md(&skill_path, "framework") else {
                error_count += 1;
                continue;
            };
            if !self.skills.contains_key(*skill_name) {
                self.order.push((*skill_name).to_string());
            }
            self.skills.insert((*skill_name).to_string(), parsed);
        }
        self.loaded = true;
        self.error_count = error_count;
    }

    /// Combined operational-protocols block, or an empty string.
    pub fn build_protocols_prompt(&self) -> String {
        if self.skills.is_empty() {
            return String::new();
        }
        let mut parts = vec!["## Operational Protocols\n".to_string()];
        for (skill_name, _) in DEFAULT_SKILL_REGISTRY {
            let Some(skill) = self.skills.get(*skill_name) else {
                continue;
            };
            let overrides = self.config.get_default_overrides(skill_name);
            parts.push(apply_placeholder_overrides(
                skill_name,
                &skill.body,
                &overrides,
            ));
        }
        if parts.len() <= 1 {
            return String::new();
        }
        parts.join("\n\n")
    }

    /// Startup lines a host logger emits (upstream `log_active_skills`).
    pub fn startup_lines(&self) -> Vec<String> {
        let mut lines = Vec::new();
        if self.skills.is_empty() {
            lines.push("Default skills: all disabled".to_string());
        }
        for (skill_name, _) in DEFAULT_SKILL_REGISTRY {
            if self.skills.contains_key(*skill_name) {
                let overrides = self.config.get_default_overrides(skill_name);
                let status = if overrides.is_empty() {
                    "loaded".to_string()
                } else {
                    format!("loaded overrides={}", python_dict_repr(&overrides))
                };
                lines.push(format!(
                    "skill_startup name={skill_name} scope=framework status={status}"
                ));
            } else if !self.config.is_default_enabled(skill_name) {
                lines.push(format!(
                    "skill_startup name={skill_name} scope=framework status=disabled"
                ));
            } else {
                lines.push(format!(
                    "skill_startup name={skill_name} scope=framework status=error"
                ));
            }
        }
        let active: Vec<String> = DEFAULT_SKILL_REGISTRY
            .iter()
            .filter_map(|(skill_name, _)| {
                self.skills.get(*skill_name)?;
                let overrides = self.config.get_default_overrides(skill_name);
                Some(if overrides.is_empty() {
                    (*skill_name).to_string()
                } else {
                    format!("{skill_name} ({})", python_dict_repr(&overrides))
                })
            })
            .collect();
        if !active.is_empty() {
            lines.push(format!("Default skills active: {}", active.join(", ")));
        }
        let total = DEFAULT_SKILL_REGISTRY.len();
        let active_count = self.skills.len();
        let disabled_count = total.saturating_sub(active_count + self.error_count);
        lines.push(format!(
            "Skills: {total} default ({active_count} active, {disabled_count} disabled, {} error)",
            self.error_count
        ));
        lines
    }

    pub fn active_skill_names(&self) -> Vec<String> {
        self.order.clone()
    }

    pub fn active_skills(&self) -> BTreeMap<String, ParsedSkill> {
        self.skills.clone()
    }

    pub fn error_count(&self) -> usize {
        self.error_count
    }

    /// The manager's default-skills directory, if one is resolvable.
    pub fn default_skills_dir(&self) -> Option<PathBuf> {
        if let Some(dir) = &self.skills_dir {
            return Some(dir.clone());
        }
        let root = bundled::cache_root()?;
        bundled::ensure_bundled(&root)
            .ok()
            .map(|dirs| dirs.default_skills)
    }

    /// Mark the manager as loaded without touching the filesystem (tests).
    pub fn set_loaded(&mut self, loaded: bool) {
        self.loaded = loaded;
    }
}

fn apply_placeholder_overrides(
    skill_name: &str,
    body: &str,
    overrides: &Map<String, Value>,
) -> String {
    let mut values = skill_defaults(skill_name);
    for (key, value) in overrides {
        values.insert(key.clone(), value.clone());
    }
    let mut keys: Vec<&String> = values.keys().collect();
    keys.sort();
    let mut body = body.to_string();
    for key in keys {
        let placeholder = format!("{{{{{key}}}}}");
        body = body.replace(&placeholder, &py_str_json(&values[key]));
    }
    body
}

fn python_dict_repr(values: &Map<String, Value>) -> String {
    let mut keys: Vec<&String> = values.keys().collect();
    keys.sort();
    let parts: Vec<String> = keys
        .into_iter()
        .map(|key| {
            let rendered = match &values[key] {
                Value::String(text) => format!("'{text}'"),
                other => py_str_json(other),
            };
            format!("'{key}': {rendered}")
        })
        .collect();
    format!("{{{}}}", parts.join(", "))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn bundled_dir() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let dirs = bundled::ensure_bundled(&dir.path().join("bundled")).unwrap();
        (dir, dirs.default_skills)
    }

    // Parity: tests/test_default_skills.py::TestDefaultSkillFiles::test_skill_parses
    #[test]
    fn bundled_defaults_parse() {
        let (_dir, skills_dir) = bundled_dir();
        for (name, dir_name) in DEFAULT_SKILL_REGISTRY {
            let parsed = parse_skill_md(&skills_dir.join(dir_name).join("SKILL.md"), "framework")
                .unwrap_or_else(|| panic!("failed to parse {name}"));
            assert_eq!(parsed.name, *name);
            assert!(!parsed.description.is_empty());
            assert!(!parsed.body.is_empty());
            assert_eq!(parsed.source_scope, "framework");
        }
    }

    // Parity: tests/test_default_skills.py::TestDefaultSkillManager::test_load_all_defaults
    #[test]
    fn load_all_defaults() {
        let (_dir, skills_dir) = bundled_dir();
        let mut manager = DefaultSkillManager::with_skills_dir(None, skills_dir);
        manager.load();
        assert_eq!(
            manager.active_skill_names().len(),
            DEFAULT_SKILL_REGISTRY.len()
        );
        for (name, _) in DEFAULT_SKILL_REGISTRY {
            assert!(manager.active_skills().contains_key(*name));
        }
    }

    // Parity: tests/test_default_skills.py::TestDefaultSkillManager::test_load_idempotent
    #[test]
    fn load_is_idempotent() {
        let (_dir, skills_dir) = bundled_dir();
        let mut manager = DefaultSkillManager::with_skills_dir(None, skills_dir);
        manager.load();
        let first = manager.active_skills();
        manager.load();
        assert_eq!(first.len(), manager.active_skills().len());
    }

    // Parity: tests/test_default_skills.py::TestDefaultSkillManager::test_build_protocols_prompt
    #[test]
    fn protocols_prompt_contains_bodies() {
        let (_dir, skills_dir) = bundled_dir();
        let mut manager = DefaultSkillManager::with_skills_dir(None, skills_dir);
        manager.load();
        let prompt = manager.build_protocols_prompt();
        assert!(prompt.starts_with("## Operational Protocols"));
        for (name, _) in DEFAULT_SKILL_REGISTRY {
            let skill = &manager.active_skills()[*name];
            let prefix: String = skill.body.chars().take(20).collect();
            assert!(
                prompt.contains(&prefix),
                "prompt missing body prefix for {name}"
            );
        }
    }

    // Parity: tests/test_default_skills.py::TestDefaultSkillManager::test_protocols_prompt_empty_when_all_disabled
    #[test]
    fn protocols_prompt_empty_when_all_disabled() {
        let (_dir, skills_dir) = bundled_dir();
        let mut config = SkillsConfig::new();
        config.all_defaults_disabled = true;
        let mut manager = DefaultSkillManager::with_skills_dir(Some(config), skills_dir);
        manager.load();
        assert_eq!(manager.build_protocols_prompt(), "");
        assert!(manager.active_skill_names().is_empty());
    }

    // Parity: tests/test_default_skills.py::TestDefaultSkillManager::test_disable_single_skill
    #[test]
    fn disable_single_skill() {
        let (_dir, skills_dir) = bundled_dir();
        let config = SkillsConfig::from_agent_vars(Some(
            serde_json::json!({"hive.writing-hive-skills": {"enabled": false}})
                .as_object()
                .unwrap(),
        ));
        let mut manager = DefaultSkillManager::with_skills_dir(Some(config), skills_dir);
        manager.load();
        assert!(
            !manager
                .active_skill_names()
                .contains(&"hive.writing-hive-skills".to_string())
        );
        assert_eq!(
            manager.active_skill_names().len(),
            DEFAULT_SKILL_REGISTRY.len() - 1
        );
    }

    // Parity: tests/test_default_skills.py::TestDefaultSkillManager::test_log_active_skills
    #[test]
    fn startup_lines_report_active_skills() {
        let (_dir, skills_dir) = bundled_dir();
        let mut manager = DefaultSkillManager::with_skills_dir(None, skills_dir);
        manager.load();
        let lines = manager.startup_lines();
        assert!(
            lines
                .iter()
                .any(|line| line.starts_with("Default skills active:"))
        );
        assert!(lines.iter().any(|line| {
            line.contains("skill_startup name=hive.pdf scope=framework status=loaded")
        }));
    }

    // Parity: tests/test_default_skills.py::TestDefaultSkillManager::test_log_all_disabled
    #[test]
    fn startup_lines_report_all_disabled() {
        let (_dir, skills_dir) = bundled_dir();
        let mut config = SkillsConfig::new();
        config.all_defaults_disabled = true;
        let mut manager = DefaultSkillManager::with_skills_dir(Some(config), skills_dir);
        manager.load();
        assert!(
            manager
                .startup_lines()
                .iter()
                .any(|line| line.contains("all disabled"))
        );
    }

    // Parity-exempt: the summary counter log line has no pytest counterpart.
    #[test]
    fn startup_summary_counts() {
        let (_dir, skills_dir) = bundled_dir();
        let config = SkillsConfig::from_agent_vars(Some(
            serde_json::json!({
                "hive.writing-hive-skills": {"enabled": false},
                "hive.browser-automation": {"enabled": true, "custom_knob": 7}
            })
            .as_object()
            .unwrap(),
        ));
        let mut manager = DefaultSkillManager::with_skills_dir(Some(config), skills_dir);
        manager.load();
        let lines = manager.startup_lines();
        assert!(
            lines
                .iter()
                .any(|line| line == "Skills: 3 default (2 active, 1 disabled, 0 error)")
        );
        assert!(lines.iter().any(|line| line
            == "skill_startup name=hive.browser-automation scope=framework status=loaded overrides={'custom_knob': 7}"));
    }

    #[test]
    fn placeholder_overrides_are_substituted() {
        let overrides = serde_json::json!({"name": "Ava", "count": 2})
            .as_object()
            .unwrap()
            .clone();
        let body = apply_placeholder_overrides(
            "demo",
            "Hi {{name}}, {{count}} items, {{name}}.",
            &overrides,
        );
        assert_eq!(body, "Hi Ava, 2 items, Ava.");
    }

    #[test]
    fn missing_skill_directory_counts_errors() {
        let dir = tempfile::tempdir().unwrap();
        let mut manager = DefaultSkillManager::with_skills_dir(None, dir.path().to_path_buf());
        manager.load();
        assert!(manager.active_skill_names().is_empty());
        assert_eq!(manager.error_count(), DEFAULT_SKILL_REGISTRY.len());
    }

    #[test]
    fn default_skills_dir_prefers_explicit_override() {
        let dir = tempfile::tempdir().unwrap();
        let manager = DefaultSkillManager::with_skills_dir(None, dir.path().to_path_buf());
        assert_eq!(manager.default_skills_dir().as_deref(), Some(dir.path()));
        let _ = fs::metadata(dir.path()).unwrap();
    }
}
