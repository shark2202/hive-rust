//! Per-colony `metadata.json` and worker-profile persistence.
//!
//! Trace: RT-12. Parity: `framework/host/colony_metadata.py` and
//! `framework/host/worker_profiles.py`. Reference:
//! `go_hive/go-hive/internal/colony/worker_profiles.go`.
//!
//! Layout::
//!
//! ```text
//! {colonies}/{colony_id}/
//!     metadata.json                 # provenance + worker_profiles
//!     worker.json                   # legacy / "default" profile
//!     profiles/{name}/worker.json   # named profiles
//! ```

use std::fs;
use std::path::{Path, PathBuf};

use hive_foundation::atomicfs;
use hive_home::Home;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::error::MetadataError;

/// Name of the always-present fallback profile.
pub const DEFAULT_PROFILE_NAME: &str = "default";

/// Path to a colony's `metadata.json`.
pub fn colony_metadata_path(home: &Home, colony_id: &str) -> PathBuf {
    home.colonies_dir().join(colony_id).join("metadata.json")
}

/// Load a colony's metadata; missing or malformed reads as `{}`.
pub fn load_colony_metadata(home: &Home, colony_id: &str) -> Map<String, Value> {
    let path = colony_metadata_path(home, colony_id);
    let Ok(bytes) = fs::read(&path) else {
        return Map::new();
    };
    match serde_json::from_slice::<Value>(&bytes) {
        Ok(Value::Object(map)) => map,
        _ => Map::new(),
    }
}

/// Shallow-merge `updates` into `metadata.json` and persist atomically.
///
/// Raises [`MetadataError::ColonyNotFound`] when the colony directory is
/// missing (upstream `FileNotFoundError`).
pub fn update_colony_metadata(
    home: &Home,
    colony_id: &str,
    updates: &Map<String, Value>,
) -> Result<Map<String, Value>, MetadataError> {
    let path = colony_metadata_path(home, colony_id);
    if !path.parent().map(Path::is_dir).unwrap_or(false) {
        return Err(MetadataError::ColonyNotFound(colony_id.to_string()));
    }
    let mut data = if path.exists() {
        load_colony_metadata(home, colony_id)
    } else {
        Map::new()
    };
    for (key, value) in updates {
        data.insert(key.clone(), value.clone());
    }
    atomicfs::write_json(&path, &Value::Object(data.clone()), None)?;
    Ok(data)
}

/// Names of every colony with a `metadata.json` on disk, sorted.
pub fn list_colony_ids(home: &Home) -> Vec<String> {
    let root = home.colonies_dir();
    let Ok(entries) = fs::read_dir(&root) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false))
        .filter(|entry| entry.path().join("metadata.json").exists())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// Whether an on-disk colony is flagged `deleted` in its metadata.
pub fn is_colony_soft_deleted(home: &Home, colony_id: &str) -> bool {
    load_colony_metadata(home, colony_id)
        .get("deleted")
        .is_some_and(|value| crate::config::py_truthy(Some(value)))
}

/// Park a soft-deleted colony's directories under a unique dotted name.
///
/// Returns the parked name, or `None` when the colony is absent or still live.
pub fn vacate_soft_deleted_colony(
    home: &Home,
    colony_id: &str,
) -> Result<Option<String>, MetadataError> {
    if !is_colony_soft_deleted(home, colony_id) {
        return Ok(None);
    }
    let colonies_root = home.colonies_dir();
    let agents_root = home
        .colonies_dir()
        .parent()
        .map(|parent| parent.join("agents"));
    let mut index = 1;
    loop {
        let parked = format!("{colony_id}.deleted.{index}");
        let colony_taken = colonies_root.join(&parked).exists();
        let agent_taken = agents_root
            .as_ref()
            .map(|root| root.join(&parked).exists())
            .unwrap_or(false);
        if !colony_taken && !agent_taken {
            break;
        }
        index += 1;
    }
    let parked = format!("{colony_id}.deleted.{index}");
    fs::rename(colonies_root.join(colony_id), colonies_root.join(&parked))?;
    if let Some(agents_root) = agents_root {
        let agent_dir = agents_root.join(colony_id);
        if agent_dir.is_dir() && fs::rename(&agent_dir, agents_root.join(&parked)).is_err() {
            // Roll back the colony move so the pair is never half-parked.
            let _ = fs::rename(colonies_root.join(&parked), colonies_root.join(colony_id));
            return Err(MetadataError::Io(std::io::Error::other(
                "failed to park agent dir",
            )));
        }
    }
    Ok(Some(parked))
}

