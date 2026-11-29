//! Checkpoint storage with atomic writes and an index manifest.
//!
//! Trace: DATA-03. Parity: `framework/storage/checkpoint_store.py`; reference
//! `go_hive/go-hive/internal/storage/checkpoint_store.go`.
//!
//! Layout: `checkpoints/index.json` plus `checkpoints/{checkpoint_id}.json`.
//!
//! A corrupt `index.json` reads as `None`, matching Python. The Go port
//! rebuilds the index from `cp_*.json`; that divergence is intentional here
//! because the Python source is the semantic contract (GOAL §行为对等).

use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use crate::error::StorageResult;
use crate::jsonfmt;
use crate::models::checkpoint::{Checkpoint, CheckpointIndex, CheckpointSummary};
use crate::timestamp::parse_python_datetime;

/// Manages checkpoint files and their index.
#[derive(Debug)]
pub struct CheckpointStore {
    base_path: PathBuf,
    checkpoints_dir: PathBuf,
    index_path: PathBuf,
    index_lock: Mutex<()>,
}

impl CheckpointStore {
    /// Create a store rooted at a session directory.
    pub fn new(base_path: impl AsRef<Path>) -> Self {
        let base_path = base_path.as_ref().to_path_buf();
        let checkpoints_dir = base_path.join("checkpoints");
        let index_path = checkpoints_dir.join("index.json");
        Self {
            base_path,
            checkpoints_dir,
            index_path,
            index_lock: Mutex::new(()),
        }
    }

    /// Session directory.
    pub fn base_path(&self) -> &Path {
        &self.base_path
    }

    /// `checkpoints/`.
    pub fn checkpoints_dir(&self) -> &Path {
        &self.checkpoints_dir
    }

    /// `checkpoints/index.json`.
    pub fn index_path(&self) -> &Path {
        &self.index_path
    }

    fn lock(&self) -> MutexGuard<'_, ()> {
        self.index_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Persist a checkpoint, then update the index.
    pub fn save_checkpoint(&self, checkpoint: &Checkpoint) -> StorageResult<()> {
        std::fs::create_dir_all(&self.checkpoints_dir)?;
        let path = self
            .checkpoints_dir
            .join(format!("{}.json", checkpoint.checkpoint_id));
        jsonfmt::write_pydantic_json(&path, checkpoint)?;
        let _guard = self.lock();
        self.update_index_add(checkpoint)
    }

    /// Load a checkpoint by ID, or the latest when `checkpoint_id` is `None`.
    ///
    /// Missing or corrupt files return `None` (upstream logs and returns
    /// `None`).
    pub fn load_checkpoint(&self, checkpoint_id: Option<&str>) -> Option<Checkpoint> {
        let owned;
        let checkpoint_id = match checkpoint_id {
            Some(id) => id,
            None => {
                let index = self.load_index()?;
                owned = index.latest_checkpoint_id?;
                &owned
            }
        };
        let path = self.checkpoints_dir.join(format!("{checkpoint_id}.json"));
        if !path.exists() {
            return None;
        }
        let data = std::fs::read(path).ok()?;
        serde_json::from_slice(&data).ok()
    }

    /// Load `index.json`; `None` when absent or corrupt.
    pub fn load_index(&self) -> Option<CheckpointIndex> {
        if !self.index_path.exists() {
            return None;
        }
        let data = std::fs::read(&self.index_path).ok()?;
        serde_json::from_slice(&data).ok()
    }

    /// List checkpoint summaries, optionally filtered.
    pub fn list_checkpoints(
        &self,
        checkpoint_type: Option<&str>,
        is_clean: Option<bool>,
    ) -> Vec<CheckpointSummary> {
        let Some(index) = self.load_index() else {
            return Vec::new();
        };
        index
            .checkpoints
            .into_iter()
            .filter(|checkpoint| {
                checkpoint_type
                    .map(|value| checkpoint.checkpoint_type == value)
                    .unwrap_or(true)
            })
            .filter(|checkpoint| {
                is_clean
                    .map(|value| checkpoint.is_clean == value)
                    .unwrap_or(true)
            })
            .collect()
    }

