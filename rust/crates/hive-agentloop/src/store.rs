//! Conversation persistence (`ConversationStore`) and adapters.
//!
//! Parity: `framework/agent_loop/conversation.py::ConversationStore` and the
//! `_persist`/`restore` paths. Two implementations ship here:
//!
//! * [`MemoryConversationStore`] — the scripted test store.
//! * [`HiveSessionStore`] — adapter over `hive-session`'s
//!   [`hive_session::ConversationStore`] (parts/meta/partials).
//!
//! Deviation (reported): `hive-session`'s `Cursor` is a typed struct for the
//! session runtime, while the agent loop's cursor is an open dict
//! (`iteration`, `outputs`, `recent_responses`, …). `HiveSessionStore`
//! therefore keeps the loop cursor in a sidecar `loop_cursor.json` beside the
//! session conversation directory and leaves `cursor.json` to the session
//! runtime.

use std::collections::BTreeMap;
use std::sync::Mutex;

#[cfg(feature = "hive-session-store")]
use std::fs;
#[cfg(feature = "hive-session-store")]
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use serde_json::{Map, Value};
use thiserror::Error;

/// Errors from the conversation store.
#[derive(Debug, Error)]
pub enum StoreError {
    #[error("{0}")]
    Message(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}

pub type StoreResult<T> = Result<T, StoreError>;

/// Protocol for conversation persistence backends.
///
/// Parity: `conversation.py::ConversationStore`. Upstream's async protocol
/// maps 1:1; optional methods get default no-op implementations.
#[async_trait]
pub trait ConversationStore: Send + Sync {
    async fn write_part(&self, seq: i64, data: Value) -> StoreResult<()>;
    async fn read_parts(&self) -> StoreResult<Vec<Value>>;
    async fn write_meta(&self, data: Map<String, Value>) -> StoreResult<()>;
    async fn read_meta(&self) -> StoreResult<Option<Map<String, Value>>>;
    async fn write_cursor(&self, data: Map<String, Value>) -> StoreResult<()>;
    async fn read_cursor(&self) -> StoreResult<Option<Map<String, Value>>>;
    async fn delete_parts_before(&self, seq: i64, run_id: Option<&str>) -> StoreResult<()>;
    async fn write_partial(&self, seq: i64, data: Value) -> StoreResult<()>;
    async fn read_partial(&self, seq: i64) -> StoreResult<Option<Value>>;
    async fn read_all_partials(&self) -> StoreResult<Vec<Value>>;
    async fn clear_partial(&self, seq: i64) -> StoreResult<()>;

    /// Parity: `close` (flush/release). Default no-op.
    async fn close(&self) -> StoreResult<()> {
        Ok(())
    }

    /// Parity: `destroy` (delete the conversation). Default no-op.
    async fn destroy(&self) -> StoreResult<()> {
        Ok(())
    }
}

/// In-memory store for tests and for callers that only need resume-in-process.
#[derive(Debug, Default)]
pub struct MemoryConversationStore {
    inner: Mutex<MemoryInner>,
}

#[derive(Debug, Default)]
struct MemoryInner {
    parts: BTreeMap<i64, Value>,
    meta: Option<Map<String, Value>>,
    cursor: Option<Map<String, Value>>,
    partials: BTreeMap<i64, Value>,
}

impl MemoryConversationStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Test helper: snapshot of stored part sequence numbers.
    pub fn part_seqs(&self) -> Vec<i64> {
        self.inner.lock().unwrap().parts.keys().copied().collect()
    }

    /// Test helper: number of partial checkpoints.
    pub fn partial_count(&self) -> usize {
        self.inner.lock().unwrap().partials.len()
    }
}

#[async_trait]
impl ConversationStore for MemoryConversationStore {
    async fn write_part(&self, seq: i64, data: Value) -> StoreResult<()> {
        self.inner.lock().unwrap().parts.insert(seq, data);
        Ok(())
    }

    async fn read_parts(&self) -> StoreResult<Vec<Value>> {
        Ok(self.inner.lock().unwrap().parts.values().cloned().collect())
    }

    async fn write_meta(&self, data: Map<String, Value>) -> StoreResult<()> {
        self.inner.lock().unwrap().meta = Some(data);
        Ok(())
    }

    async fn read_meta(&self) -> StoreResult<Option<Map<String, Value>>> {
        Ok(self.inner.lock().unwrap().meta.clone())
    }

    async fn write_cursor(&self, data: Map<String, Value>) -> StoreResult<()> {
        self.inner.lock().unwrap().cursor = Some(data);
        Ok(())
    }

    async fn read_cursor(&self) -> StoreResult<Option<Map<String, Value>>> {
        Ok(self.inner.lock().unwrap().cursor.clone())
    }

