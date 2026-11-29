//! Cold-session projections from the on-disk session tree.
//!
//! Trace: DATA-12. Parity: `framework/server/session_manager.py::
//! SessionManager.list_cold_sessions`, `_summarize_session_dir`;
//! reference `go_hive/go-hive/internal/session/cold.go` and
//! `internal/storage/session_summary.go`.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use serde::Serialize;
use serde_json::{Map, Value};

const LAST_MESSAGE_MAX_CHARS: usize = 120;
const SUMMARY_STALE_TOLERANCE: f64 = 0.001;

/// One cold session row, shaped like the API's `cold` list.
#[derive(Clone, Debug, Serialize)]
pub struct ColdSession {
    pub session_id: String,
    pub title: Value,
    pub channel: Value,
    pub forked_from: Value,
    pub cold: bool,
    pub live: bool,
    pub has_messages: bool,
    pub created_at: Value,
    pub last_active_at: f64,
    pub agent_name: Value,
    pub agent_path: Value,
    pub last_message: Value,
    pub message_count: i64,
    pub queen_id: Value,
}

#[derive(Clone, Debug, Default)]
struct Summary {
    message_count: i64,
    last_message: Option<String>,
    last_active_at: f64,
}

/// DM sessions under `queens/` (colony forks skipped).
pub fn list_cold_sessions(queens_dir: &Path) -> Vec<ColdSession> {
    summarize_under(queens_dir, true)
}

/// Colony overseer sessions under `colonies/<c>/queens/` (forks kept).
pub fn list_colony_sessions(queens_root: &Path) -> Vec<ColdSession> {
    summarize_under(queens_root, false)
}

/// The newest colony session with messages, if any.
pub fn colony_active_session(queens_root: &Path) -> Option<ColdSession> {
    list_colony_sessions(queens_root)
        .into_iter()
        .find(|entry| entry.has_messages)
}

fn summarize_under(queens_dir: &Path, skip_colony_fork: bool) -> Vec<ColdSession> {
    let Ok(queen_entries) = fs::read_dir(queens_dir) else {
        return Vec::new();
    };
    let mut dirs = Vec::new();
    for queen in queen_entries.flatten() {
        if !queen.file_type().map(|kind| kind.is_dir()).unwrap_or(false) {
            continue;
        }
        let sessions_dir = queens_dir.join(queen.file_name()).join("sessions");
        let Ok(entries) = fs::read_dir(&sessions_dir) else {
            continue;
        };
        for entry in entries.flatten() {
            if entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false) {
                dirs.push(sessions_dir.join(entry.file_name()));
            }
        }
    }
    let mut results: Vec<ColdSession> = dirs
        .iter()
        .filter_map(|dir| summarize_session_dir(dir, skip_colony_fork))
        .collect();
    results.sort_by(|a, b| b.session_id.cmp(&a.session_id));
    results
}

