//! `triggers.json` persistence for colony triggers.
//!
//! Trace: DATA-13. Parity:
//! `framework/tools/queen_lifecycle_tools.py::{_read_agent_triggers_json,
//! _write_agent_triggers_json, _save_trigger_to_agent,
//! _remove_trigger_from_agent}`; reference
//! `go_hive/go-hive/internal/triggers/triggers_store.go`.
//!
//! The file lives at `<agent_path>/triggers.json`, is a JSON array of
//! objects, and is written pretty-printed with two-space indentation plus a
//! trailing newline (Python `json.dumps(indent=2) + "\n"`). Writes go through
//! the foundation atomic-write helper (R-016).

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// File name inside a worker/colony directory.
pub const TRIGGERS_FILE_NAME: &str = "triggers.json";

/// A registered trigger definition (Python `TriggerDefinition`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct TriggerDefinition {
    pub id: String,
    pub trigger_type: String,
    #[serde(default)]
    pub trigger_config: Map<String, Value>,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub task: String,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub last_fired_at: Option<String>,
    #[serde(default)]
    pub next_due_at: Option<String>,
}

impl TriggerDefinition {
    /// Path of the backing file for an agent directory.
    pub fn triggers_path(agent_path: &Path) -> PathBuf {
        agent_path.join(TRIGGERS_FILE_NAME)
    }

    /// Hydrate a definition from one `triggers.json` entry.
    ///
    /// The persisted key is `name`; it becomes `description`, matching the
    /// session-load rehydration path. Missing scalar fields use the dataclass
    /// defaults.
    pub fn from_entry(entry: &Value) -> Option<Self> {
        let obj = entry.as_object()?;
        let string = |key: &str| {
            obj.get(key)
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string()
        };
        Some(Self {
            id: string("id"),
            trigger_type: string("trigger_type"),
            trigger_config: obj
                .get("trigger_config")
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default(),
            description: string("name"),
            task: string("task"),
            enabled: obj.get("enabled").and_then(Value::as_bool).unwrap_or(false),
            last_fired_at: obj
                .get("last_fired_at")
                .and_then(Value::as_str)
                .map(str::to_string),
            next_due_at: obj
                .get("next_due_at")
                .and_then(Value::as_str)
                .map(str::to_string),
        })
    }
}

/// Read `triggers.json`; a missing, unparseable or non-array document reads
/// as an empty list. Non-object array elements are dropped.
pub fn read_agent_triggers_json(agent_path: &Path) -> Vec<Value> {
    let path = TriggerDefinition::triggers_path(agent_path);
    let Ok(bytes) = fs::read(path) else {
        return Vec::new();
    };
    let Ok(value) = serde_json::from_slice::<Value>(&bytes) else {
        return Vec::new();
    };
    let Value::Array(items) = value else {
        return Vec::new();
    };
    items.into_iter().filter(Value::is_object).collect()
}

/// Write `triggers.json` atomically in the Python-compatible pretty form.
pub fn write_agent_triggers_json(agent_path: &Path, triggers: &[Value]) -> io::Result<()> {
    let mut data =
        serde_json::to_vec_pretty(&Value::Array(triggers.to_vec())).map_err(io::Error::other)?;
    data.push(b'\n');
    hive_foundation::atomicfs::write_file(
        &TriggerDefinition::triggers_path(agent_path),
        &data,
        Some(0o644),
    )
}

/// Persist a trigger definition, replacing any entry with the same id.
///
/// `None` (an absent session `worker_path`) is a no-op, as upstream.
pub fn save_trigger_to_agent(
    agent_path: Option<&Path>,
    trigger_id: &str,
    tdef: &TriggerDefinition,
) -> io::Result<()> {
    let Some(agent_path) = agent_path else {
        return Ok(());
    };
    let triggers = read_agent_triggers_json(agent_path);
    let mut kept: Vec<Value> = triggers
        .into_iter()
        .filter(|entry| entry.get("id").and_then(Value::as_str) != Some(trigger_id))
        .collect();

    let name = if tdef.description.is_empty() {
        tdef.id.clone()
    } else {
        tdef.description.clone()
    };
    let mut entry = Map::new();
    entry.insert("id".into(), Value::String(tdef.id.clone()));
    entry.insert("name".into(), Value::String(name));
    entry.insert(
        "trigger_type".into(),
        Value::String(tdef.trigger_type.clone()),
    );
    entry.insert(
        "trigger_config".into(),
        Value::Object(tdef.trigger_config.clone()),
    );
    entry.insert("task".into(), Value::String(tdef.task.clone()));
    entry.insert("enabled".into(), Value::Bool(tdef.enabled));
    entry.insert("last_fired_at".into(), nullable(&tdef.last_fired_at));
    entry.insert("next_due_at".into(), nullable(&tdef.next_due_at));
    kept.push(Value::Object(entry));
    write_agent_triggers_json(agent_path, &kept)
}

