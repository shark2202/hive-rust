//! Sidecar summary cache for cold-session listings.
//!
//! Trace: DATA-03. Parity: `framework/storage/session_summary.py`; reference
//! `go_hive/go-hive/internal/storage/session_summary.go`.
//!
//! `summary.json` mirrors the expensive fields the session list needs
//! (`message_count`, `last_message`, `last_active_at`, `last_part_seq`).
//! Writes are best-effort and never break the part-write path.

use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::jsonfmt;

const SUMMARY_FILENAME: &str = "summary.json";
const LAST_MESSAGE_MAX_CHARS: usize = 120;
const STALE_TOLERANCE_SECONDS: f64 = 0.001;

/// Cached session summary.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
pub struct SessionSummary {
    /// Client-facing message count.
    #[serde(default)]
    pub message_count: i64,
    /// Latest assistant snippet (max 120 chars).
    #[serde(default)]
    pub last_message: Option<String>,
    /// Wall-clock of the most recent activity.
    #[serde(default)]
    pub last_active_at: f64,
    /// Highest part sequence seen.
    #[serde(default)]
    pub last_part_seq: Option<i64>,
    /// Unknown upstream fields.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// Whether a part appears in the client-visible chat list.
///
/// Mirrors `SessionManager.list_cold_sessions` so cached counts agree with a
/// full rebuild.
pub fn is_client_facing(part: &Map<String, Value>) -> bool {
    if json_truthy(part.get("is_transition_marker")) {
        return false;
    }
    let role = part.get("role").and_then(Value::as_str);
    if role == Some("tool") {
        return false;
    }
    if role == Some("assistant") && json_truthy(part.get("tool_calls")) {
        return false;
    }
    true
}

/// Render a part's `content` field as a flat string.
pub fn extract_text(content: Option<&Value>) -> String {
    match content {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(blocks)) => {
            let mut texts = Vec::new();
            for block in blocks {
                let Value::Object(block) = block else {
                    continue;
                };
                if block.get("type").and_then(Value::as_str) != Some("text") {
                    continue;
                }
                if let Some(text) = block.get("text").and_then(Value::as_str) {
                    texts.push(text.to_string());
                }
            }
            texts.join(" ")
        }
        _ => String::new(),
    }
}

/// `{session_dir}/summary.json`.
pub fn summary_path(session_dir: &Path) -> PathBuf {
    session_dir.join(SUMMARY_FILENAME)
}

/// Read the cached summary; `None` when missing or corrupt.
pub fn read_summary(session_dir: &Path) -> Option<SessionSummary> {
    let data = std::fs::read(summary_path(session_dir)).ok()?;
    serde_json::from_slice(&data).ok()
}

/// Whether the summary is missing or older than the latest part write.
pub fn is_stale(session_dir: &Path) -> bool {
    let path = summary_path(session_dir);
    let Ok(info) = std::fs::metadata(&path) else {
        return true;
    };
    let summary_mtime = file_mtime_seconds(&info);

    let conversations = session_dir.join("conversations");
    let Ok(children) = std::fs::read_dir(&conversations) else {
        return false;
    };

    let mut candidates = vec![conversations.join("parts")];
    for child in children.flatten() {
        if child.file_type().map(|kind| kind.is_dir()).unwrap_or(false)
            && child.file_name() != "parts"
        {
            candidates.push(child.path().join("parts"));
        }
    }
    for dir in candidates {
        let Ok(info) = std::fs::metadata(&dir) else {
            continue;
        };
        if file_mtime_seconds(&info) > summary_mtime + STALE_TOLERANCE_SECONDS {
            return true;
        }
    }
    false
}

/// Fold `part` into the cached summary (best-effort, errors swallowed).
pub fn update_summary(session_dir: &Path, part: &Map<String, Value>) {
    if !is_client_facing(part) {
        return;
    }
    let existing = read_summary(session_dir).unwrap_or_default();
    let message_count = existing.message_count + 1;
    let mut last_active_at = existing.last_active_at;
    let mut last_message = existing.last_message;

    if let Some(timestamp) = part.get("created_at").and_then(json_number)
        && timestamp > last_active_at
    {
        last_active_at = timestamp;
    }

    if part.get("role").and_then(Value::as_str) == Some("assistant") {
        let text = extract_text(part.get("content"));
        let text = text.trim();
        if !text.is_empty() {
            last_message = Some(truncate_chars(text, LAST_MESSAGE_MAX_CHARS));
        }
    }

    let last_part_seq = part
        .get("seq")
        .and_then(json_int)
        .or(existing.last_part_seq);

    write_summary(
        session_dir,
        &SessionSummary {
            message_count,
            last_message,
            last_active_at,
            last_part_seq,
            extra: Map::new(),
        },
    );
}

