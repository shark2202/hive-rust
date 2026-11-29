//! Unified session storage with `state.json`.
//!
//! Trace: DATA-03. Parity: `framework/storage/session_store.py`; reference
//! `go_hive/go-hive/internal/storage/session_store.go`.
//!
//! Layout: `{base_path}/sessions/session_YYYYMMDD_HHMMSS_{uuid8}/state.json`.

use std::path::{Path, PathBuf};

use uuid::Uuid;

use crate::error::{StorageError, StorageResult};
use crate::jsonfmt;
use crate::models::session_state::SessionState;
use crate::paths::{is_relative_to, resolve_existing};

/// Unified session storage.
#[derive(Clone, Debug)]
pub struct SessionStore {
    base_path: PathBuf,
    sessions_dir: PathBuf,
}

impl SessionStore {
    /// Create a store rooted at `base_path` (e.g. `~/.hive/agents/<agent>`).
    pub fn new(base_path: impl AsRef<Path>) -> Self {
        let base_path = base_path.as_ref().to_path_buf();
        let sessions_dir = base_path.join("sessions");
        Self {
            base_path,
            sessions_dir,
        }
    }

    /// Base path passed to [`SessionStore::new`].
    pub fn base_path(&self) -> &Path {
        &self.base_path
    }

    /// `{base_path}/sessions`.
    pub fn sessions_dir(&self) -> &Path {
        &self.sessions_dir
    }

    /// Generate `session_YYYYMMDD_HHMMSS_{uuid8}`.
    pub fn generate_session_id(&self) -> String {
        let timestamp = chrono::Local::now().format("%Y%m%d_%H%M%S");
        let short = Uuid::new_v4().simple().to_string();
        format!("session_{timestamp}_{}", &short[..8])
    }

    /// Resolve a session directory, rejecting ids that escape `sessions/`.
    ///
    /// Parity: `SessionStore.get_session_path` — an absolute `session_id`
    /// replaces the base path in Python, so reject it through the containment
    /// check as well.
    pub fn get_session_path(&self, session_id: &str) -> StorageResult<PathBuf> {
        let candidate = self.sessions_dir.join(session_id);
        let resolved = resolve_existing(&candidate);
        let base = resolve_existing(&self.sessions_dir);
        if !is_relative_to(&resolved, &base) {
            return Err(StorageError::InvalidSessionId(session_id.to_string()));
        }
        Ok(resolved)
    }

    /// `{session_dir}/state.json`.
    pub fn get_state_path(&self, session_id: &str) -> StorageResult<PathBuf> {
        Ok(self.get_session_path(session_id)?.join("state.json"))
    }

    /// Atomically write `state.json`.
    pub fn write_state(&self, session_id: &str, state: &SessionState) -> StorageResult<()> {
        let path = self.get_state_path(session_id)?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        jsonfmt::write_pydantic_json(&path, state)
    }

    /// Read `state.json`; `None` when absent, an error when corrupt.
    pub fn read_state(&self, session_id: &str) -> StorageResult<Option<SessionState>> {
        let path = self.get_state_path(session_id)?;
        if !path.exists() {
            return Ok(None);
        }
        let data = std::fs::read(&path)?;
        let state = serde_json::from_slice(&data)?;
        Ok(Some(state))
    }

    /// List sessions, newest `updated_at` first.
    ///
    /// Corrupt state files are skipped (upstream logs and continues). The sort
    /// key is the stored `updated_at` string, exactly as Python's
    /// `SessionTimestamps.updated_at` is typed `str`.
    pub fn list_sessions(
        &self,
        status: Option<&str>,
        goal_id: Option<&str>,
        limit: usize,
    ) -> StorageResult<Vec<SessionState>> {
        let mut sessions = Vec::new();
        let entries = match std::fs::read_dir(&self.sessions_dir) {
            Ok(entries) => entries,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(sessions),
            Err(err) => return Err(err.into()),
        };
        for entry in entries {
            let entry = entry?;
            if !entry.file_type()?.is_dir() {
                continue;
            }
            let state_path = entry.path().join("state.json");
            let Ok(data) = std::fs::read(&state_path) else {
                continue;
            };
            let Ok(state) = serde_json::from_slice::<SessionState>(&data) else {
                continue;
            };
            if let Some(status) = status
                && state.status.as_str() != status
            {
                continue;
            }
            if let Some(goal_id) = goal_id
                && state.goal_id != goal_id
            {
                continue;
            }
            sessions.push(state);
        }
        sessions.sort_by(|left, right| {
            right
                .timestamps
                .updated_at
                .as_str()
                .cmp(left.timestamps.updated_at.as_str())
        });
        sessions.truncate(limit);
        Ok(sessions)
    }

