//! Session directory store and checkpoints.
//!
//! Trace: DATA-12. Reference `go_hive/go-hive/internal/session` for directory
//! mechanics, but `state.json` follows the authoritative
//! `framework/schemas/session_state.py` (see `state.rs`).

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use chrono::{DateTime, Local, Utc};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::conversation::{ConversationStore, sanitize};
use crate::state::{SessionState, SessionStatus, python_iso};
use crate::{SessionError, SessionResult};

static SESSION_ID: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^session_[0-9]{8}_[0-9]{6}_[a-z0-9]{8}$").expect("valid pattern")
});

/// A directory holding sessions, artifacts and checkpoints.
#[derive(Clone, Debug)]
pub struct SessionStore {
    base: PathBuf,
}

impl SessionStore {
    pub fn new(base: impl Into<PathBuf>) -> Self {
        Self { base: base.into() }
    }

    pub fn base(&self) -> &Path {
        &self.base
    }

    /// `session_YYYYMMDD_HHMMSS_<8 hex>`.
    pub fn generate_id(&self, now: DateTime<Local>) -> String {
        let suffix = uuid::Uuid::new_v4().simple().to_string();
        format!("session_{}_{}", now.format("%Y%m%d_%H%M%S"), &suffix[..8])
    }

    /// Whether `id` has the canonical generated shape.
    pub fn valid_id(id: &str) -> bool {
        SESSION_ID.is_match(id)
    }

    /// Whether `id` may be a single path segment.
    pub fn valid_segment(id: &str) -> bool {
        !id.is_empty()
            && id.len() <= 255
            && id != "."
            && id != ".."
            && !id.contains(['/', '\\', '\0'])
    }

    /// Session directory; refuses a segment that is not a plain name.
    pub fn dir(&self, id: &str) -> SessionResult<PathBuf> {
        if !Self::valid_segment(id) {
            return Err(SessionError::Message(format!("invalid session id {id:?}")));
        }
        Ok(self.base.join(id))
    }

    /// Create the session tree and `state.json`.
    pub fn create(
        &self,
        goal_id: &str,
        now: DateTime<Local>,
    ) -> SessionResult<(SessionState, PathBuf)> {
        let id = self.generate_id(now);
        let dir = self.dir(&id)?;
        for sub in [
            "conversations/parts",
            "conversations/partials",
            "artifacts",
            "checkpoints",
            "logs",
        ] {
            fs::create_dir_all(dir.join(sub))?;
        }
        let state = SessionState::new(&id, goal_id, now);
        self.write_state(&state)?;
        let mut meta = Map::new();
        meta.insert("session_id".into(), Value::String(id));
        meta.insert("phase_id".into(), Value::String(String::new()));
        meta.insert("created_at".into(), Value::String(python_iso(now)));
        self.conversations(&state.session_id)?.write_meta(&meta)?;
        Ok((state, dir))
    }

    pub fn read_state(&self, id: &str) -> SessionResult<SessionState> {
        let path = self.dir(id)?.join("state.json");
        Ok(hive_foundation::atomicfs::read_json(&path)?)
    }

    pub fn write_state(&self, state: &SessionState) -> SessionResult<()> {
        state.validate().map_err(SessionError::Message)?;
        let path = self.dir(&state.session_id)?.join("state.json");
        hive_foundation::atomicfs::write_json(&path, state, Some(0o600))?;
        Ok(())
    }

    pub fn update_state<F>(
        &self,
        id: &str,
        now: DateTime<Local>,
        update: F,
    ) -> SessionResult<SessionState>
    where
        F: FnOnce(&mut SessionState) -> SessionResult<()>,
    {
        let mut state = self.read_state(id)?;
        update(&mut state)?;
        state.touch(now);
        self.write_state(&state)?;
        Ok(state)
    }

    /// States under the base directory, newest first; unreadable entries skipped.
    pub fn list(
        &self,
        status: Option<SessionStatus>,
        limit: usize,
    ) -> SessionResult<Vec<SessionState>> {
        let entries = match fs::read_dir(&self.base) {
            Ok(entries) => entries,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(err) => return Err(err.into()),
        };
        let mut states = Vec::new();
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false)
                || !Self::valid_id(&name)
            {
                continue;
            }
            let Ok(state) = self.read_state(&name) else {
                continue;
            };
            if let Some(wanted) = status
                && state.status != wanted
            {
                continue;
            }
            states.push(state);
            if limit > 0 && states.len() >= limit {
                break;
            }
        }
        states.sort_by_key(|state| std::cmp::Reverse(state.timestamps.started_at.clone()));
        Ok(states)
    }

    pub fn conversations(&self, id: &str) -> SessionResult<ConversationStore> {
        Ok(ConversationStore::new(self.dir(id)?.join("conversations")))
    }

    pub fn artifacts_dir(&self, id: &str) -> SessionResult<PathBuf> {
        Ok(self.dir(id)?.join("artifacts"))
    }

    pub fn logs_dir(&self, id: &str) -> SessionResult<PathBuf> {
        Ok(self.dir(id)?.join("logs"))
    }

    pub fn checkpoints(&self, id: &str) -> SessionResult<CheckpointStore> {
        Ok(CheckpointStore::new(self.dir(id)?.join("checkpoints")))
    }
}

