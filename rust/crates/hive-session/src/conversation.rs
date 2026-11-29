//! Conversation parts, cursor and partial tool calls.
//!
//! Parity: `go_hive/go-hive/internal/session` (ConversationStore);
//! upstream `framework/storage/conversation_store.py`.

use std::fs;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::{SessionError, SessionResult};

/// Persisted loop cursor (`cursor.json`).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Cursor {
    pub iteration: i64,
    pub turn: i64,
    pub accumulated_output: String,
    pub tool_calls: i64,
    pub stall_repeat: i64,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub last_fingerprint: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_inputs: Option<Vec<Map<String, Value>>>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub park_reason: String,
    #[serde(default = "now_utc")]
    pub updated_at: DateTime<Utc>,
}

fn now_utc() -> DateTime<Utc> {
    Utc::now()
}

impl Default for Cursor {
    fn default() -> Self {
        Self {
            iteration: 0,
            turn: 0,
            accumulated_output: String::new(),
            tool_calls: 0,
            stall_repeat: 0,
            last_fingerprint: String::new(),
            pending_inputs: None,
            park_reason: String::new(),
            updated_at: now_utc(),
        }
    }
}

/// One session's conversation directory.
#[derive(Clone, Debug)]
pub struct ConversationStore {
    base: PathBuf,
}

impl ConversationStore {
    pub fn new(base: impl Into<PathBuf>) -> Self {
        Self { base: base.into() }
    }

    pub fn base(&self) -> &Path {
        &self.base
    }

    fn parts_dir(&self) -> PathBuf {
        self.base.join("parts")
    }

    /// Write one conversation part under a sequence number.
    pub fn add_part(&self, seq: i64, data: &Value) -> SessionResult<()> {
        if seq < 0 {
            return Err(SessionError::Message("negative part sequence".into()));
        }
        hive_foundation::atomicfs::write_json(
            &self.parts_dir().join(format!("{seq:010}.json")),
            data,
            Some(0o600),
        )?;
        Ok(())
    }

    /// Next sequence follows the highest part on disk (compaction deletes).
    pub fn next_seq(&self) -> SessionResult<i64> {
        let entries = match fs::read_dir(self.parts_dir()) {
            Ok(entries) => entries,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(0),
            Err(err) => return Err(err.into()),
        };
        let mut max_seq = -1;
        for entry in entries.flatten() {
            if entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false) {
                continue;
            }
            if let Some(seq) = parse_part_seq(&entry.file_name().to_string_lossy()) {
                max_seq = max_seq.max(seq);
            }
        }
        Ok(max_seq + 1)
    }

    /// All readable parts, ordered by file name; corrupt parts are skipped.
    pub fn read_parts(&self) -> SessionResult<Vec<Value>> {
        let entries = match fs::read_dir(self.parts_dir()) {
            Ok(entries) => entries,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(err) => return Err(err.into()),
        };
        let mut names: Vec<String> = entries
            .flatten()
            .filter(|entry| !entry.file_type().map(|k| k.is_dir()).unwrap_or(false))
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.ends_with(".json"))
            .collect();
        names.sort();
        let mut parts = Vec::with_capacity(names.len());
        for name in names {
            if let Ok(text) = fs::read(self.parts_dir().join(&name))
                && let Ok(part) = serde_json::from_slice::<Value>(&text)
            {
                parts.push(part);
            }
        }
        Ok(parts)
    }

    pub fn part_count(&self) -> usize {
        self.read_parts().map(|parts| parts.len()).unwrap_or(0)
    }

    pub fn write_meta(&self, data: &Map<String, Value>) -> SessionResult<()> {
        hive_foundation::atomicfs::write_json(&self.base.join("meta.json"), data, Some(0o600))?;
        Ok(())
    }

    /// Read `meta.json`; a missing or corrupt derived file reads as `None`.
    pub fn read_meta(&self) -> SessionResult<Option<Map<String, Value>>> {
        Ok(read_derived_json(&self.base.join("meta.json")))
    }

    pub fn write_cursor(&self, cursor: &Cursor) -> SessionResult<()> {
        hive_foundation::atomicfs::write_json(&self.base.join("cursor.json"), cursor, Some(0o600))?;
        Ok(())
    }

    pub fn read_cursor(&self) -> SessionResult<Option<Cursor>> {
        Ok(read_derived_json(&self.base.join("cursor.json")))
    }

    fn partials_dir(&self) -> PathBuf {
        self.base.join("partials")
    }

    /// Write a partial assistant checkpoint keyed by conversation seq.
    pub fn write_partial(&self, seq: i64, data: &Value) -> SessionResult<()> {
        if seq < 0 {
            return Err(SessionError::Message("negative partial sequence".into()));
        }
        hive_foundation::atomicfs::write_json(
            &self.partials_dir().join(format!("{seq:010}.json")),
            data,
            Some(0o600),
        )?;
        Ok(())
    }

    /// Read one partial by seq; a missing or corrupt file reads as `None`.
    pub fn read_partial(&self, seq: i64) -> SessionResult<Option<Value>> {
        let path = self.partials_dir().join(format!("{seq:010}.json"));
        match fs::read(&path) {
            Ok(bytes) => Ok(serde_json::from_slice(&bytes).ok()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(err.into()),
        }
    }

    /// All readable partials, ordered by seq; corrupt files are skipped.
    pub fn read_all_partials(&self) -> SessionResult<Vec<Value>> {
        let entries = match fs::read_dir(self.partials_dir()) {
            Ok(entries) => entries,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(err) => return Err(err.into()),
        };
        let mut paths: Vec<PathBuf> = entries
            .flatten()
            .filter(|entry| !entry.file_type().map(|k| k.is_dir()).unwrap_or(false))
            .filter(|entry| parse_part_seq(&entry.file_name().to_string_lossy()).is_some())
            .map(|entry| entry.path())
            .collect();
        paths.sort();
        let mut out = Vec::with_capacity(paths.len());
        for path in paths {
            let Ok(bytes) = fs::read(&path) else {
                continue;
            };
            if let Ok(value) = serde_json::from_slice::<Value>(&bytes) {
                out.push(value);
            }
        }
        Ok(out)
    }

    pub fn delete_partial(&self, seq: i64) -> SessionResult<()> {
        let path = self.partials_dir().join(format!("{seq:010}.json"));
        match fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(err.into()),
        }
    }
}

