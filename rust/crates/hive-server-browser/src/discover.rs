//! `GET /api/discover` — scan the real `HIVE_HOME/colonies` tree.
//!
//! Trace: SRV-04. Parity (semantic source):
//! `framework/server/routes_sessions.py::handle_discover` and
//! `framework/agents/discovery.py::discover_agents` (+ `_get_last_active`,
//! `_count_sessions`, `_count_runs`, `_is_colony_dir`,
//! `_find_worker_configs`). Reference:
//! `go_hive/go-hive/internal/agents/discovery.go`.
//! Contract: `contracts/openapi.json::DiscoverResponse`.
//!
//! Path knowledge comes from [`hive_home::Home`]; `metadata.json` is read with
//! [`hive_colony::load_colony_metadata`] so the on-disk layout stays owned by
//! one crate. Malformed files are skipped exactly like upstream's broad
//! `except Exception: continue`, never turned into an error response.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use axum::Json;
use axum::extract::State;
use chrono::{DateTime, Local, Utc};
use hive_colony::load_colony_metadata;
use hive_home::Home;
use serde_json::{Map, Value, json};

use crate::py::{py_len, py_set_key, py_strip, py_truthy, python_title};
use crate::state::GroupState;

/// JSON stems that are colony metadata, not worker configs.
const EXCLUDED_JSON_STEMS: &[&str] = &[
    "agent",
    "flowchart",
    "triggers",
    "configuration",
    "metadata",
    "tasks",
];

/// The single category upstream currently scans (`COLONIES_DIR`).
const CATEGORY: &str = "Your Agents";

/// `GET /api/discover`.
pub async fn discover(State(state): State<GroupState>) -> Json<Value> {
    let loaded: BTreeSet<String> = state
        .loaded_paths
        .loaded_paths()
        .iter()
        .map(|path| path.to_string_lossy().into_owned())
        .collect();
    Json(discover_agents(&state.home, &loaded))
}

