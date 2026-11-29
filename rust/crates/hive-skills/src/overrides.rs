//! Per-scope skill override store (upstream `overrides.py`).
//!
//! Trace: DATA-07. Records the user's per-queen decisions about which skills
//! are enabled, who created them (provenance), and parameter tweaks. The file
//! is created lazily; a missing or corrupt file behaves like an empty store.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use chrono::{DateTime, FixedOffset};
use serde_json::{Map, Value};

use crate::pyutil::{
    json_as_int, json_truthy, parse_python_iso, python_isoformat, utc_now as py_utc_now,
};

pub const SCHEMA_VERSION: i64 = 1;

/// Where a skill came from.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Provenance {
    #[default]
    Framework,
    Preset,
    UserDropped,
    UserUiCreated,
    QueenCreated,
    LearnedRuntime,
    ProjectDropped,
    Other,
}

impl Provenance {
    pub const ALL: [Provenance; 8] = [
        Provenance::Framework,
        Provenance::Preset,
        Provenance::UserDropped,
        Provenance::UserUiCreated,
        Provenance::QueenCreated,
        Provenance::LearnedRuntime,
        Provenance::ProjectDropped,
        Provenance::Other,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Provenance::Framework => "framework",
            Provenance::Preset => "preset",
            Provenance::UserDropped => "user_dropped",
            Provenance::UserUiCreated => "user_ui_created",
            Provenance::QueenCreated => "queen_created",
            Provenance::LearnedRuntime => "learned_runtime",
            Provenance::ProjectDropped => "project_dropped",
            Provenance::Other => "other",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|provenance| provenance.as_str() == raw)
    }
}

impl std::fmt::Display for Provenance {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// Per-skill override record inside a scope's store.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct OverrideEntry {
    pub enabled: Option<bool>,
    pub provenance: Provenance,
    pub trust: Option<String>,
    pub param_overrides: Map<String, Value>,
    pub notes: Option<String>,
    pub created_at: Option<DateTime<FixedOffset>>,
    pub created_by: Option<String>,
}

impl OverrideEntry {
    /// JSON object with upstream's key order.
    pub fn to_value(&self) -> Value {
        let mut out = Map::new();
        out.insert(
            "provenance".to_string(),
            Value::String(self.provenance.as_str().to_string()),
        );
        if let Some(enabled) = self.enabled {
            out.insert("enabled".to_string(), Value::Bool(enabled));
        }
        if let Some(trust) = &self.trust {
            out.insert("trust".to_string(), Value::String(trust.clone()));
        }
        if !self.param_overrides.is_empty() {
            out.insert(
                "param_overrides".to_string(),
                Value::Object(self.param_overrides.clone()),
            );
        }
        if let Some(notes) = &self.notes {
            out.insert("notes".to_string(), Value::String(notes.clone()));
        }
        if let Some(created_at) = self.created_at {
            out.insert(
                "created_at".to_string(),
                Value::String(python_isoformat(created_at)),
            );
        }
        if let Some(created_by) = &self.created_by {
            out.insert("created_by".to_string(), Value::String(created_by.clone()));
        }
        Value::Object(out)
    }

    /// Parse one entry, coercing fields exactly as the Python reader does.
    pub fn from_value(raw: &Value) -> Self {
        let Some(map) = raw.as_object() else {
            return Self::default();
        };
        let provenance = map
            .get("provenance")
            .filter(|value| json_truthy(value))
            .map(crate::pyutil::py_str_json)
            .and_then(|text| Provenance::parse(&text))
            .unwrap_or(Provenance::Framework);
        let enabled = map.get("enabled").and_then(Value::as_bool);
        let trust = map.get("trust").and_then(Value::as_str).map(str::to_string);
        let param_overrides = map
            .get("param_overrides")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        let notes = map.get("notes").and_then(Value::as_str).map(str::to_string);
        let created_at = map
            .get("created_at")
            .and_then(Value::as_str)
            .and_then(parse_python_iso);
        let created_by = map
            .get("created_by")
            .and_then(Value::as_str)
            .map(str::to_string);
        Self {
            enabled,
            provenance,
            trust,
            param_overrides,
            notes,
            created_at,
            created_by,
        }
    }
}

/// Persistent per-scope override file.
#[derive(Clone, Debug)]
pub struct SkillOverrideStore {
    pub path: PathBuf,
    pub scope_label: String,
    pub version: i64,
    pub all_defaults_disabled: bool,
    pub overrides: BTreeMap<String, OverrideEntry>,
    pub deleted_ui_skills: BTreeSet<String>,
}