/// Template for a worker spawned within a colony.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WorkerProfile {
    pub name: String,
    #[serde(default)]
    pub task: String,
    #[serde(default)]
    pub skill_name: String,
    #[serde(default)]
    pub integrations: Map<String, Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub concurrency_hint: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_override: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_filter: Option<Vec<Value>>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub browser_profile: String,
}

impl WorkerProfile {
    /// A bare profile with only a name.
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            task: String::new(),
            skill_name: String::new(),
            integrations: Map::new(),
            concurrency_hint: None,
            prompt_override: None,
            tool_filter: None,
            browser_profile: String::new(),
        }
    }

    /// The default profile (used when a colony declares none).
    pub fn default_profile() -> Self {
        Self::new(DEFAULT_PROFILE_NAME)
    }

    /// Serialize, dropping empty optional fields like upstream `to_dict`.
    pub fn to_dict(&self) -> Map<String, Value> {
        let mut map = Map::new();
        map.insert("name".to_string(), Value::String(self.name.clone()));
        map.insert("task".to_string(), Value::String(self.task.clone()));
        map.insert(
            "skill_name".to_string(),
            Value::String(self.skill_name.clone()),
        );
        map.insert(
            "integrations".to_string(),
            Value::Object(self.integrations.clone()),
        );
        if let Some(hint) = self.concurrency_hint {
            map.insert("concurrency_hint".to_string(), Value::from(hint));
        }
        if let Some(prompt) = &self.prompt_override {
            map.insert("prompt_override".to_string(), Value::String(prompt.clone()));
        }
        if let Some(filter) = &self.tool_filter {
            map.insert("tool_filter".to_string(), Value::Array(filter.clone()));
        }
        if !self.browser_profile.is_empty() {
            map.insert(
                "browser_profile".to_string(),
                Value::String(self.browser_profile.clone()),
            );
        }
        map
    }

    /// Parse a metadata entry, applying upstream defaults and coercions.
    pub fn from_dict(data: &Map<String, Value>) -> Self {
        let name = data
            .get("name")
            .map(value_to_string)
            .unwrap_or_default()
            .trim()
            .to_string();
        let mut integrations = Map::new();
        if let Some(Value::Object(raw)) = data.get("integrations") {
            for (key, value) in raw {
                let provider = key.trim();
                let alias = value_to_string(value).trim().to_string();
                if !provider.is_empty() && !alias.is_empty() {
                    integrations.insert(provider.to_string(), Value::String(alias));
                }
            }
        }
        let concurrency_hint = data.get("concurrency_hint").and_then(|value| {
            let hint = crate::config::py_int(value)?;
            (hint > 0).then_some(hint)
        });
        let prompt_override = match data.get("prompt_override") {
            Some(Value::String(text)) if !text.is_empty() => Some(text.clone()),
            _ => None,
        };
        let tool_filter = match data.get("tool_filter") {
            Some(Value::Array(items)) => Some(items.clone()),
            _ => None,
        };
        let browser_profile = data
            .get("browser_profile")
            .map(value_to_string)
            .unwrap_or_default()
            .trim()
            .to_string();
        Self {
            name,
            task: data.get("task").map(value_to_string).unwrap_or_default(),
            skill_name: data
                .get("skill_name")
                .map(value_to_string)
                .unwrap_or_default(),
            integrations,
            concurrency_hint,
            prompt_override,
            tool_filter,
            browser_profile,
        }
    }
}

/// Python `str()` for metadata scalars: strings as-is, other scalars JSON-form.
fn value_to_string(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null => String::new(),
        Value::Bool(true) => "True".to_string(),
        Value::Bool(false) => "False".to_string(),
        Value::Number(number) => number.to_string(),
        Value::Array(_) | Value::Object(_) => String::new(),
    }
}

/// `_PROFILE_NAME_RE = ^[a-z0-9][a-z0-9_-]{0,63}$`.
pub fn validate_profile_name(name: &str) -> Option<&'static str> {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return Some(INVALID_PROFILE_NAME_MESSAGE);
    };
    if !(first.is_ascii_lowercase() || first.is_ascii_digit()) {
        return Some(INVALID_PROFILE_NAME_MESSAGE);
    }
    let rest: String = chars.collect();
    if rest.len() > 63
        || !rest
            .chars()
            .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '_' || ch == '-')
    {
        return Some(INVALID_PROFILE_NAME_MESSAGE);
    }
    None
}