    async fn delete_parts_before(&self, seq: i64, run_id: Option<&str>) -> StoreResult<()> {
        let mut inner = self.inner.lock().unwrap();
        inner.parts.retain(|existing, data| {
            if *existing >= seq {
                return true;
            }
            match run_id {
                Some(run) => data.get("run_id").and_then(Value::as_str) != Some(run),
                None => false,
            }
        });
        Ok(())
    }

    async fn write_partial(&self, seq: i64, data: Value) -> StoreResult<()> {
        self.inner.lock().unwrap().partials.insert(seq, data);
        Ok(())
    }

    async fn read_partial(&self, seq: i64) -> StoreResult<Option<Value>> {
        Ok(self.inner.lock().unwrap().partials.get(&seq).cloned())
    }

    async fn read_all_partials(&self) -> StoreResult<Vec<Value>> {
        Ok(self
            .inner
            .lock()
            .unwrap()
            .partials
            .values()
            .cloned()
            .collect())
    }

    async fn clear_partial(&self, seq: i64) -> StoreResult<()> {
        self.inner.lock().unwrap().partials.remove(&seq);
        Ok(())
    }

    async fn destroy(&self) -> StoreResult<()> {
        let mut inner = self.inner.lock().unwrap();
        inner.parts.clear();
        inner.meta = None;
        inner.cursor = None;
        inner.partials.clear();
        Ok(())
    }
}

/// Adapter over `hive-session`'s conversation directory.
#[cfg(feature = "hive-session-store")]
pub struct HiveSessionStore {
    inner: hive_session::ConversationStore,
    cursor_path: PathBuf,
}

#[cfg(feature = "hive-session-store")]
impl HiveSessionStore {
    /// Wrap an existing session conversation directory.
    pub fn new(base: impl Into<PathBuf>) -> Self {
        let inner = hive_session::ConversationStore::new(base);
        let cursor_path = inner.base().join("loop_cursor.json");
        Self { inner, cursor_path }
    }

    /// The directory this store owns.
    pub fn base(&self) -> &Path {
        self.inner.base()
    }
}

#[cfg(feature = "hive-session-store")]
#[async_trait]
impl ConversationStore for HiveSessionStore {
    async fn write_part(&self, seq: i64, data: Value) -> StoreResult<()> {
        self.inner.add_part(seq, &data).map_err(session_err)?;
        Ok(())
    }

    async fn read_parts(&self) -> StoreResult<Vec<Value>> {
        Ok(self.inner.read_parts().map_err(session_err)?)
    }

    async fn write_meta(&self, data: Map<String, Value>) -> StoreResult<()> {
        self.inner.write_meta(&data).map_err(session_err)?;
        Ok(())
    }

    async fn read_meta(&self) -> StoreResult<Option<Map<String, Value>>> {
        Ok(self.inner.read_meta().map_err(session_err)?)
    }

    async fn write_cursor(&self, data: Map<String, Value>) -> StoreResult<()> {
        hive_foundation::atomicfs::write_json(
            &self.cursor_path,
            &Value::Object(data),
            Some(0o644),
        )?;
        Ok(())
    }

    async fn read_cursor(&self) -> StoreResult<Option<Map<String, Value>>> {
        match fs::read(&self.cursor_path) {
            Ok(bytes) => match serde_json::from_slice::<Value>(&bytes) {
                Ok(Value::Object(map)) => Ok(Some(map)),
                _ => Ok(None),
            },
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(err.into()),
        }
    }

    async fn delete_parts_before(&self, seq: i64, run_id: Option<&str>) -> StoreResult<()> {
        let parts_dir = self.base().join("parts");
        let entries = match fs::read_dir(&parts_dir) {
            Ok(entries) => entries,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(err) => return Err(err.into()),
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let Some(existing) = hive_session::conversation::parse_part_seq(&name) else {
                continue;
            };
            if existing >= seq {
                continue;
            }
            if let Some(run) = run_id {
                let matching = fs::read(entry.path())
                    .ok()
                    .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
                    .and_then(|value| {
                        value
                            .get("run_id")
                            .and_then(Value::as_str)
                            .map(|value| value == run)
                    })
                    .unwrap_or(false);
                if !matching {
                    continue;
                }
            }
            match fs::remove_file(entry.path()) {
                Ok(()) => {}
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                Err(err) => return Err(err.into()),
            }
        }
        Ok(())
    }

    async fn write_partial(&self, seq: i64, data: Value) -> StoreResult<()> {
        self.inner.write_partial(seq, &data).map_err(session_err)?;
        Ok(())
    }

    async fn read_partial(&self, seq: i64) -> StoreResult<Option<Value>> {
        Ok(self.inner.read_partial(seq).map_err(session_err)?)
    }

    async fn read_all_partials(&self) -> StoreResult<Vec<Value>> {
        Ok(self.inner.read_all_partials().map_err(session_err)?)
    }