    /// Delete a session directory; `false` when it did not exist.
    pub fn delete_session(&self, session_id: &str) -> StorageResult<bool> {
        let path = self.get_session_path(session_id)?;
        if !path.exists() {
            return Ok(false);
        }
        std::fs::remove_dir_all(path)?;
        Ok(true)
    }

    /// Whether `state.json` exists.
    pub fn session_exists(&self, session_id: &str) -> StorageResult<bool> {
        Ok(self.get_state_path(session_id)?.exists())
    }
}

#[cfg(test)]
mod tests {
    // Parity: tests/test_path_traversal_fix.py::TestSessionStorePathTraversal, tests/test_session_listing_order.py
    use super::*;
    use crate::models::session_state::SessionStatus;
    use crate::timestamp::Timestamp;

    fn sample(id: &str, updated: &str) -> SessionState {
        let mut state = SessionState::new(id, "g", Timestamp::new("2026-01-01T00:00:00"));
        state.timestamps.updated_at = Timestamp::new(updated);
        state
    }

    #[test]
    fn generated_id_matches_upstream_shape() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::new(dir.path());
        let id = store.generate_session_id();
        assert!(id.starts_with("session_"));
        let parts: Vec<&str> = id.split('_').collect();
        assert_eq!(parts.len(), 4);
        assert_eq!(parts[1].len(), 8);
        assert_eq!(parts[2].len(), 6);
        assert_eq!(parts[3].len(), 8);
    }

    #[test]
    fn write_read_list_delete_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::new(dir.path());
        let state = sample("s1", "2026-01-01T00:00:02");
        store.write_state("s1", &state).unwrap();
        assert!(store.session_exists("s1").unwrap());
        let back = store.read_state("s1").unwrap().unwrap();
        assert_eq!(back, state);

        store
            .write_state("s2", &sample("s2", "2026-01-01T00:00:03"))
            .unwrap();
        let listed = store.list_sessions(None, None, 10).unwrap();
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0].session_id, "s2");

        assert!(store.delete_session("s1").unwrap());
        assert!(!store.delete_session("s1").unwrap());
        assert_eq!(store.list_sessions(None, None, 10).unwrap().len(), 1);
    }

    #[test]
    fn filters_and_limit_apply_after_sorting() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::new(dir.path());
        let mut a = sample("a", "2026-01-01T00:00:01");
        a.status = SessionStatus::Paused;
        a.goal_id = "g1".to_string();
        let mut b = sample("b", "2026-01-01T00:00:02");
        b.goal_id = "g2".to_string();
        store.write_state("a", &a).unwrap();
        store.write_state("b", &b).unwrap();

        assert_eq!(
            store.list_sessions(Some("paused"), None, 10).unwrap().len(),
            1
        );
        assert_eq!(
            store.list_sessions(None, Some("g2"), 10).unwrap()[0].session_id,
            "b"
        );
        assert_eq!(store.list_sessions(None, None, 0).unwrap().len(), 0);
    }

    #[test]
    fn missing_state_reads_none_and_corrupt_state_errors() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::new(dir.path());
        assert!(store.read_state("missing").unwrap().is_none());
        let path = store.get_state_path("bad").unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"{\"session_id\":").unwrap();
        assert!(store.read_state("bad").is_err());
        assert!(store.list_sessions(None, None, 10).unwrap().is_empty());
    }

    #[test]
    fn path_traversal_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::new(dir.path());
        for bad in ["../../etc/passwd", "../secret", "/etc/passwd"] {
            let err = store.get_session_path(bad).unwrap_err();
            assert_eq!(err.to_string(), format!("Invalid session ID: {bad}"));
        }
    }

    #[test]
    fn state_file_uses_pydantic_format_without_trailing_newline() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::new(dir.path());
        store
            .write_state("s1", &sample("s1", "2026-01-01T00:00:02"))
            .unwrap();
        let text = std::fs::read_to_string(store.get_state_path("s1").unwrap()).unwrap();
        assert!(text.starts_with("{\n  \"schema_version\""));
        assert!(!text.ends_with('\n'));
        assert!(text.contains("\"duration_ms\": 0"));
    }
}