/// Upstream's validation error text.
pub const INVALID_PROFILE_NAME_MESSAGE: &str = "profile name must be lowercase alphanumeric (with - or _), start with a letter/digit, and be ≤64 characters";

/// Path to a profile's `worker.json`.
pub fn worker_spec_path(home: &Home, colony_id: &str, profile_name: Option<&str>) -> PathBuf {
    let colony_dir = home.colonies_dir().join(colony_id);
    match profile_name {
        None | Some("") | Some(DEFAULT_PROFILE_NAME) => colony_dir.join("worker.json"),
        Some(name) => colony_dir.join("profiles").join(name).join("worker.json"),
    }
}

/// The colony's declared profiles, with the synthetic default fallback.
pub fn list_worker_profiles(home: &Home, colony_id: &str) -> Vec<WorkerProfile> {
    let metadata = load_colony_metadata(home, colony_id);
    let fallback = vec![WorkerProfile::default_profile()];
    let Some(Value::Array(raw)) = metadata.get("worker_profiles") else {
        return fallback;
    };
    if raw.is_empty() {
        return fallback;
    }
    let mut profiles = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    for entry in raw {
        let Value::Object(object) = entry else {
            continue;
        };
        let profile = WorkerProfile::from_dict(object);
        if profile.name.is_empty() || seen.contains(&profile.name) {
            continue;
        }
        if validate_profile_name(&profile.name).is_some() {
            continue;
        }
        seen.push(profile.name.clone());
        profiles.push(profile);
    }
    if profiles.is_empty() {
        fallback
    } else {
        profiles
    }
}

/// Look up one declared profile by name.
pub fn get_worker_profile(
    home: &Home,
    colony_id: &str,
    profile_name: &str,
) -> Option<WorkerProfile> {
    list_worker_profiles(home, colony_id)
        .into_iter()
        .find(|profile| profile.name == profile_name)
}

/// Persist `profiles`, validating names and refusing duplicates/empties.
pub fn save_worker_profiles(
    home: &Home,
    colony_id: &str,
    profiles: &[WorkerProfile],
) -> Result<Vec<WorkerProfile>, MetadataError> {
    if !colony_metadata_path(home, colony_id)
        .parent()
        .map(Path::is_dir)
        .unwrap_or(false)
    {
        return Err(MetadataError::ColonyNotFound(colony_id.to_string()));
    }
    let mut canonical: Vec<WorkerProfile> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    for profile in profiles {
        if validate_profile_name(&profile.name).is_some() {
            return Err(MetadataError::ValueError(
                INVALID_PROFILE_NAME_MESSAGE.to_string(),
            ));
        }
        if seen.contains(&profile.name) {
            return Err(MetadataError::ValueError(format!(
                "duplicate worker profile name: '{}'",
                profile.name
            )));
        }
        seen.push(profile.name.clone());
        canonical.push(profile.clone());
    }
    if canonical.is_empty() {
        canonical.push(WorkerProfile::default_profile());
    }
    let mut updates = Map::new();
    updates.insert(
        "worker_profiles".to_string(),
        Value::Array(
            canonical
                .iter()
                .map(|p| Value::Object(p.to_dict()))
                .collect(),
        ),
    );
    update_colony_metadata(home, colony_id, &updates)?;
    Ok(canonical)
}

/// Insert or replace one profile, preserving siblings.
pub fn upsert_worker_profile(
    home: &Home,
    colony_id: &str,
    profile: WorkerProfile,
) -> Result<Vec<WorkerProfile>, MetadataError> {
    if validate_profile_name(&profile.name).is_some() {
        return Err(MetadataError::ValueError(
            INVALID_PROFILE_NAME_MESSAGE.to_string(),
        ));
    }
    let mut profiles: Vec<WorkerProfile> = list_worker_profiles(home, colony_id)
        .into_iter()
        .filter(|existing| existing.name != profile.name)
        .collect();
    profiles.push(profile);
    save_worker_profiles(home, colony_id, &profiles)
}