fn summarize_session_dir(dir: &Path, skip_colony_fork: bool) -> Option<ColdSession> {
    let info = fs::metadata(dir).ok()?;
    if !info.is_dir() {
        return None;
    }
    let mut created_at = Value::from(file_mtime_seconds(&info));

    let meta = read_json_object(&dir.join("meta.json"));
    let mut agent_name = Value::Null;
    let mut agent_path = Value::Null;
    if let Some(meta) = &meta {
        agent_name = meta.get("agent_name").cloned().unwrap_or(Value::Null);
        agent_path = meta.get("agent_path").cloned().unwrap_or(Value::Null);
        if let Some(value) = meta.get("created_at").filter(|value| truthy(value)) {
            created_at = value.clone();
        }
    }
    if skip_colony_fork
        && meta
            .as_ref()
            .is_some_and(|meta| truthy_or(meta, "colony_fork"))
    {
        return None;
    }

    let mut last_active_at = number(&created_at).unwrap_or(0.0);
    let convs_dir = dir.join("conversations");
    let convs_exists = convs_dir.is_dir();
    let summary = if convs_exists {
        read_or_rebuild_summary(dir)
    } else {
        None
    };
    let mut message_count = 0;
    let mut last_message = Value::Null;
    if let Some(summary) = &summary {
        message_count = summary.message_count;
        if let Some(text) = &summary.last_message {
            last_message = Value::String(text.clone());
        }
        if summary.last_active_at > last_active_at {
            last_active_at = summary.last_active_at;
        }
    }

    let queen_id = dir
        .parent()
        .filter(|parent| parent.file_name().is_some_and(|name| name == "sessions"))
        .and_then(Path::parent)
        .and_then(Path::file_name)
        .map(|name| Value::String(name.to_string_lossy().into_owned()))
        .unwrap_or(Value::Null);

    let forked_from = meta
        .as_ref()
        .and_then(|meta| meta.get("forked_from"))
        .filter(|value| truthy(value))
        .and_then(|value| value.get("session_id").cloned())
        .unwrap_or(Value::Null);

    let title = meta
        .as_ref()
        .and_then(|meta| meta.get("title"))
        .filter(|value| truthy(value))
        .cloned()
        .unwrap_or(Value::Null);
    let channel = meta
        .as_ref()
        .and_then(|meta| meta.get("channel"))
        .filter(|value| truthy(value))
        .cloned()
        .unwrap_or(Value::Null);

    Some(ColdSession {
        session_id: dir.file_name()?.to_string_lossy().into_owned(),
        title,
        channel,
        forked_from,
        cold: true,
        live: false,
        has_messages: convs_exists && message_count > 0,
        created_at,
        last_active_at,
        agent_name,
        agent_path,
        last_message,
        message_count,
        queen_id,
    })
}

fn read_or_rebuild_summary(session_dir: &Path) -> Option<Summary> {
    if !is_stale(session_dir)
        && let Some(summary) = read_summary(session_dir)
    {
        return Some(summary);
    }
    rebuild_summary(session_dir)
}

fn summary_path(session_dir: &Path) -> PathBuf {
    session_dir.join("summary.json")
}

fn read_summary(session_dir: &Path) -> Option<Summary> {
    let value = read_json_object(&summary_path(session_dir))?;
    Some(Summary {
        message_count: value
            .get("message_count")
            .and_then(Value::as_i64)
            .unwrap_or(0),
        last_message: value
            .get("last_message")
            .and_then(Value::as_str)
            .map(str::to_string),
        last_active_at: value
            .get("last_active_at")
            .and_then(Value::as_f64)
            .unwrap_or(0.0),
    })
}

fn is_stale(session_dir: &Path) -> bool {
    let Ok(info) = fs::metadata(summary_path(session_dir)) else {
        return true;
    };
    let summary_mtime = file_mtime_seconds(&info);
    let convs_dir = session_dir.join("conversations");
    if !convs_dir.is_dir() {
        return false;
    }
    let mut candidates = vec![convs_dir.join("parts")];
    if let Ok(children) = fs::read_dir(&convs_dir) {
        for child in children.flatten() {
            if child.file_type().map(|kind| kind.is_dir()).unwrap_or(false)
                && child.file_name().to_string_lossy() != "parts"
            {
                candidates.push(convs_dir.join(child.file_name()).join("parts"));
            }
        }
    }
    candidates.iter().any(|dir| {
        fs::metadata(dir)
            .map(|info| file_mtime_seconds(&info) > summary_mtime + SUMMARY_STALE_TOLERANCE)
            .unwrap_or(false)
    })
}