    /// Delete a checkpoint and drop it from the index.
    ///
    /// A missing/unremovable checkpoint file returns `Ok(false)` (upstream
    /// catches the `OSError`); an index write failure surfaces as `Err`.
    pub fn delete_checkpoint(&self, checkpoint_id: &str) -> StorageResult<bool> {
        let path = self.checkpoints_dir.join(format!("{checkpoint_id}.json"));
        if !path.exists() {
            return Ok(false);
        }
        if std::fs::remove_file(&path).is_err() {
            return Ok(false);
        }
        let _guard = self.lock();
        self.update_index_remove(checkpoint_id)?;
        Ok(true)
    }

    /// Prune checkpoints older than `max_age_days`, returning the count.
    pub fn prune_checkpoints(&self, max_age_days: i64) -> StorageResult<usize> {
        let Some(index) = self.load_index() else {
            return Ok(0);
        };
        if index.checkpoints.is_empty() {
            return Ok(0);
        }
        let cutoff = chrono::Local::now().naive_local() - chrono::Duration::days(max_age_days);
        let mut old = Vec::new();
        for checkpoint in &index.checkpoints {
            if let Some(created) = parse_python_datetime(checkpoint.created_at.as_str())
                && created < cutoff
            {
                old.push(checkpoint.checkpoint_id.clone());
            }
        }
        let mut deleted = 0;
        for checkpoint_id in old {
            if self.delete_checkpoint(&checkpoint_id)? {
                deleted += 1;
            }
        }
        Ok(deleted)
    }

    /// Whether a checkpoint file exists.
    pub fn checkpoint_exists(&self, checkpoint_id: &str) -> bool {
        self.checkpoints_dir
            .join(format!("{checkpoint_id}.json"))
            .exists()
    }

    fn update_index_add(&self, checkpoint: &Checkpoint) -> StorageResult<()> {
        let mut index = self
            .load_index()
            .unwrap_or_else(|| CheckpointIndex::new(checkpoint.session_id.clone()));
        index.add_checkpoint(checkpoint);
        std::fs::create_dir_all(&self.checkpoints_dir)?;
        jsonfmt::write_pydantic_json(&self.index_path, &index)
    }

    fn update_index_remove(&self, checkpoint_id: &str) -> StorageResult<()> {
        let Some(mut index) = self.load_index() else {
            return Ok(());
        };
        index
            .checkpoints
            .retain(|checkpoint| checkpoint.checkpoint_id != checkpoint_id);
        index.total_checkpoints = index.checkpoints.len() as i64;
        if index.latest_checkpoint_id.as_deref() == Some(checkpoint_id) {
            index.latest_checkpoint_id = index
                .checkpoints
                .last()
                .map(|checkpoint| checkpoint.checkpoint_id.clone());
        }
        jsonfmt::write_pydantic_json(&self.index_path, &index)
    }
}

#[cfg(test)]
mod tests {
    // Parity: tests/test_storage.py (checkpoint store), go_hive internal/storage/reliability_test.go
    use super::*;
    use crate::models::checkpoint::Checkpoint;
    use serde_json::{Map, json};

    fn checkpoint(id: &str, clean: bool, created_at: &str) -> Checkpoint {
        Checkpoint {
            checkpoint_id: id.to_string(),
            checkpoint_type: "node_start".to_string(),
            session_id: "session-test".to_string(),
            run_id: None,
            created_at: created_at.into(),
            current_node: Some("n1".to_string()),
            next_node: None,
            execution_path: Vec::new(),
            data_buffer: Map::new(),
            accumulated_outputs: Map::new(),
            metrics_snapshot: Map::new(),
            is_clean: clean,
            description: format!("checkpoint {id}"),
            extra: Map::new(),
        }
    }

    #[test]
    fn save_and_load_latest_and_by_id() {
        let dir = tempfile::tempdir().unwrap();
        let store = CheckpointStore::new(dir.path());
        assert!(store.load_index().is_none());
        assert!(store.load_checkpoint(None).is_none());

        store
            .save_checkpoint(&checkpoint("cp-a", true, "2026-01-01T00:00:00"))
            .unwrap();
        store
            .save_checkpoint(&checkpoint("cp-b", false, "2026-01-01T00:00:01"))
            .unwrap();

        assert!(store.checkpoint_exists("cp-a"));
        assert_eq!(
            store.load_checkpoint(Some("cp-a")).unwrap().checkpoint_id,
            "cp-a"
        );
        assert_eq!(store.load_checkpoint(None).unwrap().checkpoint_id, "cp-b");

        let index = store.load_index().unwrap();
        assert_eq!(index.total_checkpoints, 2);
        assert_eq!(index.latest_checkpoint_id.as_deref(), Some("cp-b"));
    }