/// Full-scan rebuild; writes and returns the fresh summary.
pub fn rebuild_summary(session_dir: &Path) -> Option<SessionSummary> {
    let conversations = session_dir.join("conversations");
    if !conversations.exists() {
        return None;
    }

    let mut all_parts: Vec<Map<String, Value>> = Vec::new();
    collect_parts(&conversations.join("parts"), &mut all_parts);
    if let Ok(children) = std::fs::read_dir(&conversations) {
        for child in children.flatten() {
            let Ok(file_type) = child.file_type() else {
                continue;
            };
            if file_type.is_dir() && child.file_name() != "parts" {
                collect_parts(&child.path().join("parts"), &mut all_parts);
            }
        }
    }

    let mut client_messages: Vec<&Map<String, Value>> = all_parts
        .iter()
        .filter(|part| is_client_facing(part))
        .collect();
    client_messages.sort_by(|left, right| {
        sort_key(left)
            .partial_cmp(&sort_key(right))
            .unwrap_or(std::cmp::Ordering::Equal)
    });

    let mut last_active_at = 0.0;
    let mut last_message = None;
    if let Some(latest) = client_messages.last() {
        if let Some(timestamp) = latest.get("created_at").and_then(json_number) {
            last_active_at = timestamp;
        }
        for message in client_messages.iter().rev() {
            if message.get("role").and_then(Value::as_str) != Some("assistant") {
                continue;
            }
            let text = extract_text(message.get("content"));
            let text = text.trim();
            if !text.is_empty() {
                last_message = Some(truncate_chars(text, LAST_MESSAGE_MAX_CHARS));
                break;
            }
        }
    }

    let last_part_seq = all_parts
        .iter()
        .filter_map(|part| part.get("seq").and_then(json_int))
        .max();

    let summary = SessionSummary {
        message_count: client_messages.len() as i64,
        last_message,
        last_active_at,
        last_part_seq,
        extra: Map::new(),
    };
    write_summary(session_dir, &summary);
    Some(summary)
}

fn collect_parts(parts_dir: &Path, out: &mut Vec<Map<String, Value>>) {
    let Ok(entries) = std::fs::read_dir(parts_dir) else {
        return;
    };
    let mut files = Vec::new();
    for entry in entries.flatten() {
        if entry.file_type().map(|kind| kind.is_dir()).unwrap_or(true) {
            continue;
        }
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if !name.ends_with(".json") {
            continue;
        }
        files.push(entry.path());
    }
    files.sort_by(|left, right| left.file_name().cmp(&right.file_name()));
    for path in files {
        let Ok(data) = std::fs::read(&path) else {
            continue;
        };
        let Ok(Value::Object(mut part)) = serde_json::from_slice(&data) else {
            continue;
        };
        if !part.contains_key("created_at") {
            let Ok(info) = std::fs::metadata(&path) else {
                continue;
            };
            part.insert(
                "created_at".to_string(),
                Value::from(file_mtime_seconds(&info)),
            );
        }
        out.push(part);
    }
}

fn write_summary(session_dir: &Path, summary: &SessionSummary) {
    let path = summary_path(session_dir);
    if let Some(parent) = path.parent()
        && std::fs::create_dir_all(parent).is_err()
    {
        return;
    }
    let _ = jsonfmt::write_python_json(&path, summary);
}

fn file_mtime_seconds(info: &std::fs::Metadata) -> f64 {
    info.modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_secs_f64())
        .unwrap_or(0.0)
}

fn truncate_chars(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

fn json_truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(flag)) => *flag,
        Some(Value::String(text)) => !text.is_empty(),
        Some(Value::Number(number)) => number.as_f64().is_some_and(|value| value != 0.0),
        Some(Value::Array(items)) => !items.is_empty(),
        Some(Value::Object(map)) => !map.is_empty(),
    }
}

