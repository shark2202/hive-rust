//! Fork a queen DM session at a point in its conversation.
//!
//! Trace: SRV-03. Parity: `framework/server/session_fork.py`
//! (`fork_session_dir`, `_find_cut`, `_write_conversation`, `_write_meta`);
//! reference `go_hive/go-hive/internal/session/fork.go`.
//!
//! A fork is a new session directory beside the source holding the source's
//! conversation parts, event log and files up to the cut. The task plan starts
//! empty and the fork is parked waiting for the user (`cursor.pending_input`).

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

use crate::util::now_secs;

const SOURCE_ONLY_META: &[&str] = &[
    "colony_spawned",
    "spawned_colony_id",
    "superseded_by",
    "colony_fork",
];
const NOT_CARRIED: &[&str] = &[
    "tasks.json",
    "summary.json",
    "reminder_state.json",
    "timeline.jsonl",
    "timeline_meta.json",
];

/// Why a fork could not be honoured.
#[derive(Debug, thiserror::Error)]
pub enum ForkError {
    /// The named message never committed a conversation seq.
    #[error(
        "That message never reached the conversation (it was still queued); fork from an earlier one."
    )]
    Queued,
    /// No `client_input_received` event carries the requested timestamp.
    #[error("No message sent at {0} in this session.")]
    NoMessageAt(String),
    /// The cut point was compacted away.
    #[error("That point is before this conversation was compacted; fork from a later message.")]
    Compacted,
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Cut {
    /// Event-log lines kept: `[:event_index]`; `None` keeps all.
    event_index: Option<usize>,
    /// Conversation parts kept: `seq < cut`; `None` keeps all.
    seq: Option<i64>,
}

fn parse_event(line: &str) -> Option<Map<String, Value>> {
    match serde_json::from_str::<Value>(line) {
        Ok(Value::Object(map)) => Some(map),
        _ => None,
    }
}

fn event_string<'a>(event: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    event.get(key).and_then(Value::as_str)
}

fn json_int(value: Option<&Value>) -> Option<i64> {
    match value? {
        Value::Number(number) => number.as_i64().or_else(|| {
            let value = number.as_f64()?;
            (value.fract() == 0.0).then_some(value as i64)
        }),
        Value::String(text) => text.parse::<i64>().ok(),
        _ => None,
    }
}

fn find_cut(
    events: &[Option<Map<String, Value>>],
    before_input_at: Option<&str>,
) -> Result<Cut, ForkError> {
    let Some(want) = before_input_at else {
        return Ok(Cut::default());
    };
    for (index, event) in events.iter().enumerate() {
        let Some(event) = event else {
            continue;
        };
        if event_string(event, "type") != Some("client_input_received")
            || event_string(event, "timestamp") != Some(want)
        {
            continue;
        }
        let correlation = event_string(event, "correlation_id").unwrap_or("");
        for later in events.iter().skip(index + 1).flatten() {
            if event_string(later, "type") != Some("client_input_committed") {
                continue;
            }
            if !correlation.is_empty() && event_string(later, "correlation_id") != Some(correlation)
            {
                continue;
            }
            let seq = later
                .get("data")
                .and_then(Value::as_object)
                .and_then(|data| json_int(data.get("seq")));
            if let Some(seq) = seq {
                return Ok(Cut {
                    event_index: Some(index),
                    seq: Some(seq),
                });
            }
            break;
        }
        return Err(ForkError::Queued);
    }
    Err(ForkError::NoMessageAt(want.to_string()))
}