fn rebuild_summary(session_dir: &Path) -> Option<Summary> {
    let convs_dir = session_dir.join("conversations");
    if !convs_dir.is_dir() {
        return None;
    }
    let mut all_parts: Vec<(Value, f64)> = Vec::new();
    collect_parts(&convs_dir.join("parts"), &mut all_parts);
    if let Ok(children) = fs::read_dir(&convs_dir) {
        for child in children.flatten() {
            if child.file_type().map(|kind| kind.is_dir()).unwrap_or(false)
                && child.file_name().to_string_lossy() != "parts"
            {
                collect_parts(
                    &convs_dir.join(child.file_name()).join("parts"),
                    &mut all_parts,
                );
            }
        }
    }

    let mut client: Vec<&Value> = all_parts
        .iter()
        .map(|(part, _)| part)
        .filter(|part| is_client_facing(part))
        .collect();
    client.sort_by(|a, b| {
        sort_key(a)
            .partial_cmp(&sort_key(b))
            .unwrap_or(std::cmp::Ordering::Equal)
    });

    let mut last_active_at = 0.0;
    let mut last_message = None;
    if let Some(latest) = client.last() {
        last_active_at = latest.get("created_at").and_then(number).unwrap_or(0.0);
        for part in client.iter().rev() {
            if part.get("role").and_then(Value::as_str) != Some("assistant") {
                continue;
            }
            let text = part
                .get("content")
                .map(extract_text)
                .unwrap_or_default()
                .trim()
                .to_string();
            if !text.is_empty() {
                last_message = Some(truncate_chars(&text, LAST_MESSAGE_MAX_CHARS));
                break;
            }
        }
    }

    let mut max_seq: Option<i64> = None;
    for (part, _) in &all_parts {
        if let Some(seq) = part.get("seq").and_then(json_int) {
            max_seq = Some(max_seq.map_or(seq, |current| current.max(seq)));
        }
    }

    let summary = Summary {
        message_count: client.len() as i64,
        last_message,
        last_active_at,
    };
    let document = serde_json::json!({
        "message_count": summary.message_count,
        "last_message": summary.last_message,
        "last_active_at": summary.last_active_at,
        "last_part_seq": max_seq,
    });
    let _ =
        hive_foundation::atomicfs::write_json(&summary_path(session_dir), &document, Some(0o644));
    Some(summary)
}

fn collect_parts(parts_dir: &Path, all_parts: &mut Vec<(Value, f64)>) {
    let Ok(entries) = fs::read_dir(parts_dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries
        .flatten()
        .filter(|entry| !entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false))
        .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "json"))
        .map(|entry| entry.path())
        .collect();
    paths.sort();
    for path in paths {
        let Ok(bytes) = fs::read(&path) else {
            continue;
        };
        let Ok(mut part) = serde_json::from_slice::<Value>(&bytes) else {
            continue;
        };
        let mtime = fs::metadata(&path)
            .map(|info| file_mtime_seconds(&info))
            .unwrap_or(0.0);
        if let Some(object) = part.as_object_mut()
            && !object.contains_key("created_at")
        {
            object.insert("created_at".into(), Value::from(mtime));
        }
        all_parts.push((part, mtime));
    }
}

fn is_client_facing(part: &Value) -> bool {
    if part.get("is_transition_marker").is_some_and(truthy) {
        return false;
    }
    match part.get("role").and_then(Value::as_str) {
        Some("tool") => false,
        Some("assistant") if part.get("tool_calls").is_some_and(truthy) => false,
        _ => true,
    }
}

fn extract_text(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter(|block| block.get("type").and_then(Value::as_str) == Some("text"))
            .filter_map(|block| block.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join(" "),
        _ => String::new(),
    }
}

fn sort_key(part: &Value) -> f64 {
    part.get("created_at")
        .and_then(number)
        .or_else(|| part.get("seq").and_then(number))
        .unwrap_or(0.0)
}

fn json_int(value: &Value) -> Option<i64> {
    let number = number(value)?;
    (number.trunc() == number).then_some(number as i64)
}

fn number(value: &Value) -> Option<f64> {
    match value {
        Value::Number(number) => number.as_f64(),
        Value::String(text) => text.parse().ok(),
        _ => None,
    }
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::String(text) => !text.is_empty(),
        Value::Number(number) => number.as_f64().is_some_and(|value| value != 0.0),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
    }
}

