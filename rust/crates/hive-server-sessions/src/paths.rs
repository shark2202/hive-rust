//! `HIVE_HOME` session-tree lookups.
//!
//! Trace: SRV-03. Parity: `framework/server/session_manager.py` —
//! `_iter_queen_session_dirs`, `_find_queen_session_dir`,
//! `_queen_dm_session_dir`, `_colony_id_for_session_dir`,
//! `get_cold_session_info`; reference `go_hive/go-hive/internal/server/
//! session_dirs.go`, `routes_session_detail.go`.
//!
//! Layout:
//! * Queen DM session: `queens/<queen>/sessions/<session_id>/`
//! * Colony overseer: `colonies/<colony>/queens/<queen>/sessions/<session_id>/`
//!
//! A session id can exist in several colonies (a DM forked into more than one
//! colony keeps its id), so callers that need a specific directory inspect
//! every match (sorted for determinism, R-012).

use std::fs;
use std::path::{Path, PathBuf};

use hive_home::Home;
use serde_json::{Map, Value, json};

use crate::util::truthy;

/// Why a session-id lookup failed.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum PathError {
    #[error("invalid session id {0:?}")]
    InvalidSessionId(String),
}

/// Whether `id` is a safe single path segment.
///
/// Parity: `session_dirs.go::validSessionDirID` and
/// `hive_session::SessionStore::valid_segment`.
pub fn valid_session_segment(id: &str) -> bool {
    !id.is_empty() && id.len() <= 255 && id != "." && id != ".." && !id.contains(['/', '\\', '\0'])
}

fn sorted_dir_entries(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = entries
        .flatten()
        .filter(|entry| entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false))
        .map(|entry| entry.path())
        .collect();
    paths.sort();
    paths
}

/// Every directory matching `session_id`, queen DM tree first.
///
/// Parity: `session_manager.py::_iter_queen_session_dirs`.
pub fn iter_queen_session_dirs(home: &Home, session_id: &str) -> Result<Vec<PathBuf>, PathError> {
    if !valid_session_segment(session_id) {
        return Err(PathError::InvalidSessionId(session_id.to_string()));
    }
    let mut out = Vec::new();
    for queen_root in sorted_dir_entries(&home.queens_dir()) {
        let candidate = queen_root.join("sessions").join(session_id);
        if candidate.exists() {
            out.push(candidate);
        }
    }
    for colony_root in sorted_dir_entries(&home.colonies_dir()) {
        let queens_root = colony_root.join("queens");
        for queen_root in sorted_dir_entries(&queens_root) {
            let candidate = queen_root.join("sessions").join(session_id);
            if candidate.exists() {
                out.push(candidate);
            }
        }
    }
    Ok(out)
}

/// The first matching session directory, or the default queen's path.
///
/// Parity: `session_manager.py::_find_queen_session_dir` (which falls back to
/// `queens/default/sessions/<id>` so callers can treat the result as a path).
pub fn find_queen_session_dir(home: &Home, session_id: &str) -> Result<PathBuf, PathError> {
    if !valid_session_segment(session_id) {
        return Err(PathError::InvalidSessionId(session_id.to_string()));
    }
    if let Some(first) = iter_queen_session_dirs(home, session_id)?
        .into_iter()
        .next()
    {
        return Ok(first);
    }
    Ok(home.queen_session_dir("default", session_id))
}

/// The on-disk dir of a queen *DM* session (not a colony's), if any.
///
/// Parity: `routes_sessions.py::_queen_dm_session_dir`.
pub fn queen_dm_session_dir(home: &Home, session_id: &str) -> Option<PathBuf> {
    if !session_id.starts_with("session_") || session_id.contains(['/', '\\']) {
        return None;
    }
    iter_queen_session_dirs(home, session_id)
        .ok()?
        .into_iter()
        .find(|candidate| candidate.is_dir() && colony_id_for_session_dir(candidate).is_none())
}

/// The colony slug owning `session_dir`, or `None` for a queen DM session.
///
/// Parity: `session_manager.py::_colony_id_for_session_dir` and
/// `session_dirs.go::ColonyIDForSessionDir`.
pub fn colony_id_for_session_dir(session_dir: &Path) -> Option<String> {
    for parent in crate::util::ancestors(session_dir) {
        if parent
            .parent()
            .and_then(Path::file_name)
            .is_some_and(|name| name == "colonies")
        {
            return parent
                .file_name()
                .map(|name| name.to_string_lossy().into_owned());
        }
    }
    None
}

fn has_json_part(dir: &Path) -> bool {
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    entries
        .flatten()
        .any(|entry| entry.file_name().to_string_lossy().ends_with(".json"))
}