fn read_derived_json<T: serde::de::DeserializeOwned>(path: &Path) -> Option<T> {
    let bytes = fs::read(path).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// Replace everything but ASCII alphanumerics, `-` and `_` with `_`.
pub fn sanitize(value: &str) -> String {
    value
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                ch
            } else {
                '_'
            }
        })
        .collect()
}

/// Parse `0000000123.json` to 123.
pub fn parse_part_seq(name: &str) -> Option<i64> {
    name.strip_suffix(".json")?.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parts_follow_highest_sequence_and_skip_corrupt() {
        let dir = tempfile::tempdir().unwrap();
        let store = ConversationStore::new(dir.path());
        assert_eq!(store.next_seq().unwrap(), 0);
        store.add_part(0, &json!({"seq": 0})).unwrap();
        store.add_part(2, &json!({"seq": 2})).unwrap();
        fs::write(dir.path().join("parts/0000000001.json"), b"{bad").unwrap();
        assert_eq!(store.next_seq().unwrap(), 3);
        let parts = store.read_parts().unwrap();
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0]["seq"], 0);
        assert_eq!(parts[1]["seq"], 2);
    }

    #[test]
    fn cursor_round_trip_and_corrupt_fallback() {
        let dir = tempfile::tempdir().unwrap();
        let store = ConversationStore::new(dir.path());
        let cursor = Cursor {
            iteration: 4,
            turn: 2,
            ..Cursor::default()
        };
        store.write_cursor(&cursor).unwrap();
        let back = store.read_cursor().unwrap().unwrap();
        assert_eq!(back.iteration, 4);
        fs::write(dir.path().join("cursor.json"), b"{truncated").unwrap();
        assert!(store.read_cursor().unwrap().is_none());
        assert!(store.read_meta().unwrap().is_none());
    }

    #[test]
    fn partials_are_keyed_by_seq_and_restored_in_order() {
        let dir = tempfile::tempdir().unwrap();
        let store = ConversationStore::new(dir.path());
        store.write_partial(12, &json!({"seq": 12})).unwrap();
        store.write_partial(7, &json!({"seq": 7})).unwrap();
        assert!(dir.path().join("partials/0000000012.json").exists());
        assert_eq!(store.read_partial(7).unwrap().unwrap()["seq"], 7);
        assert!(store.read_partial(99).unwrap().is_none());
        let all = store.read_all_partials().unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!(all[0]["seq"], 7);
        assert_eq!(all[1]["seq"], 12);
        store.delete_partial(7).unwrap();
        store.delete_partial(7).unwrap();
        assert!(store.write_partial(-1, &json!({})).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn conversation_files_are_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let store = ConversationStore::new(dir.path());
        store.add_part(0, &json!({})).unwrap();
        store.write_meta(&serde_json::Map::new()).unwrap();
        store.write_partial(1, &json!({})).unwrap();
        for path in [
            dir.path().join("parts/0000000000.json"),
            dir.path().join("meta.json"),
            dir.path().join("partials/0000000001.json"),
        ] {
            let mode = fs::metadata(path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
    }

    #[test]
    fn parse_part_seq_rejects_non_parts() {
        assert_eq!(parse_part_seq("0000000007.json"), Some(7));
        assert_eq!(parse_part_seq("x.json"), None);
        assert_eq!(parse_part_seq("1.txt"), None);
    }
}