    #[test]
    fn list_filters_by_type_and_clean() {
        let dir = tempfile::tempdir().unwrap();
        let store = CheckpointStore::new(dir.path());
        store
            .save_checkpoint(&checkpoint("cp-a", true, "2026-01-01T00:00:00"))
            .unwrap();
        let mut dirty = checkpoint("cp-b", false, "2026-01-01T00:00:01");
        dirty.checkpoint_type = "node_complete".to_string();
        store.save_checkpoint(&dirty).unwrap();

        assert_eq!(store.list_checkpoints(None, None).len(), 2);
        assert_eq!(store.list_checkpoints(Some("node_complete"), None).len(), 1);
        assert_eq!(store.list_checkpoints(None, Some(true)).len(), 1);
        assert_eq!(
            store
                .list_checkpoints(Some("node_start"), Some(false))
                .len(),
            0
        );
    }

    #[test]
    fn delete_updates_latest_and_totals() {
        let dir = tempfile::tempdir().unwrap();
        let store = CheckpointStore::new(dir.path());
        store
            .save_checkpoint(&checkpoint("cp-a", true, "2026-01-01T00:00:00"))
            .unwrap();
        store
            .save_checkpoint(&checkpoint("cp-b", true, "2026-01-01T00:00:01"))
            .unwrap();

        assert!(store.delete_checkpoint("cp-b").unwrap());
        assert!(!store.delete_checkpoint("missing").unwrap());
        let index = store.load_index().unwrap();
        assert_eq!(index.total_checkpoints, 1);
        assert_eq!(index.latest_checkpoint_id.as_deref(), Some("cp-a"));
    }

    #[test]
    fn prune_removes_only_old_checkpoints() {
        let dir = tempfile::tempdir().unwrap();
        let store = CheckpointStore::new(dir.path());
        store
            .save_checkpoint(&checkpoint("old", true, "2000-01-01T00:00:00"))
            .unwrap();
        let fresh = crate::timestamp::Timestamp::now();
        let mut recent = checkpoint("new", true, "2000-01-01T00:00:00");
        recent.created_at = fresh;
        store.save_checkpoint(&recent).unwrap();

        assert_eq!(store.prune_checkpoints(7).unwrap(), 1);
        assert!(!store.checkpoint_exists("old"));
        assert!(store.checkpoint_exists("new"));
    }

    #[test]
    fn corrupt_index_reads_none_and_next_save_overwrites() {
        let dir = tempfile::tempdir().unwrap();
        let store = CheckpointStore::new(dir.path());
        store
            .save_checkpoint(&checkpoint("cp-a", true, "2026-01-01T00:00:00"))
            .unwrap();
        std::fs::write(store.index_path(), b"{\"checkpoints\":").unwrap();
        assert!(store.load_index().is_none());
        assert!(store.list_checkpoints(None, None).is_empty());

        store
            .save_checkpoint(&checkpoint("cp-b", true, "2026-01-01T00:00:01"))
            .unwrap();
        let index = store.load_index().unwrap();
        assert_eq!(index.total_checkpoints, 1);
        assert_eq!(index.latest_checkpoint_id.as_deref(), Some("cp-b"));
    }

    #[test]
    fn index_write_failure_is_explicit_but_checkpoint_file_survives() {
        let dir = tempfile::tempdir().unwrap();
        let store = CheckpointStore::new(dir.path());
        std::fs::create_dir_all(store.checkpoints_dir()).unwrap();
        std::fs::create_dir(store.index_path()).unwrap();

        assert!(
            store
                .save_checkpoint(&checkpoint("cp-a", true, "2026-01-01T00:00:00"))
                .is_err()
        );
        let raw = std::fs::read_to_string(store.checkpoints_dir().join("cp-a.json")).unwrap();
        let decoded: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(decoded["checkpoint_id"], json!("cp-a"));
    }

    #[test]
    fn index_uses_pydantic_format() {
        let dir = tempfile::tempdir().unwrap();
        let store = CheckpointStore::new(dir.path());
        store
            .save_checkpoint(&checkpoint("cp-a", true, "2026-01-01T00:00:00"))
            .unwrap();
        let text = std::fs::read_to_string(store.index_path()).unwrap();
        assert!(text.starts_with("{\n  \"session_id\""));
        assert!(!text.ends_with('\n'));
    }
}