/// Directory metadata for a session that is not live in memory.
///
/// Parity: `session_manager.py::SessionManager.get_cold_session_info`.
pub fn cold_session_info(home: &Home, session_id: &str) -> Option<Value> {
    let queen_dir = find_queen_session_dir(home, session_id).ok()?;
    let convs_dir = queen_dir.join("conversations");
    if !convs_dir.exists() {
        return None;
    }

    let mut has_messages = false;
    let flat_parts = convs_dir.join("parts");
    if flat_parts.exists() && has_json_part(&flat_parts) {
        has_messages = true;
    } else if let Ok(entries) = fs::read_dir(&convs_dir) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            if name.to_string_lossy() == "parts" {
                continue;
            }
            let child = convs_dir.join(&name);
            if child.is_dir() && has_json_part(&child.join("parts")) {
                has_messages = true;
                break;
            }
        }
    }

    let mut created_at = Value::from(0.0);
    if let Ok(info) = fs::metadata(&queen_dir) {
        created_at = Value::from(stat_created_seconds(&info));
    }

    let mut agent_name = Value::Null;
    let mut agent_path = Value::Null;
    let mut colony_spawned = false;
    let mut spawned_colony_id = Value::Null;
    if let Ok(bytes) = fs::read(queen_dir.join("meta.json"))
        && let Ok(meta) = serde_json::from_slice::<Map<String, Value>>(&bytes)
    {
        agent_name = meta.get("agent_name").cloned().unwrap_or(Value::Null);
        agent_path = meta.get("agent_path").cloned().unwrap_or(Value::Null);
        if let Some(value) = meta.get("created_at").filter(|value| truthy(value)) {
            created_at = value.clone();
        }
        colony_spawned = meta.get("colony_spawned").is_some_and(truthy);
        if let Some(Value::String(id)) = meta.get("spawned_colony_id") {
            spawned_colony_id = Value::String(id.clone());
        }
    }

    Some(json!({
        "session_id": session_id,
        "cold": true,
        "live": false,
        "has_messages": has_messages,
        "created_at": created_at,
        "agent_name": agent_name,
        "agent_path": agent_path,
        "colony_spawned": colony_spawned,
        "spawned_colony_id": spawned_colony_id,
    }))
}

/// Python `st_ctime` on Unix; modification time elsewhere.
fn stat_created_seconds(info: &fs::Metadata) -> f64 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        info.ctime() as f64 + info.ctime_nsec() as f64 / 1e9
    }
    #[cfg(not(unix))]
    {
        info.modified()
            .ok()
            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|duration| duration.as_secs_f64())
            .unwrap_or(0.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn home(root: &Path) -> Home {
        Home::new(root)
    }

    fn write(path: &Path, value: &Value) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, value.to_string()).unwrap();
    }

    #[test]
    fn segment_validation_rejects_traversal() {
        assert!(valid_session_segment("session_20260101_000000_aaaaaaaa"));
        assert!(valid_session_segment("ok name"));
        assert!(!valid_session_segment(""));
        assert!(!valid_session_segment("."));
        assert!(!valid_session_segment(".."));
        assert!(!valid_session_segment("a/b"));
        assert!(!valid_session_segment("a\\b"));
        assert!(!valid_session_segment("a\0b"));
        assert!(!valid_session_segment(&"x".repeat(256)));
    }

    #[test]
    fn iterates_queen_and_colony_dirs_sorted() {
        let root = tempfile::tempdir().unwrap();
        let home = home(root.path());
        let dm_b = home.queen_session_dir("b", "session_20260102_000000_bbbbbbbb");
        let dm_a = home.queen_session_dir("a", "session_20260102_000000_bbbbbbbb");
        let colony = home.colony_queen_session_dir("c1", "q", "session_20260102_000000_bbbbbbbb");
        for dir in [&dm_b, &dm_a, &colony] {
            fs::create_dir_all(dir).unwrap();
        }
        let found = iter_queen_session_dirs(&home, "session_20260102_000000_bbbbbbbb").unwrap();
        assert_eq!(found, vec![dm_a, dm_b, colony]);
        assert_eq!(
            iter_queen_session_dirs(&home, "../escape"),
            Err(PathError::InvalidSessionId("../escape".into()))
        );
    }

    #[test]
    fn find_falls_back_to_default_queen() {
        let root = tempfile::tempdir().unwrap();
        let home = home(root.path());
        let missing = find_queen_session_dir(&home, "session_20260102_000000_bbbbbbbb").unwrap();
        assert_eq!(
            missing,
            home.queen_session_dir("default", "session_20260102_000000_bbbbbbbb")
        );
    }

    #[test]
    fn colony_id_derives_from_layout() {
        let dm = Path::new("/h/queens/q/sessions/sid");
        assert_eq!(colony_id_for_session_dir(dm), None);
        let colony = Path::new("/h/colonies/c/queens/q/sessions/sid");
        assert_eq!(colony_id_for_session_dir(colony).as_deref(), Some("c"));
        assert_eq!(
            queen_dm_session_dir(&Home::new("/h"), "session_20260101_000000_aaaaaaaa"),
            None
        );
    }

    #[test]
    fn cold_info_reports_messages_and_meta() {
        let root = tempfile::tempdir().unwrap();
        let home = home(root.path());
        let id = "session_20260101_000000_aaaaaaaa";
        let dir = home.queen_session_dir("default", id);
        write(
            &dir.join("meta.json"),
            &json!({"agent_name": "A", "created_at": 12.5, "colony_spawned": true, "spawned_colony_id": "c"}),
        );
        write(
            &dir.join("conversations/parts/0000000000.json"),
            &json!({"role": "user", "content": "hi"}),
        );
        let info = cold_session_info(&home, id).unwrap();
        assert_eq!(info["session_id"], id);
        assert_eq!(info["cold"], true);
        assert_eq!(info["live"], false);
        assert_eq!(info["has_messages"], true);
        assert_eq!(info["created_at"], 12.5);
        assert_eq!(info["agent_name"], "A");
        assert_eq!(info["colony_spawned"], true);
        assert_eq!(info["spawned_colony_id"], "c");

        let missing = cold_session_info(&home, "session_20260102_000000_bbbbbbbb");
        assert!(missing.is_none());
    }

    #[test]
    fn cold_info_handles_non_ascii_session_dir() {
        let root = tempfile::tempdir().unwrap();
        let home = home(root.path());
        let id = "session_20260101_000000_aaaaaaaa";
        let dir = home.queen_session_dir("queen-中文-🙂", id);
        write(
            &dir.join("conversations/parts/0000000000.json"),
            &json!({"role": "user", "content": "你好"}),
        );
        let info = cold_session_info(&home, id).unwrap();
        assert_eq!(info["has_messages"], true);
    }
}
