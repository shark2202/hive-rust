//! `ColonyBinding` resolution and worker-config propagation.
//!
//! Trace: DATA-05. Parity: `framework/host/colony_binding.py`,
//! `framework/host/tracker_db.py::_patch_worker_configs`, and the binding
//! helpers in `framework/tools/tracker_tools.py`
//! (`_binding_from_legacy_context`). Structural reference:
//! `go_hive/go-hive/internal/tracker/{binding,tools}.go`.

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::db::{DbError, ensure_tracker_db};
use crate::pyjson;

/// The binding threaded into an execution context (queen) or `input_data`
/// (worker) so tracker tools know which colony DB they target.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ColonyBinding {
    /// Colony name (the directory name unless an explicit ID was supplied).
    pub name: String,
    /// Colony directory.
    pub dir: PathBuf,
    /// Absolute tracker database path.
    pub tracker_db: PathBuf,
}

impl ColonyBinding {
    /// Build the JSON object upstream stores under `input_data["binding"]`.
    pub fn to_value(&self) -> Value {
        let mut payload = Map::new();
        payload.insert("name".to_string(), Value::String(self.name.clone()));
        payload.insert(
            "dir".to_string(),
            Value::String(self.dir.to_string_lossy().into_owned()),
        );
        payload.insert(
            "tracker_db".to_string(),
            Value::String(self.tracker_db.to_string_lossy().into_owned()),
        );
        Value::Object(payload)
    }
}

/// `ColonyBinding.from_dict` over a JSON `input_data` object.
///
/// Returns `None` for a missing binding, an empty name, or non-string paths —
/// never a partially populated binding.
pub fn binding_from_input_data(input_data: &Map<String, Value>) -> Option<ColonyBinding> {
    let raw = input_data.get("binding")?;
    let object = raw.as_object()?;
    let binding: ColonyBinding = serde_json::from_value(Value::Object(object.clone())).ok()?;
    if binding.name.is_empty() {
        return None;
    }
    Some(binding)
}

fn parent_or_dot(path: &Path) -> PathBuf {
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.to_path_buf(),
        _ => PathBuf::from("."),
    }
}

/// Resolve a binding from a legacy `tracker_db_path` field, provisioning the
/// DB first. A `data/tracker.db` or `tracker/tracker.db` path implies the
/// colony is the grandparent directory.
///
/// Parity: `framework/tools/tracker_tools.py::_binding_from_legacy_context`.
pub fn binding_from_tracker_db_path(
    raw_path: &str,
    colony_id: &str,
) -> Result<Option<ColonyBinding>, DbError> {
    if raw_path.is_empty() {
        return Ok(None);
    }
    let db_path = PathBuf::from(raw_path);
    let mut colony_dir = if db_path.file_name().is_some_and(|name| name == "tracker.db") {
        let parent = parent_or_dot(&db_path);
        match parent.file_name().and_then(|name| name.to_str()) {
            Some("data" | "tracker") => parent_or_dot(&parent),
            _ => parent,
        }
    } else {
        parent_or_dot(&db_path)
    };
    if colony_dir.as_os_str().is_empty() {
        colony_dir = PathBuf::from(".");
    }
    let tracker_db = ensure_tracker_db(&colony_dir)?;
    let name = if colony_id.is_empty() {
        colony_dir
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default()
    } else {
        colony_id.to_string()
    };
    Ok(Some(ColonyBinding {
        name,
        dir: colony_dir,
        tracker_db,
    }))
}

/// Resolve a binding from a colony id under `colonies_root`.
///
/// A missing colony directory yields `Ok(None)` and never creates a shadow
/// colony.
pub fn binding_from_colony_id(
    colonies_root: &Path,
    colony_id: &str,
) -> Result<Option<ColonyBinding>, DbError> {
    if colony_id.is_empty() {
        return Ok(None);
    }
    let colony_dir = colonies_root.join(colony_id);
    if !colony_dir.is_dir() {
        return Ok(None);
    }
    let tracker_db = ensure_tracker_db(&colony_dir)?;
    Ok(Some(ColonyBinding {
        name: colony_id.to_string(),
        dir: colony_dir,
        tracker_db,
    }))
}

/// Build the binding for a known colony directory, provisioning the tracker.
///
/// A missing or non-directory path yields `Ok(None)`: a plain DM session must
/// never fabricate a tracker.
pub fn binding_for_colony_dir(
    colony_dir: &Path,
    colony_id: &str,
) -> Result<Option<ColonyBinding>, DbError> {
    if colony_dir.as_os_str().is_empty() || !colony_dir.is_dir() {
        return Ok(None);
    }
    let (dir, tracker_db) = if colony_dir.is_absolute() {
        (colony_dir.to_path_buf(), ensure_tracker_db(colony_dir)?)
    } else {
        let absolute = std::env::current_dir()
            .map(|cwd| cwd.join(colony_dir))
            .unwrap_or_else(|_| colony_dir.to_path_buf());
        (absolute, ensure_tracker_db(colony_dir)?)
    };
    let name = if colony_id.is_empty() {
        dir.file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default()
    } else {
        colony_id.to_string()
    };
    Ok(Some(ColonyBinding {
        name,
        dir,
        tracker_db,
    }))
}