fn truthy_or(map: &Map<String, Value>, key: &str) -> bool {
    map.get(key).is_some_and(truthy)
}

fn read_json_object(path: &Path) -> Option<Map<String, Value>> {
    let bytes = fs::read(path).ok()?;
    serde_json::from_slice(&bytes).ok()
}

fn file_mtime_seconds(info: &fs::Metadata) -> f64 {
    info.modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_nanos() as f64 / 1e9)
        .unwrap_or(0.0)
}

fn truncate_chars(text: &str, limit: usize) -> String {
    text.chars().take(limit).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::fs;

    fn write(path: &Path, value: &Value) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, value.to_string()).unwrap();
    }

    fn session(base: &Path, queen: &str, id: &str, meta: &Value, parts: &[Value]) -> PathBuf {
        let dir = base.join(queen).join("sessions").join(id);
        write(&dir.join("meta.json"), meta);
        for (index, part) in parts.iter().enumerate() {
            write(
                &dir.join(format!("conversations/parts/{index:010}.json")),
                part,
            );
        }
        fs::create_dir_all(dir.join("conversations")).unwrap();
        dir
    }

    #[test]
    fn cold_list_sorts_desc_and_skips_colony_forks() {
        let root = tempfile::tempdir().unwrap();
        let normal = json!({"agent_name": "A"});
        let fork = json!({"colony_fork": true});
        session(
            root.path(),
            "queen",
            "session_20260101_000000_aaaaaaaa",
            &normal,
            &[json!({"role": "user", "content": "hi", "seq": 0, "created_at": 1.0})],
        );
        session(
            root.path(),
            "queen",
            "session_20260102_000000_bbbbbbbb",
            &fork,
            &[json!({"role": "user", "content": "fork", "seq": 0, "created_at": 2.0})],
        );
        let cold = list_cold_sessions(root.path());
        assert_eq!(cold.len(), 1);
        assert_eq!(cold[0].session_id, "session_20260101_000000_aaaaaaaa");
        assert!(cold[0].has_messages);
        assert_eq!(cold[0].message_count, 1);
        assert_eq!(cold[0].queen_id, "queen");
        assert_eq!(cold[0].agent_name, "A");
        let colony = list_colony_sessions(root.path());
        assert_eq!(colony.len(), 2);
    }

    #[test]
    fn summary_rebuild_uses_client_facing_parts() {
        let root = tempfile::tempdir().unwrap();
        let parts = [
            json!({"role": "user", "content": "hello", "seq": 0, "created_at": 1.0}),
            json!({"role": "tool", "content": "tool output", "seq": 1, "created_at": 2.0}),
            json!({"role": "assistant", "content": [{"type": "text", "text": "world"}], "seq": 2, "created_at": 3.0}),
        ];
        let dir = session(
            root.path(),
            "queen",
            "session_20260101_000000_aaaaaaaa",
            &json!({}),
            &parts,
        );
        let cold = list_cold_sessions(root.path());
        assert_eq!(cold[0].message_count, 2);
        assert_eq!(cold[0].last_message, "world");
        // The session dir's mtime can be newer than the recorded part, and
        // upstream keeps the larger of the two.
        assert!(cold[0].last_active_at >= 3.0);
        assert!(dir.join("summary.json").is_file());
    }

    #[test]
    fn active_session_skips_empty() {
        let root = tempfile::tempdir().unwrap();
        session(
            root.path(),
            "q",
            "session_20260102_000000_bbbbbbbb",
            &json!({}),
            &[],
        );
        session(
            root.path(),
            "q",
            "session_20260101_000000_aaaaaaaa",
            &json!({}),
            &[json!({"role": "user", "content": "x", "seq": 0, "created_at": 1.0})],
        );
        let active = colony_active_session(root.path()).unwrap();
        assert_eq!(active.session_id, "session_20260101_000000_aaaaaaaa");
    }
}