/// Remove a profile by name; refuses the default profile.
pub fn delete_worker_profile(
    home: &Home,
    colony_id: &str,
    profile_name: &str,
) -> Result<bool, MetadataError> {
    if profile_name == DEFAULT_PROFILE_NAME {
        return Err(MetadataError::ValueError(
            "cannot delete the default worker profile".to_string(),
        ));
    }
    let existing = list_worker_profiles(home, colony_id);
    let filtered: Vec<WorkerProfile> = existing
        .iter()
        .filter(|profile| profile.name != profile_name)
        .cloned()
        .collect();
    if filtered.len() == existing.len() {
        return Ok(false);
    }
    save_worker_profiles(home, colony_id, &filtered)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tempfile::TempDir;

    fn setup() -> (TempDir, Home, String) {
        let temp = TempDir::new().unwrap_or_else(|error| panic!("temp: {error}"));
        let home = Home::new(temp.path().to_path_buf());
        let colony = "c1".to_string();
        fs::create_dir_all(home.colonies_dir().join(&colony))
            .unwrap_or_else(|error| panic!("mkdir: {error}"));
        (temp, home, colony)
    }

    // Parity: test_colony_metadata.py round-trip.
    #[test]
    fn metadata_roundtrip_and_shallow_merge() {
        let (_temp, home, colony) = setup();
        assert!(load_colony_metadata(&home, &colony).is_empty());
        let mut updates = Map::new();
        updates.insert("queen".to_string(), json!("queen_growth"));
        updates.insert("workers".to_string(), json!(["w1"]));
        let merged = update_colony_metadata(&home, &colony, &updates)
            .unwrap_or_else(|error| panic!("update: {error}"));
        assert_eq!(merged.get("queen"), Some(&json!("queen_growth")));

        let mut second = Map::new();
        second.insert("session".to_string(), json!("s1"));
        update_colony_metadata(&home, &colony, &second)
            .unwrap_or_else(|error| panic!("update: {error}"));
        let loaded = load_colony_metadata(&home, &colony);
        assert_eq!(loaded.get("queen"), Some(&json!("queen_growth")));
        assert_eq!(loaded.get("session"), Some(&json!("s1")));

        assert_eq!(list_colony_ids(&home), vec!["c1".to_string()]);
    }

    #[test]
    fn update_missing_colony_raises_not_found() {
        let (_temp, home, _colony) = setup();
        let error = update_colony_metadata(&home, "missing", &Map::new()).unwrap_err();
        assert_eq!(error.to_string(), "Colony 'missing' not found");
    }

    #[test]
    fn malformed_metadata_reads_empty() {
        let (_temp, home, colony) = setup();
        let path = colony_metadata_path(&home, &colony);
        fs::write(&path, b"{not json").unwrap_or_else(|error| panic!("write: {error}"));
        assert!(load_colony_metadata(&home, &colony).is_empty());
    }

    // Parity: worker_profiles.py
    #[test]
    fn legacy_colony_gets_synthetic_default_profile() {
        let (_temp, home, colony) = setup();
        let profiles = list_worker_profiles(&home, &colony);
        assert_eq!(profiles.len(), 1);
        assert_eq!(profiles[0].name, DEFAULT_PROFILE_NAME);
    }

    #[test]
    fn profile_name_validation_matches_regex() {
        assert!(validate_profile_name("slack-work").is_none());
        assert!(validate_profile_name("a").is_none());
        assert!(validate_profile_name("1abc").is_none());
        assert!(validate_profile_name("").is_some());
        assert!(validate_profile_name("Slack").is_some());
        assert!(validate_profile_name("-abc").is_some());
        assert!(validate_profile_name(&"a".repeat(65)).is_some());
        assert!(validate_profile_name(&"a".repeat(64)).is_none());
    }

    #[test]
    fn save_reload_and_upsert_profiles() {
        let (_temp, home, colony) = setup();
        let mut work = WorkerProfile::new("slack-work");
        work.integrations
            .insert("slack".to_string(), json!("work-workspace"));
        work.browser_profile = "work".to_string();
        work.concurrency_hint = Some(3);
        let mut personal = WorkerProfile::new("slack-personal");
        personal
            .integrations
            .insert("slack".to_string(), json!("personal"));
        let saved = save_worker_profiles(&home, &colony, &[work.clone(), personal.clone()])
            .unwrap_or_else(|error| panic!("save: {error}"));
        assert_eq!(saved.len(), 2);

        let loaded = list_worker_profiles(&home, &colony);
        assert_eq!(loaded.len(), 2);
        let got =
            get_worker_profile(&home, &colony, "slack-work").unwrap_or_else(|| panic!("profile"));
        assert_eq!(
            got.integrations.get("slack"),
            Some(&json!("work-workspace"))
        );
        assert_eq!(got.browser_profile, "work");
        assert_eq!(got.concurrency_hint, Some(3));

        let mut updated = work.clone();
        updated.task = "changed".to_string();
        let after = upsert_worker_profile(&home, &colony, updated)
            .unwrap_or_else(|error| panic!("upsert: {error}"));
        assert_eq!(after.len(), 2);
        assert_eq!(
            get_worker_profile(&home, &colony, "slack-work")
                .map(|profile| profile.task)
                .as_deref(),
            Some("changed")
        );
    }

    #[test]
    fn save_rejects_duplicates_and_empty_falls_back() {
        let (_temp, home, colony) = setup();
        let dup = vec![WorkerProfile::new("a"), WorkerProfile::new("a")];
        let error = save_worker_profiles(&home, &colony, &dup).unwrap_err();
        assert_eq!(error.to_string(), "duplicate worker profile name: 'a'");

        let saved =
            save_worker_profiles(&home, &colony, &[]).unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].name, DEFAULT_PROFILE_NAME);
    }

    #[test]
    fn delete_refuses_default_and_reports_unknown() {
        let (_temp, home, colony) = setup();
        let error = delete_worker_profile(&home, &colony, DEFAULT_PROFILE_NAME).unwrap_err();
        assert_eq!(
            error.to_string(),
            "cannot delete the default worker profile"
        );
        assert!(!delete_worker_profile(&home, &colony, "nope").unwrap_or_else(|e| panic!("{e}")));

        let mut work = WorkerProfile::new("work");
        work.task = "t".to_string();
        upsert_worker_profile(&home, &colony, work).unwrap_or_else(|error| panic!("{error}"));
        assert!(delete_worker_profile(&home, &colony, "work").unwrap_or_else(|e| panic!("{e}")));
        assert!(get_worker_profile(&home, &colony, "work").is_none());
    }

    #[test]
    fn invalid_declared_profiles_are_skipped() {
        let (_temp, home, colony) = setup();
        let mut updates = Map::new();
        updates.insert(
            "worker_profiles".to_string(),
            json!([
                {"name": "Bad Name"},
                {"name": "ok"},
                {"name": "ok", "task": "second"},
                "not-an-object",
            ]),
        );
        update_colony_metadata(&home, &colony, &updates).unwrap_or_else(|error| panic!("{error}"));
        let profiles = list_worker_profiles(&home, &colony);
        assert_eq!(profiles.len(), 1);
        assert_eq!(profiles[0].name, "ok");
        assert_eq!(profiles[0].task, "");
    }

    #[test]
    fn spec_path_uses_default_and_named_layouts() {
        let (_temp, home, colony) = setup();
        let colony_dir = home.colonies_dir().join(&colony);
        assert_eq!(
            worker_spec_path(&home, &colony, None),
            colony_dir.join("worker.json")
        );
        assert_eq!(
            worker_spec_path(&home, &colony, Some(DEFAULT_PROFILE_NAME)),
            colony_dir.join("worker.json")
        );
        assert_eq!(
            worker_spec_path(&home, &colony, Some("work")),
            colony_dir.join("profiles").join("work").join("worker.json")
        );
    }

    #[test]
    fn soft_delete_and_vacate_parks_colony() {
        let (_temp, home, colony) = setup();
        let mut updates = Map::new();
        updates.insert("deleted".to_string(), json!(true));
        update_colony_metadata(&home, &colony, &updates).unwrap_or_else(|error| panic!("{error}"));
        assert!(is_colony_soft_deleted(&home, &colony));
        let parked = vacate_soft_deleted_colony(&home, &colony)
            .unwrap_or_else(|error| panic!("{error}"))
            .unwrap_or_else(|| panic!("parked"));
        assert_eq!(parked, "c1.deleted.1");
        assert!(!home.colonies_dir().join(&colony).exists());
        assert!(home.colonies_dir().join(&parked).exists());
    }

    #[test]
    fn vacate_is_noop_for_live_colony() {
        let (_temp, home, colony) = setup();
        assert_eq!(
            vacate_soft_deleted_colony(&home, &colony).unwrap_or_else(|error| panic!("{error}")),
            None
        );
    }
}