/// Legacy execution-context fields used when no ambient binding exists.
#[derive(Clone, Debug, Default)]
pub struct ExecutionContext {
    /// Ambient binding, if the caller already resolved one.
    pub binding: Option<ColonyBinding>,
    /// Legacy loose path field.
    pub tracker_db_path: Option<String>,
    /// Legacy colony id field.
    pub colony_id: Option<String>,
    /// Colonies root for `colony_id` resolution.
    pub colonies_root: Option<PathBuf>,
}

/// Resolve in upstream order: ambient binding, then `tracker_db_path`, then
/// `colony_id` under the colonies root.
pub fn resolve_binding(context: &ExecutionContext) -> Result<Option<ColonyBinding>, DbError> {
    if let Some(binding) = &context.binding {
        return Ok(Some(binding.clone()));
    }
    if let Some(raw_path) = context
        .tracker_db_path
        .as_deref()
        .filter(|path| !path.is_empty())
    {
        let colony_id = context.colony_id.as_deref().unwrap_or("");
        if let Some(binding) = binding_from_tracker_db_path(raw_path, colony_id)? {
            return Ok(Some(binding));
        }
    }
    match &context.colonies_root {
        Some(root) => {
            let colony_id = context.colony_id.as_deref().unwrap_or("");
            binding_from_colony_id(root, colony_id)
        }
        None => Ok(None),
    }
}

const LEGACY_INPUT_KEYS: [&str; 4] = ["db_path", "colony_data_dir", "tracker_db_path", "colony_id"];