impl SkillOverrideStore {
    /// An empty store at `path`.
    pub fn empty(path: impl Into<PathBuf>, scope_label: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            scope_label: scope_label.into(),
            version: SCHEMA_VERSION,
            all_defaults_disabled: false,
            overrides: BTreeMap::new(),
            deleted_ui_skills: BTreeSet::new(),
        }
    }

    /// Load the store from disk; absent or corrupt files become empty stores.
    pub fn load(path: &Path, scope_label: &str) -> Self {
        let mut store = Self::empty(path, scope_label);
        let Ok(text) = fs::read_to_string(path) else {
            return store;
        };
        let Ok(Value::Object(raw)) = serde_json::from_str::<Value>(&text) else {
            return store;
        };
        if let Some(version) = raw.get("version") {
            store.version = json_as_int(version, SCHEMA_VERSION);
        }
        if let Some(flag) = raw.get("all_defaults_disabled") {
            store.all_defaults_disabled = json_truthy(flag);
        }
        if let Some(Value::Object(overrides)) = raw.get("overrides") {
            for (name, entry) in overrides {
                if entry.is_object() {
                    store
                        .overrides
                        .insert(name.clone(), OverrideEntry::from_value(entry));
                }
            }
        }
        if let Some(Value::Array(deleted)) = raw.get("deleted_ui_skills") {
            for item in deleted {
                if let Some(name) = item.as_str() {
                    store.deleted_ui_skills.insert(name.to_string());
                }
            }
        }
        store
    }

    /// Insert or replace an entry; lifts any tombstone for the name.
    pub fn upsert(&mut self, skill_name: &str, entry: OverrideEntry) {
        self.overrides.insert(skill_name.to_string(), entry);
        self.deleted_ui_skills.remove(skill_name);
    }

    /// Toggle enabled without rewriting other fields.
    pub fn set_enabled(&mut self, skill_name: &str, enabled: bool, provenance: Option<Provenance>) {
        let entry = self
            .overrides
            .entry(skill_name.to_string())
            .or_insert_with(|| OverrideEntry {
                provenance: provenance.unwrap_or_default(),
                ..OverrideEntry::default()
            });
        entry.enabled = Some(enabled);
        if let Some(provenance) = provenance {
            entry.provenance = provenance;
        }
    }

    /// Drop an entry; optionally leave a tombstone so stale files stay hidden.
    pub fn remove(&mut self, skill_name: &str, tombstone: bool) {
        self.overrides.remove(skill_name);
        if tombstone {
            self.deleted_ui_skills.insert(skill_name.to_string());
        }
    }

    /// Whether this scope's override force-disables the skill.
    pub fn is_disabled(&self, skill_name: &str, default_enabled: bool) -> bool {
        if self.all_defaults_disabled && default_enabled {
            if let Some(entry) = self.overrides.get(skill_name)
                && entry.enabled == Some(true)
            {
                return false;
            }
            return true;
        }
        match self.overrides.get(skill_name) {
            None => !default_enabled,
            Some(entry) => match entry.enabled {
                None => !default_enabled,
                Some(enabled) => !enabled,
            },
        }
    }

    pub fn effective_enabled(&self, skill_name: &str, default_enabled: bool) -> bool {
        !self.is_disabled(skill_name, default_enabled)
    }

    pub fn get(&self, skill_name: &str) -> Option<&OverrideEntry> {
        self.overrides.get(skill_name)
    }

    /// Atomic write: create parent dirs, write pretty JSON, rename over.
    pub fn save(&self) -> std::io::Result<()> {
        let mut overrides = Map::new();
        for (name, entry) in &self.overrides {
            overrides.insert(name.clone(), entry.to_value());
        }
        let mut payload = Map::new();
        payload.insert("version".to_string(), Value::from(self.version));
        payload.insert(
            "all_defaults_disabled".to_string(),
            Value::Bool(self.all_defaults_disabled),
        );
        payload.insert("overrides".to_string(), Value::Object(overrides));
        if !self.deleted_ui_skills.is_empty() {
            payload.insert(
                "deleted_ui_skills".to_string(),
                Value::Array(
                    self.deleted_ui_skills
                        .iter()
                        .map(|name| Value::String(name.clone()))
                        .collect(),
                ),
            );
        }
        let data =
            serde_json::to_vec_pretty(&Value::Object(payload)).map_err(std::io::Error::other)?;
        hive_foundation::atomicfs::write_file(&self.path, &data, Some(0o644))
    }
}