/// One saved checkpoint.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Checkpoint {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub node: String,
    pub created_at: DateTime<Utc>,
    pub data: Map<String, Value>,
}

/// Checkpoints under a session directory, indexed by `index.json`.
#[derive(Clone, Debug)]
pub struct CheckpointStore {
    base: PathBuf,
}

impl CheckpointStore {
    pub fn new(base: impl Into<PathBuf>) -> Self {
        Self { base: base.into() }
    }

    pub fn save(&self, mut checkpoint: Checkpoint) -> SessionResult<()> {
        if checkpoint.id.is_empty() {
            return Err(SessionError::Message("checkpoint id is required".into()));
        }
        if checkpoint.created_at.timestamp_nanos_opt().is_none() {
            checkpoint.created_at = Utc::now();
        }
        let name = format!(
            "cp_{}_{}_{}.json",
            sanitize(&checkpoint.kind),
            sanitize(&checkpoint.node),
            checkpoint
                .created_at
                .timestamp_nanos_opt()
                .unwrap_or_default()
        );
        hive_foundation::atomicfs::write_json(&self.base.join(name), &checkpoint, Some(0o600))?;
        self.reindex()?;
        Ok(())
    }

    pub fn index(&self) -> SessionResult<Vec<String>> {
        match hive_foundation::atomicfs::read_json(&self.base.join("index.json")) {
            Ok(index) => Ok(index),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(err) => Err(err.into()),
        }
    }

    fn reindex(&self) -> SessionResult<()> {
        let mut names: Vec<String> = fs::read_dir(&self.base)?
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with("cp_") && name.ends_with(".json"))
            .collect();
        names.sort();
        hive_foundation::atomicfs::write_json(&self.base.join("index.json"), &names, Some(0o600))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn generated_ids_match_pattern() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::new(dir.path());
        let id = store.generate_id(Local::now());
        assert!(SessionStore::valid_id(&id), "{id}");
        assert!(SessionStore::valid_segment(&id));
        assert!(!SessionStore::valid_segment(".."));
        assert!(!SessionStore::valid_segment("a/b"));
        assert!(!SessionStore::valid_segment(""));
    }

    #[test]
    fn create_read_update_and_list() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::new(dir.path());
        let (created, path) = store.create("goal", Local::now()).unwrap();
        assert!(path.join("conversations/parts").is_dir());
        assert!(path.join("state.json").is_file());
        let loaded = store.read_state(&created.session_id).unwrap();
        assert_eq!(loaded.goal_id, "goal");
        assert_eq!(loaded.status, SessionStatus::Active);
        assert!(!loaded.timestamps.started_at.is_empty());
        assert!(loaded.timestamps.started_at.contains('T'));

        let later = Local::now() + chrono::Duration::seconds(5);
        let updated = store
            .update_state(&created.session_id, later, |state| {
                state.status = SessionStatus::Completed;
                Ok(())
            })
            .unwrap();
        assert_eq!(updated.status, SessionStatus::Completed);
        let listed = store.list(Some(SessionStatus::Completed), 10).unwrap();
        assert_eq!(listed.len(), 1);
        assert!(
            store
                .list(Some(SessionStatus::Failed), 10)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn refuses_escaping_segments() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::new(dir.path());
        assert!(store.dir("../escape").is_err());
        assert!(store.dir("ok name").is_ok());
    }

    #[test]
    fn state_file_is_private() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::new(dir.path());
        let (created, path) = store.create("goal", Local::now()).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(path.join("state.json"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
            let meta = fs::metadata(
                store
                    .conversations(&created.session_id)
                    .unwrap()
                    .base()
                    .join("meta.json"),
            )
            .unwrap()
            .permissions()
            .mode()
                & 0o777;
            assert_eq!(meta, 0o600);
        }
    }

    #[test]
    fn checkpoints_save_and_index() {
        let dir = tempfile::tempdir().unwrap();
        let store = CheckpointStore::new(dir.path());
        assert!(store.index().unwrap().is_empty());
        store
            .save(Checkpoint {
                id: "cp1".into(),
                kind: "step/one".into(),
                node: "n 1".into(),
                created_at: Utc::now(),
                data: json!({"x": 1}).as_object().unwrap().clone(),
            })
            .unwrap();
        let index = store.index().unwrap();
        assert_eq!(index.len(), 1);
        assert!(index[0].starts_with("cp_step_one_n_1_"));
        assert!(
            store
                .save(Checkpoint {
                    id: String::new(),
                    kind: "k".into(),
                    node: "n".into(),
                    created_at: Utc::now(),
                    data: Map::new(),
                })
                .is_err()
        );
    }

    #[test]
    fn conversations_and_logs_dirs() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::new(dir.path());
        let (created, path) = store.create("g", Local::now()).unwrap();
        assert_eq!(
            store.logs_dir(&created.session_id).unwrap(),
            path.join("logs")
        );
        assert_eq!(
            store.artifacts_dir(&created.session_id).unwrap(),
            path.join("artifacts")
        );
        let conversations = store.conversations(&created.session_id).unwrap();
        let meta = conversations.read_meta().unwrap().unwrap();
        assert_eq!(meta["session_id"], created.session_id);
    }
}