    async fn clear_partial(&self, seq: i64) -> StoreResult<()> {
        self.inner.delete_partial(seq).map_err(session_err)?;
        Ok(())
    }

    async fn destroy(&self) -> StoreResult<()> {
        if self.base().exists() {
            fs::remove_dir_all(self.base())?;
        }
        Ok(())
    }
}

#[cfg(feature = "hive-session-store")]
fn session_err(err: hive_session::SessionError) -> StoreError {
    StoreError::Message(err.to_string())
}

/// `cursor.get("next_seq")` when it is an integer.
///
/// Parity: `conversation.py::get_cursor_next_seq`.
pub fn cursor_next_seq(cursor: Option<&Map<String, Value>>) -> Option<i64> {
    cursor?.get("next_seq").and_then(Value::as_i64)
}

/// Copy the cursor with `next_seq` replaced.
///
/// Parity: `conversation.py::update_cursor_next_seq`.
pub fn update_cursor_next_seq(
    cursor: Option<&Map<String, Value>>,
    next_seq: i64,
) -> Map<String, Value> {
    let mut updated = cursor.cloned().unwrap_or_default();
    updated.insert("next_seq".to_string(), Value::from(next_seq));
    updated
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn store() -> MemoryConversationStore {
        MemoryConversationStore::new()
    }

    #[tokio::test]
    async fn memory_store_round_trips_parts_meta_cursor() {
        let store = store();
        store
            .write_part(0, json!({"seq": 0, "role": "user"}))
            .await
            .unwrap();
        store
            .write_part(1, json!({"seq": 1, "role": "assistant"}))
            .await
            .unwrap();
        assert_eq!(store.read_parts().await.unwrap().len(), 2);
        assert_eq!(store.part_seqs(), vec![0, 1]);

        let mut meta = Map::new();
        meta.insert("system_prompt".into(), json!("sys"));
        store.write_meta(meta.clone()).await.unwrap();
        assert_eq!(store.read_meta().await.unwrap(), Some(meta));

        let mut cursor = Map::new();
        cursor.insert("next_seq".into(), json!(2));
        store.write_cursor(cursor.clone()).await.unwrap();
        assert_eq!(store.read_cursor().await.unwrap(), Some(cursor));
        assert_eq!(
            cursor_next_seq(store.read_cursor().await.unwrap().as_ref()),
            Some(2)
        );
    }

    #[tokio::test]
    async fn delete_parts_before_respects_run_id() {
        let store = store();
        store
            .write_part(0, json!({"seq":0,"run_id":"a"}))
            .await
            .unwrap();
        store
            .write_part(1, json!({"seq":1,"run_id":"b"}))
            .await
            .unwrap();
        store
            .write_part(2, json!({"seq":2,"run_id":"a"}))
            .await
            .unwrap();
        store.delete_parts_before(2, Some("a")).await.unwrap();
        assert_eq!(store.part_seqs(), vec![1, 2]);
    }

    #[cfg(feature = "hive-session-store")]
    #[tokio::test]
    async fn hive_session_store_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let store = HiveSessionStore::new(dir.path());
        store
            .write_part(0, json!({"seq":0,"role":"user","content":"hi"}))
            .await
            .unwrap();
        store
            .write_part(1, json!({"seq":1,"role":"assistant","content":"yo"}))
            .await
            .unwrap();
        assert_eq!(store.read_parts().await.unwrap().len(), 2);

        let mut meta = Map::new();
        meta.insert("system_prompt".into(), json!("sys"));
        store.write_meta(meta.clone()).await.unwrap();
        assert_eq!(store.read_meta().await.unwrap(), Some(meta));

        let mut cursor = Map::new();
        cursor.insert("next_seq".into(), json!(2));
        cursor.insert("outputs".into(), json!({"k": "v"}));
        store.write_cursor(cursor.clone()).await.unwrap();
        assert_eq!(store.read_cursor().await.unwrap(), Some(cursor));

        store
            .write_partial(5, json!({"seq":5,"content":"partial"}))
            .await
            .unwrap();
        assert_eq!(store.read_all_partials().await.unwrap().len(), 1);
        store.clear_partial(5).await.unwrap();
        assert!(store.read_all_partials().await.unwrap().is_empty());

        store.delete_parts_before(1, None).await.unwrap();
        assert_eq!(store.read_parts().await.unwrap().len(), 1);
    }

    #[test]
    fn cursor_next_seq_ignores_non_integers() {
        let mut cursor = Map::new();
        cursor.insert("next_seq".into(), json!("x"));
        assert_eq!(cursor_next_seq(Some(&cursor)), None);
        let updated = update_cursor_next_seq(Some(&cursor), 7);
        assert_eq!(updated["next_seq"], json!(7));
    }
}