fn json_number(value: &Value) -> Option<f64> {
    match value {
        Value::Number(number) => number.as_f64(),
        Value::Bool(flag) => Some(if *flag { 1.0 } else { 0.0 }),
        _ => None,
    }
}

fn json_int(value: &Value) -> Option<i64> {
    let number = json_number(value)?;
    if number.trunc() != number {
        return None;
    }
    Some(number as i64)
}

fn sort_key(part: &Map<String, Value>) -> f64 {
    part.get("created_at")
        .and_then(json_number)
        .or_else(|| part.get("seq").and_then(json_number))
        .unwrap_or(0.0)
}

#[cfg(test)]
mod tests {
    // Parity: tests/test_session_summary.py
    use super::*;
    use serde_json::json;

    fn map(value: Value) -> Map<String, Value> {
        value.as_object().unwrap().clone()
    }

    fn make_session_dir() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let session = dir.path().join("session_x");
        std::fs::create_dir_all(session.join("conversations/parts")).unwrap();
        (dir, session)
    }

    fn write_part(session: &Path, seq: i64, data: Value) {
        let path = session
            .join("conversations/parts")
            .join(format!("{seq:010}.json"));
        std::fs::write(path, serde_json::to_vec(&data).unwrap()).unwrap();
    }

    #[test]
    fn client_facing_predicate_matches_upstream() {
        assert!(is_client_facing(&map(
            json!({"role": "user", "content": "hi"})
        )));
        assert!(is_client_facing(&map(
            json!({"role": "assistant", "content": "ok"})
        )));
        assert!(!is_client_facing(&map(
            json!({"role": "tool", "content": "x"})
        )));
        assert!(!is_client_facing(&map(
            json!({"role": "assistant", "content": "", "tool_calls": [{"id": "1"}]})
        )));
        assert!(!is_client_facing(&map(
            json!({"is_transition_marker": true})
        )));
    }

    #[test]
    fn extract_text_handles_strings_and_anthropic_blocks() {
        assert_eq!(extract_text(Some(&json!("hello"))), "hello");
        assert_eq!(
            extract_text(Some(&json!([
                {"type": "text", "text": "block one"},
                {"type": "text", "text": "block two"}
            ]))),
            "block one block two"
        );
        assert_eq!(extract_text(Some(&json!([{"type": "image"}]))), "");
        assert_eq!(extract_text(None), "");
    }

    #[test]
    fn rebuild_empty_session_persists_zero_summary() {
        let (_dir, session) = make_session_dir();
        let summary = rebuild_summary(&session).unwrap();
        assert_eq!(summary.message_count, 0);
        assert!(summary.last_message.is_none());
        assert_eq!(summary.last_active_at, 0.0);
        assert!(summary_path(&session).exists());
    }

    #[test]
    fn rebuild_counts_only_client_facing_parts() {
        let (_dir, session) = make_session_dir();
        write_part(
            &session,
            0,
            json!({"role": "user", "content": "hello", "seq": 0, "created_at": 1.0}),
        );
        write_part(
            &session,
            1,
            json!({"role": "assistant", "content": "", "tool_calls": [{"id": "1"}], "seq": 1, "created_at": 2.0}),
        );
        write_part(
            &session,
            2,
            json!({"role": "tool", "content": "result", "seq": 2, "created_at": 3.0}),
        );
        write_part(
            &session,
            3,
            json!({"role": "assistant", "content": "answer", "seq": 3, "created_at": 4.0}),
        );

        let summary = rebuild_summary(&session).unwrap();
        assert_eq!(summary.message_count, 2);
        assert_eq!(summary.last_message.as_deref(), Some("answer"));
        assert_eq!(summary.last_active_at, 4.0);
        assert_eq!(summary.last_part_seq, Some(3));
    }

    #[test]
    fn rebuild_truncates_long_message_by_characters() {
        let (_dir, session) = make_session_dir();
        let long: String = "a".repeat(500);
        write_part(
            &session,
            0,
            json!({"role": "assistant", "content": long, "seq": 0, "created_at": 1.0}),
        );
        let summary = rebuild_summary(&session).unwrap();
        assert_eq!(summary.last_message.unwrap().chars().count(), 120);
    }

    #[test]
    fn rebuild_handles_node_based_layout() {
        let dir = tempfile::tempdir().unwrap();
        let session = dir.path().join("sess");
        for node in ["node_a", "node_b"] {
            std::fs::create_dir_all(session.join("conversations").join(node).join("parts"))
                .unwrap();
        }
        std::fs::write(
            session.join("conversations/node_a/parts/0000000000.json"),
            br#"{"role":"user","content":"hi","seq":0,"created_at":1.0}"#,
        )
        .unwrap();
        std::fs::write(
            session.join("conversations/node_b/parts/0000000001.json"),
            br#"{"role":"assistant","content":"yo","seq":1,"created_at":2.0}"#,
        )
        .unwrap();
        let summary = rebuild_summary(&session).unwrap();
        assert_eq!(summary.message_count, 2);
        assert_eq!(summary.last_message.as_deref(), Some("yo"));
    }

    #[test]
    fn update_increments_and_keeps_prior_assistant_snippet() {
        let (_dir, session) = make_session_dir();
        update_summary(
            &session,
            &map(json!({"role": "assistant", "content": "answer", "seq": 0, "created_at": 1.0})),
        );
        let summary = read_summary(&session).unwrap();
        assert_eq!(summary.message_count, 1);
        assert_eq!(summary.last_active_at, 1.0);
        assert_eq!(summary.last_message.as_deref(), Some("answer"));

        update_summary(
            &session,
            &map(json!({"role": "user", "content": "next q", "seq": 1, "created_at": 2.0})),
        );
        let summary = read_summary(&session).unwrap();
        assert_eq!(summary.message_count, 2);
        assert_eq!(summary.last_message.as_deref(), Some("answer"));
        assert_eq!(summary.last_active_at, 2.0);
        assert_eq!(summary.last_part_seq, Some(1));
    }

    #[test]
    fn update_skips_non_client_parts() {
        let (_dir, session) = make_session_dir();
        update_summary(
            &session,
            &map(json!({"role": "tool", "content": "x", "seq": 0, "created_at": 1.0})),
        );
        update_summary(
            &session,
            &map(
                json!({"role": "assistant", "content": "", "tool_calls": [{"id": "x"}], "seq": 1, "created_at": 2.0}),
            ),
        );
        assert!(read_summary(&session).is_none());
    }

    #[test]
    fn stale_detection() {
        let (_dir, session) = make_session_dir();
        assert!(is_stale(&session));
        update_summary(
            &session,
            &map(json!({"role": "assistant", "content": "x", "seq": 0, "created_at": 1.0})),
        );
        assert!(!is_stale(&session));

        std::thread::sleep(std::time::Duration::from_millis(50));
        write_part(
            &session,
            1,
            json!({"role": "assistant", "content": "y", "seq": 1}),
        );
        assert!(is_stale(&session));
    }

    #[test]
    fn rebuild_skips_corrupt_and_foreign_files() {
        let (_dir, session) = make_session_dir();
        write_part(
            &session,
            0,
            json!({"role": "user", "content": "hello", "seq": 0, "created_at": 1700000000}),
        );
        write_part(
            &session,
            1,
            json!({"role": "assistant", "content": "hi there", "seq": 1, "created_at": 1700000001}),
        );
        let parts = session.join("conversations/parts");
        std::fs::write(parts.join("0000000002.json"), br#"{"seq":2,"role":"#).unwrap();
        std::fs::write(parts.join("notes.txt"), b"ignored").unwrap();

        let summary = rebuild_summary(&session).unwrap();
        assert_eq!(summary.message_count, 2);
        assert_eq!(summary.last_message.as_deref(), Some("hi there"));
    }

    #[test]
    fn summary_file_uses_python_format_owner_only() {
        let (_dir, session) = make_session_dir();
        write_part(&session, 0, json!({"role": "user", "content": "hi"}));
        rebuild_summary(&session).unwrap();
        let path = summary_path(&session);
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.starts_with("{\"message_count\""));
        assert!(!text.ends_with('\n'));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
    }

    #[test]
    fn missing_conversations_directory_returns_none() {
        let dir = tempfile::tempdir().unwrap();
        assert!(rebuild_summary(dir.path()).is_none());
    }
}