fn read_lines_keepends(path: &Path) -> std::io::Result<Vec<String>> {
    match fs::read(path) {
        Ok(data) => Ok(data
            .split_inclusive(|byte| *byte == b'\n')
            .map(|line| String::from_utf8_lossy(line).into_owned())
            .collect()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(err) => Err(err),
    }
}

fn copy_entry(src: &Path, dst: &Path) -> std::io::Result<()> {
    let info = fs::symlink_metadata(src)?;
    if info.file_type().is_symlink() {
        // Follow the link while copying so the fork carries file contents, as
        // `shutil.copy2` / Go `CopyFile` do.
        let resolved = fs::metadata(src)?;
        if resolved.is_dir() {
            return copy_dir_contents(src, dst);
        }
        fs::copy(src, dst)?;
        return Ok(());
    }
    if info.is_dir() {
        return copy_dir_contents(src, dst);
    }
    fs::copy(src, dst)?;
    Ok(())
}

fn copy_dir_contents(src: &Path, dst: &Path) -> std::io::Result<()> {
    fs::create_dir_all(dst)?;
    let mut entries: Vec<PathBuf> = fs::read_dir(src)?
        .flatten()
        .map(|entry| entry.path())
        .collect();
    entries.sort();
    for entry in entries {
        let Some(name) = entry.file_name() else {
            continue;
        };
        copy_entry(&entry, &dst.join(name))?;
    }
    Ok(())
}

fn write_conversation(src: &Path, dst: &Path, cut: Cut) -> Result<(), ForkError> {
    fs::create_dir_all(dst.join("parts"))?;
    let mut parts: Vec<PathBuf> = match fs::read_dir(src.join("parts")) {
        Ok(entries) => entries.flatten().map(|entry| entry.path()).collect(),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(err) => return Err(err.into()),
    };
    parts.sort();
    let mut last_seq: i64 = -1;
    for part in parts {
        if part.is_dir() {
            continue;
        }
        let Some(name) = part
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
        else {
            continue;
        };
        let Some(seq) = hive_session::conversation::parse_part_seq(&name) else {
            continue;
        };
        if cut.seq.is_some_and(|cut_seq| seq >= cut_seq) {
            continue;
        }
        copy_entry(&part, &dst.join("parts").join(&name))?;
        last_seq = last_seq.max(seq);
    }

    let mut entries: Vec<PathBuf> = match fs::read_dir(src) {
        Ok(entries) => entries.flatten().map(|entry| entry.path()).collect(),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(err) => return Err(err.into()),
    };
    entries.sort();
    for entry in entries {
        let Some(name) = entry
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
        else {
            continue;
        };
        if matches!(name.as_str(), "parts" | "partials" | "cursor.json") {
            continue;
        }
        copy_entry(&entry, &dst.join(&name))?;
    }

    let mut cursor: Map<String, Value> = fs::read(src.join("cursor.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .and_then(|value| value.as_object().cloned())
        .unwrap_or_default();
    let next_seq = match cut.seq {
        Some(seq) => seq,
        None => {
            let existing = cursor
                .get("next_seq")
                .and_then(|value| json_int(Some(value)))
                .unwrap_or(0);
            existing.max(last_seq + 1)
        }
    };
    cursor.insert("next_seq".to_string(), Value::from(next_seq));
    cursor.insert(
        "pending_input".to_string(),
        json!({
            "questions": null,
            "colony_suggestion": null,
            "colony_pivot": null,
            "credential_form": null,
            "emit_client_request": true,
            "reason": "turn_done",
        }),
    );
    cursor.insert("recent_responses".to_string(), Value::Array(Vec::new()));
    cursor.insert(
        "recent_tool_fingerprints".to_string(),
        Value::Array(Vec::new()),
    );
    cursor.insert("user_stopped".to_string(), Value::Bool(false));
    write_json(&dst.join("cursor.json"), &Value::Object(cursor))?;
    Ok(())
}

fn write_meta(src: &Path, dst: &Path, before_input_at: Option<&str>) -> Result<(), ForkError> {
    let mut meta: Map<String, Value> = fs::read(src.join("meta.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .and_then(|value| value.as_object().cloned())
        .unwrap_or_default();
    for key in SOURCE_ONLY_META {
        meta.remove(*key);
    }
    meta.insert("created_at".to_string(), Value::from(now_secs()));
    meta.insert(
        "forked_from".to_string(),
        json!({
            "session_id": src.file_name().map(|name| name.to_string_lossy().into_owned()),
            "before_input_at": before_input_at,
        }),
    );
    write_json(&dst.join("meta.json"), &Value::Object(meta))?;
    mark_extracted(dst)?;
    Ok(())
}

fn write_json(path: &Path, value: &Value) -> std::io::Result<()> {
    let bytes = serde_json::to_vec(value).map_err(std::io::Error::other)?;
    hive_foundation::atomicfs::write_file(path, &bytes, Some(0o644))
}

/// Count `client_input_received` events with non-empty content.
///
/// Parity: `framework/agents/queen/timeline.py::user_messages`.
fn user_message_count(session_dir: &Path) -> usize {
    let Ok(text) = fs::read_to_string(session_dir.join("events.jsonl")) else {
        return 0;
    };
    let mut count = 0;
    for line in text.lines() {
        if !line.contains("\"client_input_received\"") {
            continue;
        }
        let Ok(event) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let Some(object) = event.as_object() else {
            continue;
        };
        if event_string(object, "type") != Some("client_input_received") {
            continue;
        }
        let content = object
            .get("data")
            .and_then(Value::as_object)
            .and_then(|data| data.get("content"))
            .and_then(Value::as_str);
        if content.is_some_and(|content| !content.trim().is_empty()) {
            count += 1;
        }
    }
    count
}

/// Record the fork's inherited messages as already extracted.
///
/// Parity: `timeline.py::mark_extracted` (writes `timeline_meta.json`).
fn mark_extracted(dst: &Path) -> std::io::Result<()> {
    let meta = json!({
        "version": 1,
        "user_turns": user_message_count(dst),
        "model": "",
        "updated_at": chrono::Local::now().format("%Y-%m-%dT%H:%M:%S").to_string(),
    });
    let bytes = serde_json::to_vec(&meta).map_err(std::io::Error::other)?;
    hive_foundation::atomicfs::write_file(&dst.join("timeline_meta.json"), &bytes, Some(0o644))
}

/// Copy `src` into a sibling session `new_session_id`, cut before the user
/// message sent at `before_input_at` (or whole).
///
/// Parity: `session_fork.py::fork_session_dir`.
pub fn fork_session_dir(
    src: &Path,
    new_session_id: &str,
    before_input_at: Option<&str>,
) -> Result<PathBuf, ForkError> {
    if !crate::paths::valid_session_segment(new_session_id) {
        return Err(ForkError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "invalid session id",
        )));
    }
    let lines = read_lines_keepends(&src.join("events.jsonl"))?;
    let events: Vec<Option<Map<String, Value>>> =
        lines.iter().map(|line| parse_event(line)).collect();
    let cut = find_cut(&events, before_input_at)?;

    if let Some(seq) = cut.seq {
        let part = src
            .join("conversations")
            .join("parts")
            .join(format!("{seq:010}.json"));
        if !part.exists() {
            return Err(ForkError::Compacted);
        }
    }

    let parent = src.parent().ok_or_else(|| {
        ForkError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "source has no parent",
        ))
    })?;
    let dst = parent.join(new_session_id);
    fs::create_dir(&dst)?;
    let result = (|| {
        write_conversation(&src.join("conversations"), &dst.join("conversations"), cut)?;
        let kept = match cut.event_index {
            Some(index) => lines[..index].concat(),
            None => lines.concat(),
        };
        hive_foundation::atomicfs::write_file(
            &dst.join("events.jsonl"),
            kept.as_bytes(),
            Some(0o644),
        )?;
        let mut entries: Vec<PathBuf> = fs::read_dir(src)?
            .flatten()
            .map(|entry| entry.path())
            .collect();
        entries.sort();
        for entry in entries {
            let Some(name) = entry
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
            else {
                continue;
            };
            if matches!(
                name.as_str(),
                "conversations" | "events.jsonl" | "meta.json"
            ) || NOT_CARRIED.contains(&name.as_str())
            {
                continue;
            }
            copy_entry(&entry, &dst.join(&name))?;
        }
        write_meta(src, &dst, before_input_at)
    })();
    if let Err(err) = result {
        let _ = fs::remove_dir_all(&dst);
        return Err(err);
    }
    Ok(dst)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: &Path, value: &Value) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, value.to_string()).unwrap();
    }

    fn source(root: &Path, id: &str) -> PathBuf {
        let dir = root.join("queens").join("q").join("sessions").join(id);
        write(
            &dir.join("meta.json"),
            &json!({"title": "Keep", "colony_spawned": true, "superseded_by": "x", "other": 1}),
        );
        write(
            &dir.join("events.jsonl"),
            &json!({"type": "client_input_received", "timestamp": "t1", "correlation_id": "c1", "data": {"content": "hi"}}),
        );
        fs::write(dir.join("events.jsonl"), format!("{}\n{}\n{}\n",
            json!({"type": "client_input_received", "timestamp": "t1", "correlation_id": "c1", "data": {"content": "hi"}}),
            json!({"type": "client_input_committed", "correlation_id": "c1", "data": {"seq": 1}}),
            json!({"type": "other", "timestamp": "t2"}),
        )).unwrap();
        for seq in 0..3 {
            write(
                &dir.join(format!("conversations/parts/{seq:010}.json")),
                &json!({"seq": seq, "role": "user"}),
            );
        }
        write(
            &dir.join("conversations/cursor.json"),
            &json!({"next_seq": 3, "recent_responses": [1], "user_stopped": true}),
        );
        write(&dir.join("attachments/file.txt"), &json!("payload"));
        write(&dir.join("tasks.json"), &json!({"tasks": []}));
        dir
    }

    #[test]
    fn whole_session_fork_copies_everything() {
        let root = tempfile::tempdir().unwrap();
        let src = source(root.path(), "session_20260101_000000_aaaaaaaa");
        let dst = fork_session_dir(&src, "session_20260102_000000_bbbbbbbb", None).unwrap();
        assert_eq!(dst.file_name().unwrap(), "session_20260102_000000_bbbbbbbb");
        let parts = fs::read_dir(dst.join("conversations/parts"))
            .unwrap()
            .count();
        assert_eq!(parts, 3);
        assert!(dst.join("attachments/file.txt").is_file());
        assert!(!dst.join("tasks.json").exists());
        let meta: Value =
            serde_json::from_slice(&fs::read(dst.join("meta.json")).unwrap()).unwrap();
        assert_eq!(meta["title"], "Keep");
        assert!(meta.get("colony_spawned").is_none());
        assert!(meta.get("superseded_by").is_none());
        assert_eq!(
            meta["forked_from"]["session_id"],
            "session_20260101_000000_aaaaaaaa"
        );
        assert!(meta["forked_from"]["before_input_at"].is_null());
        let cursor: Value =
            serde_json::from_slice(&fs::read(dst.join("conversations/cursor.json")).unwrap())
                .unwrap();
        assert_eq!(cursor["next_seq"], 3);
        assert_eq!(cursor["pending_input"]["reason"], "turn_done");
        assert_eq!(cursor["user_stopped"], false);
        let timeline: Value =
            serde_json::from_slice(&fs::read(dst.join("timeline_meta.json")).unwrap()).unwrap();
        assert_eq!(timeline["version"], 1);
        assert_eq!(timeline["user_turns"], 1);
    }

    #[test]
    fn cut_before_message_filters_parts_and_events() {
        let root = tempfile::tempdir().unwrap();
        let src = source(root.path(), "session_20260101_000000_aaaaaaaa");
        let dst = fork_session_dir(&src, "session_20260102_000000_bbbbbbbb", Some("t1")).unwrap();
        let names: Vec<String> = fs::read_dir(dst.join("conversations/parts"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["0000000000.json"]);
        let events = fs::read_to_string(dst.join("events.jsonl")).unwrap();
        assert_eq!(events.lines().count(), 0);
        let cursor: Value =
            serde_json::from_slice(&fs::read(dst.join("conversations/cursor.json")).unwrap())
                .unwrap();
        assert_eq!(cursor["next_seq"], 1);
    }

    #[test]
    fn unknown_or_compacted_cut_points_fail() {
        let root = tempfile::tempdir().unwrap();
        let src = source(root.path(), "session_20260101_000000_aaaaaaaa");
        let err =
            fork_session_dir(&src, "session_20260102_000000_bbbbbbbb", Some("nope")).unwrap_err();
        assert!(matches!(err, ForkError::NoMessageAt(_)));

        // Move the cut before the earliest part: compacted.
        let dir = source(root.path(), "session_20260103_000000_cccccccc");
        fs::write(dir.join("events.jsonl"), format!("{}\n{}\n",
            json!({"type": "client_input_received", "timestamp": "t1", "correlation_id": "c1", "data": {"content": "hi"}}),
            json!({"type": "client_input_committed", "correlation_id": "c1", "data": {"seq": 9}}),
        )).unwrap();
        let err =
            fork_session_dir(&dir, "session_20260104_000000_dddddddd", Some("t1")).unwrap_err();
        assert!(matches!(err, ForkError::Compacted));
        // No half-written destination is left behind.
        assert!(
            !dir.parent()
                .unwrap()
                .join("session_20260104_000000_dddddddd")
                .exists()
        );
    }

    #[test]
    fn queued_message_without_commit_fails() {
        let root = tempfile::tempdir().unwrap();
        let dir = root
            .path()
            .join("queens/q/sessions/session_20260101_000000_aaaaaaaa");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("events.jsonl"), format!("{}\n",
            json!({"type": "client_input_received", "timestamp": "t1", "correlation_id": "c1", "data": {"content": "hi"}}),
        )).unwrap();
        let err =
            fork_session_dir(&dir, "session_20260102_000000_bbbbbbbb", Some("t1")).unwrap_err();
        assert!(matches!(err, ForkError::Queued));
    }

    #[test]
    fn non_ascii_content_round_trips() {
        let root = tempfile::tempdir().unwrap();
        let src = source(root.path(), "session_20260101_000000_aaaaaaaa");
        write(
            &src.join("conversations/parts/0000000001.json"),
            &json!({"seq": 1, "role": "user", "content": "你好 😀"}),
        );
        let dst = fork_session_dir(&src, "session_20260102_000000_bbbbbbbb", None).unwrap();
        let part: Value = serde_json::from_slice(
            &fs::read(dst.join("conversations/parts/0000000001.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(part["content"], "你好 😀");
    }
}