/// Remove a trigger definition; the file is only rewritten when an entry
/// actually matched. `None` is a no-op, as upstream.
pub fn remove_trigger_from_agent(agent_path: Option<&Path>, trigger_id: &str) -> io::Result<()> {
    let Some(agent_path) = agent_path else {
        return Ok(());
    };
    let triggers = read_agent_triggers_json(agent_path);
    let updated: Vec<Value> = triggers
        .iter()
        .filter(|entry| entry.get("id").and_then(Value::as_str) != Some(trigger_id))
        .cloned()
        .collect();
    if updated.len() == triggers.len() {
        return Ok(());
    }
    write_agent_triggers_json(agent_path, &updated)
}

fn nullable(value: &Option<String>) -> Value {
    match value {
        Some(s) => Value::String(s.clone()),
        None => Value::Null,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn write_raw(dir: &Path, raw: &str) {
        fs::create_dir_all(dir).unwrap();
        fs::write(dir.join(TRIGGERS_FILE_NAME), raw).unwrap();
    }

    #[test]
    fn definition_defaults_last_and_next_to_none() {
        let tdef = TriggerDefinition {
            id: "t1".into(),
            trigger_type: "timer".into(),
            trigger_config: json!({"cron": "*/5 * * * *"}).as_object().unwrap().clone(),
            ..TriggerDefinition::default()
        };
        assert_eq!(tdef.last_fired_at, None);
        assert_eq!(tdef.next_due_at, None);
    }

    #[test]
    fn save_round_trips_last_and_next() {
        let dir = tempfile::tempdir().unwrap();
        let agent = dir.path().join("agent");
        fs::create_dir_all(&agent).unwrap();
        let tdef = TriggerDefinition {
            id: "daily_outreach".into(),
            trigger_type: "timer".into(),
            trigger_config: json!({"cron": "0 9 * * 1-5"}).as_object().unwrap().clone(),
            description: "Daily LinkedIn outreach".into(),
            task: "Send today's 10 invites.".into(),
            enabled: true,
            last_fired_at: Some("2026-05-22T16:00:00Z".into()),
            next_due_at: Some("2026-05-25T16:00:00Z".into()),
        };
        save_trigger_to_agent(Some(&agent), "daily_outreach", &tdef).unwrap();

        let raw = read_agent_triggers_json(&agent);
        assert_eq!(raw.len(), 1);
        let entry = &raw[0];
        assert_eq!(entry["last_fired_at"], json!("2026-05-22T16:00:00Z"));
        assert_eq!(entry["next_due_at"], json!("2026-05-25T16:00:00Z"));
        assert_eq!(entry["enabled"], json!(true));
        assert_eq!(entry["task"], json!("Send today's 10 invites."));
        assert_eq!(entry["name"], json!("Daily LinkedIn outreach"));
    }

    #[test]
    fn save_writes_null_for_unset_timestamps() {
        let dir = tempfile::tempdir().unwrap();
        let agent = dir.path().join("agent");
        let tdef = TriggerDefinition {
            id: "fresh".into(),
            trigger_type: "timer".into(),
            trigger_config: json!({"interval_minutes": 5}).as_object().unwrap().clone(),
            ..TriggerDefinition::default()
        };
        save_trigger_to_agent(Some(&agent), "fresh", &tdef).unwrap();
        let raw = read_agent_triggers_json(&agent);
        assert_eq!(raw[0]["last_fired_at"], Value::Null);
        assert_eq!(raw[0]["next_due_at"], Value::Null);
    }

    #[test]
    fn save_replaces_same_id_and_preserves_others() {
        let dir = tempfile::tempdir().unwrap();
        let agent = dir.path().join("agent");
        fs::create_dir_all(&agent).unwrap();
        write_raw(
            &agent,
            r#"[{"id":"other","name":"Other","trigger_type":"webhook","trigger_config":{},"task":"","enabled":false,"last_fired_at":null,"next_due_at":null},
                {"id":"t1","name":"old","trigger_type":"timer","trigger_config":{},"task":"","enabled":false,"last_fired_at":null,"next_due_at":null}]"#,
        );
        let tdef = TriggerDefinition {
            id: "t1".into(),
            trigger_type: "timer".into(),
            description: "new".into(),
            ..TriggerDefinition::default()
        };
        save_trigger_to_agent(Some(&agent), "t1", &tdef).unwrap();
        let raw = read_agent_triggers_json(&agent);
        assert_eq!(raw.len(), 2);
        assert_eq!(raw[0]["id"], json!("other"));
        assert_eq!(raw[1]["name"], json!("new"));
    }

    #[test]
    fn remove_only_rewrites_on_match() {
        let dir = tempfile::tempdir().unwrap();
        let agent = dir.path().join("agent");
        write_raw(&agent, "[{\"id\":\"a\"}]");
        let path = agent.join(TRIGGERS_FILE_NAME);
        let before = fs::metadata(&path).unwrap().modified().unwrap();
        remove_trigger_from_agent(Some(&agent), "ghost").unwrap();
        let after = fs::metadata(&path).unwrap().modified().unwrap();
        assert_eq!(before, after);
        remove_trigger_from_agent(Some(&agent), "a").unwrap();
        assert!(read_agent_triggers_json(&agent).is_empty());
    }

    #[test]
    fn malformed_or_non_array_reads_empty() {
        let dir = tempfile::tempdir().unwrap();
        let agent = dir.path().join("agent");
        assert!(read_agent_triggers_json(&agent).is_empty());
        write_raw(&agent, "{not json");
        assert!(read_agent_triggers_json(&agent).is_empty());
        write_raw(&agent, "{\"id\":\"x\"}");
        assert!(read_agent_triggers_json(&agent).is_empty());
        write_raw(&agent, "[1, {\"id\":\"ok\"}, null]");
        let raw = read_agent_triggers_json(&agent);
        assert_eq!(raw.len(), 1);
        assert_eq!(raw[0]["id"], json!("ok"));
    }

    #[test]
    fn file_is_pretty_printed_with_trailing_newline() {
        let dir = tempfile::tempdir().unwrap();
        let agent = dir.path().join("agent");
        let tdef = TriggerDefinition {
            id: "x".into(),
            trigger_type: "timer".into(),
            ..TriggerDefinition::default()
        };
        save_trigger_to_agent(Some(&agent), "x", &tdef).unwrap();
        let text = fs::read_to_string(agent.join(TRIGGERS_FILE_NAME)).unwrap();
        assert!(text.starts_with("[\n  {\n"));
        assert!(text.ends_with("}\n]\n"));
        assert!(text.contains("\"trigger_config\": {}"));
        // Python dict insertion order is the persisted key order.
        let order = [
            "\"id\"",
            "\"name\"",
            "\"trigger_type\"",
            "\"trigger_config\"",
            "\"task\"",
            "\"enabled\"",
            "\"last_fired_at\"",
            "\"next_due_at\"",
        ];
        let mut cursor = 0;
        for key in order {
            let found = text[cursor..]
                .find(key)
                .unwrap_or_else(|| panic!("missing {key} after {cursor}"));
            cursor += found + key.len();
        }
    }

    #[test]
    fn non_ascii_written_verbatim() {
        // Python json.dumps(ensure_ascii=False) keeps UTF-8 verbatim.
        let dir = tempfile::tempdir().unwrap();
        let agent = dir.path().join("agent");
        let tdef = TriggerDefinition {
            id: "x".into(),
            trigger_type: "timer".into(),
            description: "每日触达".into(),
            task: "发送今天的 10 个邀请。".into(),
            ..TriggerDefinition::default()
        };
        save_trigger_to_agent(Some(&agent), "x", &tdef).unwrap();
        let text = fs::read_to_string(agent.join(TRIGGERS_FILE_NAME)).unwrap();
        assert!(text.contains("每日触达"));
        assert!(text.contains("发送今天的 10 个邀请。"));
        assert!(!text.contains("\\u"));
        let raw = read_agent_triggers_json(&agent);
        assert_eq!(raw[0]["name"], json!("每日触达"));
    }

    #[test]
    fn from_entry_hydrates_name_as_description() {
        let entry = json!({
            "id": "t1",
            "name": "Nice name",
            "trigger_type": "timer",
            "trigger_config": {"interval_minutes": 5},
            "task": "go",
            "enabled": true,
            "last_fired_at": "2026-05-22T16:00:00Z",
            "next_due_at": null,
        });
        let tdef = TriggerDefinition::from_entry(&entry).unwrap();
        assert_eq!(tdef.description, "Nice name");
        assert_eq!(tdef.task, "go");
        assert!(tdef.enabled);
        assert_eq!(tdef.last_fired_at.as_deref(), Some("2026-05-22T16:00:00Z"));
        assert_eq!(tdef.next_due_at, None);
        assert_eq!(tdef.trigger_config["interval_minutes"], json!(5));
    }
}