/// Upstream `discover_agents()` grouped by category.
pub fn discover_agents(home: &Home, loaded_paths: &BTreeSet<String>) -> Value {
    let mut groups = Map::new();
    let colonies = home.colonies_dir();
    if !colonies.is_dir() {
        return Value::Object(groups);
    }

    let mut entries: Vec<Value> = Vec::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    for name in sorted_names(&colonies) {
        let path = colonies.join(&name);
        if !is_colony_dir(&path) || !seen.insert(name.clone()) {
            continue;
        }

        let metadata = load_colony_metadata(home, &name);
        if metadata.get("deleted").is_some_and(py_truthy) {
            continue;
        }
        let queen_name = metadata
            .get("queen_name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let mut created_at = metadata.get("created_at").cloned().unwrap_or(Value::Null);
        let icon = metadata.get("icon").cloned().unwrap_or(Value::Null);
        if !py_truthy(&created_at)
            && let Ok(metadata_fs) = fs::metadata(&path)
            && let Ok(created) = metadata_fs.created()
        {
            created_at = Value::String(iso_utc(created));
        }

        let mut workers: Vec<WorkerEntry> = Vec::new();
        let mut description = Value::String(String::new());
        for config_path in worker_configs(&path) {
            let Ok(bytes) = fs::read(&config_path) else {
                continue;
            };
            let Ok(Value::Object(config)) = serde_json::from_slice::<Value>(&bytes) else {
                continue;
            };
            let name_value = config.get("name").cloned().unwrap_or_else(|| {
                Value::String(
                    config_path
                        .file_stem()
                        .map(|stem| stem.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                )
            });
            let worker_description = config
                .get("description")
                .cloned()
                .unwrap_or_else(|| Value::String(String::new()));
            let Some(tool_count) = config.get("tools").map_or(Some(0), py_len) else {
                continue;
            };
            let task = match config.get("goal") {
                None => Value::String(String::new()),
                Some(Value::Object(goal)) => goal
                    .get("description")
                    .cloned()
                    .unwrap_or_else(|| Value::String(String::new())),
                Some(_) => continue,
            };
            let spawned_at = config
                .get("spawned_at")
                .cloned()
                .unwrap_or_else(|| Value::String(String::new()));
            workers.push(WorkerEntry {
                name: name_value,
                config_path: config_path.clone(),
                description: worker_description.clone(),
                tool_count,
                task,
                spawned_at,
                queen_name: queen_name.clone(),
                colony_id: name.clone(),
            });
            if !py_truthy(&description) {
                description = worker_description;
            }
        }

        let node_count = workers.len();
        let tool_count = workers
            .iter()
            .map(|worker| worker.tool_count)
            .max()
            .unwrap_or(0);
        let resolved = fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
        let is_loaded = loaded_paths.contains(&resolved.to_string_lossy().into_owned());

        let mut entry = Map::new();
        entry.insert(
            "path".to_string(),
            Value::String(resolved.to_string_lossy().into_owned()),
        );
        entry.insert(
            "name".to_string(),
            Value::String(python_title(&name.replace('_', " "))),
        );
        entry.insert("description".to_string(), description);
        entry.insert("category".to_string(), Value::String(CATEGORY.to_string()));
        entry.insert("session_count".to_string(), json!(count_sessions(&path)));
        entry.insert("run_count".to_string(), json!(count_runs(&path)));
        entry.insert("node_count".to_string(), json!(node_count));
        entry.insert("tool_count".to_string(), json!(tool_count));
        entry.insert("tags".to_string(), Value::Array(Vec::new()));
        entry.insert(
            "last_active".to_string(),
            last_active(&path).map_or(Value::Null, Value::String),
        );
        entry.insert("created_at".to_string(), created_at);
        entry.insert("icon".to_string(), icon);
        entry.insert("is_loaded".to_string(), Value::Bool(is_loaded));
        entry.insert(
            "workers".to_string(),
            Value::Array(workers.iter().map(WorkerEntry::to_value).collect()),
        );
        entries.push(Value::Object(entry));
    }

    if !entries.is_empty() {
        groups.insert(CATEGORY.to_string(), Value::Array(entries));
    }
    Value::Object(groups)
}

/// One worker config inside a colony (`WorkerEntry.to_dict`).
struct WorkerEntry {
    name: Value,
    config_path: PathBuf,
    description: Value,
    tool_count: usize,
    task: Value,
    spawned_at: Value,
    queen_name: String,
    colony_id: String,
}

impl WorkerEntry {
    fn to_value(&self) -> Value {
        let mut row = Map::new();
        row.insert("name".to_string(), self.name.clone());
        row.insert(
            "config_path".to_string(),
            Value::String(self.config_path.to_string_lossy().into_owned()),
        );
        row.insert("description".to_string(), self.description.clone());
        row.insert("tool_count".to_string(), json!(self.tool_count));
        row.insert("task".to_string(), self.task.clone());
        row.insert("spawned_at".to_string(), self.spawned_at.clone());
        row.insert(
            "queen_name".to_string(),
            Value::String(self.queen_name.clone()),
        );
        row.insert(
            "colony_id".to_string(),
            Value::String(self.colony_id.clone()),
        );
        Value::Object(row)
    }
}

/// `_is_colony_dir`: a directory with at least one worker config file.
fn is_colony_dir(path: &Path) -> bool {
    path.is_dir() && !worker_configs(path).is_empty()
}

/// `_find_worker_configs`: top-level `*.json` files whose stem is not metadata.
fn worker_configs(colony_dir: &Path) -> Vec<PathBuf> {
    let mut configs = Vec::new();
    for name in sorted_names(colony_dir) {
        let path = colony_dir.join(&name);
        if !path.is_file() {
            continue;
        }
        if path.extension().and_then(|extension| extension.to_str()) != Some("json") {
            continue;
        }
        let stem = path
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .unwrap_or_default();
        if EXCLUDED_JSON_STEMS.contains(&stem.as_str()) {
            continue;
        }
        configs.push(path);
    }
    configs
}

/// `_count_sessions`: worker session dirs plus queen overseer session dirs.
fn count_sessions(colony_dir: &Path) -> usize {
    let mut count = 0;
    let workers = colony_dir.join("workers");
    if workers.is_dir() {
        count += sorted_names(&workers)
            .into_iter()
            .filter(|name| workers.join(name).is_dir())
            .count();
    }
    let queens = colony_dir.join("queens");
    if queens.is_dir() {
        for queen in sorted_names(&queens) {
            let sessions = queens.join(&queen).join("sessions");
            if !sessions.is_dir() {
                continue;
            }
            count += sorted_names(&sessions)
                .into_iter()
                .filter(|name| sessions.join(name).is_dir())
                .count();
        }
    }
    count
}

/// `_count_runs`: unique `run_id`s across `workers/session_*/**/runs.jsonl`.
fn count_runs(colony_dir: &Path) -> usize {
    let workers = colony_dir.join("workers");
    if !workers.is_dir() {
        return 0;
    }
    let mut run_ids: BTreeSet<String> = BTreeSet::new();
    for name in sorted_names(&workers) {
        if !name.starts_with("session_") {
            continue;
        }
        let session = workers.join(&name);
        if session.is_dir() {
            collect_runs(&session, &mut run_ids);
        }
    }
    run_ids.len()
}

fn collect_runs(dir: &Path, run_ids: &mut BTreeSet<String>) {
    for name in sorted_names(dir) {
        let path = dir.join(&name);
        if path.is_dir() {
            collect_runs(&path, run_ids);
        } else if name == "runs.jsonl" {
            read_runs_file(&path, run_ids);
        }
    }
}

fn read_runs_file(path: &Path, run_ids: &mut BTreeSet<String>) {
    let Ok(text) = fs::read_to_string(path) else {
        return;
    };
    for raw in text.split('\n') {
        let line = py_strip(raw);
        if line.is_empty() {
            continue;
        }
        let Ok(Value::Object(record)) = serde_json::from_str::<Value>(line) else {
            // Upstream's try wraps the whole file: a bad line abandons it.
            return;
        };
        let Some(run_id) = record.get("run_id") else {
            continue;
        };
        if !py_truthy(run_id) {
            continue;
        }
        let Some(key) = py_set_key(run_id) else {
            return;
        };
        run_ids.insert(key);
    }
}

/// `_get_last_active`: newest worker `updated_at` or queen session mtime.
fn last_active(agent_path: &Path) -> Option<String> {
    let mut latest: Option<String> = None;

    let workers = agent_path.join("workers");
    if workers.is_dir() {
        for name in sorted_names(&workers) {
            let session = workers.join(&name);
            if !session.is_dir() {
                continue;
            }
            let Ok(bytes) = fs::read(session.join("state.json")) else {
                continue;
            };
            let Ok(Value::Object(state)) = serde_json::from_slice::<Value>(&bytes) else {
                continue;
            };
            let updated = state
                .get("timestamps")
                .and_then(Value::as_object)
                .and_then(|timestamps| timestamps.get("updated_at"))
                .and_then(Value::as_str);
            let Some(updated) = updated.filter(|value| !value.is_empty()) else {
                continue;
            };
            if latest.as_deref().is_none_or(|current| updated > current) {
                latest = Some(updated.to_string());
            }
        }
    }

    let queens = agent_path.join("queens");
    if queens.is_dir() {
        for queen in sorted_names(&queens) {
            let sessions = queens.join(&queen).join("sessions");
            if !sessions.is_dir() {
                continue;
            }
            for name in sorted_names(&sessions) {
                let session = sessions.join(&name);
                let Ok(metadata) = fs::metadata(&session) else {
                    continue;
                };
                if !metadata.is_dir() {
                    continue;
                }
                let Ok(modified) = metadata.modified() else {
                    continue;
                };
                let stamp = iso_local(modified);
                if latest
                    .as_deref()
                    .is_none_or(|current| stamp.as_str() > current)
                {
                    latest = Some(stamp);
                }
            }
        }
    }

    latest
}

fn sorted_names(dir: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// Python `datetime.fromtimestamp(...).isoformat()` (local, microsecond
/// precision only when non-zero).
fn iso_local(time: SystemTime) -> String {
    let local: DateTime<Local> = DateTime::<Utc>::from(time).with_timezone(&Local);
    if local.timestamp_subsec_micros() == 0 {
        local.format("%Y-%m-%dT%H:%M:%S").to_string()
    } else {
        local.format("%Y-%m-%dT%H:%M:%S%.6f").to_string()
    }
}

/// Python `datetime.fromtimestamp(stat.st_birthtime, tz=UTC).isoformat()`.
fn iso_utc(time: SystemTime) -> String {
    let utc: DateTime<Utc> = DateTime::<Utc>::from(time);
    if utc.timestamp_subsec_micros() == 0 {
        utc.format("%Y-%m-%dT%H:%M:%S+00:00").to_string()
    } else {
        utc.format("%Y-%m-%dT%H:%M:%S%.6f+00:00").to_string()
    }
}