/// Rewrite each worker config's `input_data` with a fresh binding and strip
/// legacy ProgressDB/loose-path fields. Returns the number of files modified.
///
/// Files without `system_prompt`, non-object JSON, `metadata.json` and
/// `triggers.json` are skipped. An already-patched file is not rewritten, so
/// the mtime stays stable (the upstream idempotency contract).
pub fn patch_worker_configs(colony_dir: &Path, tracker_db_path: &Path) -> usize {
    let Ok(entries) = fs::read_dir(colony_dir) else {
        return 0;
    };
    let mut patched = 0;
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(file_name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if !file_name.ends_with(".json")
            || file_name == "metadata.json"
            || file_name == "triggers.json"
        {
            continue;
        }
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        let Ok(mut data) = serde_json::from_str::<Value>(&text) else {
            continue;
        };
        let Some(object) = data.as_object_mut() else {
            continue;
        };
        if !object.contains_key("system_prompt") {
            continue;
        }
        let mut input_data = object
            .get("input_data")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();

        let binding_payload = Value::Object({
            let mut payload = Map::new();
            payload.insert(
                "name".to_string(),
                Value::String(
                    colony_dir
                        .file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                ),
            );
            payload.insert(
                "dir".to_string(),
                Value::String(colony_dir.to_string_lossy().into_owned()),
            );
            payload.insert(
                "tracker_db".to_string(),
                Value::String(tracker_db_path.to_string_lossy().into_owned()),
            );
            payload
        });

        let mut changed = false;
        if input_data.get("binding") != Some(&binding_payload) {
            input_data.insert("binding".to_string(), binding_payload);
            changed = true;
        }
        for legacy_key in LEGACY_INPUT_KEYS {
            if input_data.remove(legacy_key).is_some() {
                changed = true;
            }
        }
        if !changed {
            continue;
        }
        object.insert("input_data".to_string(), Value::Object(input_data));
        if fs::write(&path, pyjson::pretty(&data)).is_ok() {
            patched += 1;
        }
    }
    patched
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tempfile::TempDir;

    fn worker_colony() -> (TempDir, PathBuf) {
        let temp = TempDir::new().unwrap_or_else(|error| panic!("temp: {error}"));
        let colony = temp.path().join("colony_a");
        fs::create_dir_all(&colony).unwrap_or_else(|error| panic!("mkdir: {error}"));
        (temp, colony)
    }

    // Parity: framework/host/colony_binding.py::ColonyBinding.from_dict
    #[test]
    fn binding_from_input_data_requires_name_and_strings() {
        let data = json!({
            "binding": {"name": "alpha", "dir": "/tmp/alpha", "tracker_db": "/tmp/alpha/tracker/tracker.db"},
            "keep": true,
        });
        let binding = binding_from_input_data(data.as_object().unwrap_or_else(|| panic!("object")))
            .unwrap_or_else(|| panic!("binding"));
        assert_eq!(binding.name, "alpha");
        assert_eq!(binding.dir, PathBuf::from("/tmp/alpha"));

        let empty_name =
            json!({"binding": {"name": "", "dir": "/x", "tracker_db": "/x/tracker.db"}});
        assert!(
            binding_from_input_data(empty_name.as_object().unwrap_or_else(|| panic!("object")))
                .is_none()
        );
        let missing = json!({"binding": null});
        assert!(
            binding_from_input_data(missing.as_object().unwrap_or_else(|| panic!("object")))
                .is_none()
        );
        let not_object = json!({"binding": "alpha"});
        assert!(
            binding_from_input_data(not_object.as_object().unwrap_or_else(|| panic!("object")))
                .is_none()
        );
    }

    // Parity: core/tests/test_tracker_tools.py::test_tracker_sql_create_insert_select
    #[test]
    fn legacy_data_path_maps_to_colony_and_explicit_id_wins() {
        let temp = TempDir::new().unwrap_or_else(|error| panic!("temp: {error}"));
        let colony = temp.path().join("legacy");
        let legacy_db = colony.join("data").join("tracker.db");
        let binding = binding_from_tracker_db_path(legacy_db.to_string_lossy().as_ref(), "")
            .unwrap_or_else(|error| panic!("binding: {error}"))
            .unwrap_or_else(|| panic!("missing binding"));
        assert_eq!(binding.dir, colony);
        assert_eq!(binding.name, "legacy");
        assert_eq!(
            binding
                .tracker_db
                .file_name()
                .and_then(|name| name.to_str()),
            Some("tracker.db")
        );
        assert_eq!(
            binding
                .tracker_db
                .parent()
                .and_then(|path| path.file_name())
                .and_then(|name| name.to_str()),
            Some("tracker")
        );

        let named = binding_from_tracker_db_path(legacy_db.to_string_lossy().as_ref(), "explicit")
            .unwrap_or_else(|error| panic!("binding: {error}"))
            .unwrap_or_else(|| panic!("missing binding"));
        assert_eq!(named.name, "explicit");
    }

    // Parity: core/tests/test_tracker_tools.py::test_resolves_via_colony_id_when_path_missing
    #[test]
    fn colony_id_resolution_never_creates_shadow_dirs() {
        let temp = TempDir::new().unwrap_or_else(|error| panic!("temp: {error}"));
        let root = temp.path().join("colonies");
        let colony = root.join("c1");
        fs::create_dir_all(&colony).unwrap_or_else(|error| panic!("mkdir: {error}"));

        let binding = binding_from_colony_id(&root, "c1")
            .unwrap_or_else(|error| panic!("binding: {error}"))
            .unwrap_or_else(|| panic!("missing binding"));
        assert_eq!(binding.name, "c1");
        assert_eq!(binding.dir, colony);
        assert!(binding.tracker_db.exists());

        assert!(
            binding_from_colony_id(&root, "nope")
                .unwrap_or_else(|error| panic!("binding: {error}"))
                .is_none()
        );
        assert!(!root.join("nope").exists());
    }

    // Parity: framework/tools/tracker_tools.py::_binding_from_legacy_context
    #[test]
    fn context_resolution_prefers_binding_then_path_then_id() {
        let temp = TempDir::new().unwrap_or_else(|error| panic!("temp: {error}"));
        let root = temp.path().join("colonies");
        let colony = root.join("c2");
        fs::create_dir_all(&colony).unwrap_or_else(|error| panic!("mkdir: {error}"));

        let empty = resolve_binding(&ExecutionContext::default())
            .unwrap_or_else(|error| panic!("resolve: {error}"));
        assert!(empty.is_none());

        let by_path = resolve_binding(&ExecutionContext {
            tracker_db_path: Some(
                colony
                    .join("data")
                    .join("tracker.db")
                    .to_string_lossy()
                    .into_owned(),
            ),
            ..ExecutionContext::default()
        })
        .unwrap_or_else(|error| panic!("resolve: {error}"))
        .unwrap_or_else(|| panic!("path binding"));
        assert_eq!(by_path.name, "c2");

        let by_id = resolve_binding(&ExecutionContext {
            colony_id: Some("c2".to_string()),
            colonies_root: Some(root.clone()),
            ..ExecutionContext::default()
        })
        .unwrap_or_else(|error| panic!("resolve: {error}"))
        .unwrap_or_else(|| panic!("id binding"));
        assert_eq!(by_id.name, "c2");

        let ambient = ColonyBinding {
            name: "ambient".to_string(),
            dir: colony.clone(),
            tracker_db: colony.join("tracker").join("tracker.db"),
        };
        let by_ambient = resolve_binding(&ExecutionContext {
            binding: Some(ambient.clone()),
            colony_id: Some("c2".to_string()),
            colonies_root: Some(root),
            ..ExecutionContext::default()
        })
        .unwrap_or_else(|error| panic!("resolve: {error}"));
        assert_eq!(by_ambient, Some(ambient));
    }

    // Parity: core/tests/test_tracker_db.py::test_ensure_tracker_db_patches_existing_worker_config
    #[test]
    fn patch_worker_configs_rewrites_binding_and_strips_legacy_fields() {
        let (_temp, colony) = worker_colony();
        let worker = json!({
            "system_prompt": "do work",
            "input_data": {
                "db_path": "/old/progress.db",
                "colony_data_dir": "/old",
                "tracker_db_path": "/old/tracker.db",
                "colony_id": "colony_a",
                "keep_me": "yes"
            }
        });
        let worker_path = colony.join("worker.json");
        fs::write(
            &worker_path,
            serde_json::to_string(&worker).unwrap_or_default(),
        )
        .unwrap_or_else(|error| panic!("write: {error}"));
        for (name, content) in [
            ("metadata.json", json!({"name": "colony_a"})),
            ("triggers.json", json!({"triggers": []})),
            ("random.json", json!({"no_system_prompt": true})),
            ("broken.json", json!("not an object")),
        ] {
            fs::write(
                colony.join(name),
                serde_json::to_string(&content).unwrap_or_default(),
            )
            .unwrap_or_else(|error| panic!("write: {error}"));
        }

        let db_path = ensure_tracker_db(&colony).unwrap_or_else(|error| panic!("ensure: {error}"));
        let patched: Value = serde_json::from_str(
            &fs::read_to_string(&worker_path).unwrap_or_else(|error| panic!("read: {error}")),
        )
        .unwrap_or_else(|error| panic!("parse: {error}"));
        let input_data = patched["input_data"]
            .as_object()
            .unwrap_or_else(|| panic!("input_data"));
        let binding = input_data["binding"]
            .as_object()
            .unwrap_or_else(|| panic!("binding"));
        assert_eq!(binding["name"], "colony_a");
        assert_eq!(binding["dir"], colony.to_string_lossy().as_ref());
        assert_eq!(binding["tracker_db"], db_path.to_string_lossy().as_ref());
        for legacy in LEGACY_INPUT_KEYS {
            assert!(!input_data.contains_key(legacy), "{legacy} survived");
        }
        assert_eq!(input_data["keep_me"], "yes");

        let metadata = fs::read_to_string(colony.join("metadata.json")).unwrap_or_default();
        assert_eq!(metadata, r#"{"name":"colony_a"}"#);
        let triggers = fs::read_to_string(colony.join("triggers.json")).unwrap_or_default();
        assert_eq!(triggers, r#"{"triggers":[]}"#);

        // Idempotent: a second pass edits nothing.
        assert_eq!(patch_worker_configs(&colony, &db_path), 0);
    }

    // Parity: core/tests/test_tracker_db.py::test_ensure_tracker_db_patches_existing_worker_config
    #[test]
    fn patch_worker_configs_creates_missing_input_data() {
        let (_temp, colony) = worker_colony();
        let worker_path = colony.join("w.json");
        fs::write(&worker_path, r#"{"system_prompt":"x"}"#)
            .unwrap_or_else(|error| panic!("write: {error}"));
        let db_path = ensure_tracker_db(&colony).unwrap_or_else(|error| panic!("ensure: {error}"));
        let patched: Value = serde_json::from_str(
            &fs::read_to_string(&worker_path).unwrap_or_else(|error| panic!("read: {error}")),
        )
        .unwrap_or_else(|error| panic!("parse: {error}"));
        assert!(patched["input_data"]["binding"]["name"] == "colony_a");
        assert_eq!(patch_worker_configs(&colony, &db_path), 0);
    }

    // Parity-exempt: Go binding_for_colony_dir guard (no upstream test).
    #[test]
    fn binding_for_colony_dir_requires_existing_directory() {
        let temp = TempDir::new().unwrap_or_else(|error| panic!("temp: {error}"));
        assert!(
            binding_for_colony_dir(&temp.path().join("missing"), "")
                .unwrap_or_else(|error| panic!("binding: {error}"))
                .is_none()
        );
        let colony = temp.path().join("real");
        fs::create_dir_all(&colony).unwrap_or_else(|error| panic!("mkdir: {error}"));
        let binding = binding_for_colony_dir(&colony, "explicit")
            .unwrap_or_else(|error| panic!("binding: {error}"))
            .unwrap_or_else(|| panic!("binding"));
        assert_eq!(binding.name, "explicit");
        assert_eq!(binding.dir, colony);
    }
}