/// Single source of truth for override timestamps.
pub fn utc_now() -> DateTime<FixedOffset> {
    py_utc_now()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_path() -> PathBuf {
        tempfile::tempdir()
            .unwrap()
            .path()
            .join("skills_overrides.json")
    }

    // Parity: tests/test_skill_overrides.py::TestSkillOverrideStore::test_load_missing_returns_empty
    #[test]
    fn load_missing_is_empty() {
        let store = SkillOverrideStore::load(&temp_path(), "queen:x");
        assert!(store.overrides.is_empty());
        assert!(!store.all_defaults_disabled);
    }

    // Parity: tests/test_skill_overrides.py::TestSkillOverrideStore::test_upsert_and_save_roundtrip
    #[test]
    fn upsert_save_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("skills_overrides.json");
        let mut store = SkillOverrideStore::load(&path, "queen:x");
        store.upsert(
            "foo",
            OverrideEntry {
                enabled: Some(false),
                provenance: Provenance::Framework,
                created_at: Some(
                    DateTime::parse_from_rfc3339("2026-04-21T00:00:00+00:00").unwrap(),
                ),
                created_by: Some("user".to_string()),
                ..OverrideEntry::default()
            },
        );
        store.save().unwrap();

        let raw: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(raw["version"], 1);
        assert_eq!(raw["overrides"]["foo"]["enabled"], false);
        assert_eq!(raw["overrides"]["foo"]["provenance"], "framework");
        assert_eq!(
            raw["overrides"]["foo"]["created_at"],
            "2026-04-21T00:00:00+00:00"
        );

        let again = SkillOverrideStore::load(&path, "queen:x");
        assert_eq!(again.get("foo").unwrap().enabled, Some(false));
    }

    // Parity: tests/test_skill_overrides.py::TestSkillOverrideStore::test_tombstone_survives_reload
    #[test]
    fn tombstone_survives_reload() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("skills_overrides.json");
        let mut store = SkillOverrideStore::load(&path, "queen:x");
        store.upsert(
            "foo",
            OverrideEntry {
                enabled: Some(true),
                provenance: Provenance::UserUiCreated,
                ..OverrideEntry::default()
            },
        );
        store.remove("foo", true);
        store.save().unwrap();
        let again = SkillOverrideStore::load(&path, "queen:x");
        assert!(again.deleted_ui_skills.contains("foo"));
        assert!(again.get("foo").is_none());
    }

    // Parity: tests/test_skill_overrides.py::TestSkillOverrideStore::test_corrupt_file_loads_empty
    #[test]
    fn corrupt_file_loads_empty() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("skills_overrides.json");
        fs::write(&path, "{not valid json").unwrap();
        assert!(
            SkillOverrideStore::load(&path, "queen:x")
                .overrides
                .is_empty()
        );
    }

    // Parity-exempt: the is_disabled master-switch precedence has no pytest.
    #[test]
    fn is_disabled_semantics() {
        let mut store = SkillOverrideStore::empty(temp_path(), "queen:x");
        assert!(store.is_disabled("missing", false));
        assert!(!store.is_disabled("missing", true));

        store.set_enabled("off", false, None);
        assert!(store.is_disabled("off", true));
        store.set_enabled("on", true, None);
        assert!(!store.is_disabled("on", false));

        store.all_defaults_disabled = true;
        assert!(store.is_disabled("another", true));
        assert!(!store.is_disabled("on", true));
        assert!(!store.effective_enabled("another", true));
    }

    // Parity-exempt: tombstone lifting on upsert.
    #[test]
    fn upsert_lifts_tombstone() {
        let mut store = SkillOverrideStore::empty(temp_path(), "queen:x");
        store.remove("foo", true);
        store.upsert(
            "foo",
            OverrideEntry {
                enabled: Some(true),
                ..OverrideEntry::default()
            },
        );
        assert!(!store.deleted_ui_skills.contains("foo"));
    }

    // Parity-exempt: EntryFromDict type coercion (mirrors the Go port's test).
    #[test]
    fn entry_from_value_coerces_types() {
        let entry = OverrideEntry::from_value(&serde_json::json!({
            "enabled": "yes",
            "provenance": "nonsense",
            "param_overrides": {"depth": 3},
            "created_at": "2026-04-21T00:00:00+00:00"
        }));
        assert_eq!(entry.enabled, None);
        assert_eq!(entry.provenance, Provenance::Framework);
        assert_eq!(entry.param_overrides["depth"], 3);
        assert!(entry.created_at.is_some());
    }

    // Parity: overrides.py::OverrideEntry.to_dict — datetime.isoformat() writes
    // a numeric offset ("+00:00"), never RFC3339's "Z".
    #[test]
    fn created_at_uses_python_offset() {
        let entry = OverrideEntry {
            provenance: Provenance::Framework,
            created_at: Some(DateTime::parse_from_rfc3339("2026-04-21T00:00:00+00:00").unwrap()),
            ..OverrideEntry::default()
        };
        assert_eq!(entry.to_value()["created_at"], "2026-04-21T00:00:00+00:00");
        let entry = OverrideEntry {
            created_at: Some(
                DateTime::parse_from_rfc3339("2026-04-21T00:00:00.123456+00:00").unwrap(),
            ),
            ..entry
        };
        assert_eq!(
            entry.to_value()["created_at"],
            "2026-04-21T00:00:00.123456+00:00"
        );
    }

    #[test]
    fn save_sorts_overrides_and_deleted_names() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("o.json");
        let mut store = SkillOverrideStore::empty(&path, "queen:x");
        for name in ["b", "a"] {
            store.upsert(
                name,
                OverrideEntry {
                    enabled: Some(true),
                    ..OverrideEntry::default()
                },
            );
        }
        store.deleted_ui_skills.insert("z".to_string());
        store.deleted_ui_skills.insert("y".to_string());
        store.save().unwrap();
        let text = fs::read_to_string(&path).unwrap();
        let a = text.find("\"a\"").unwrap();
        let b = text.find("\"b\"").unwrap();
        assert!(a < b);
        let y = text.find("\"y\"").unwrap();
        let z = text.find("\"z\"").unwrap();
        assert!(y < z);
    }
}
