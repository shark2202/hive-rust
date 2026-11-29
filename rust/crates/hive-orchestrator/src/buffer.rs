//! Shared run data buffer between graph nodes.
//!
//! Trace: RT-13. Upstream: `framework/orchestrator/node.py` (`DataBuffer`,
//! `DataBufferWriteError`). Go reference: the session backup
//! `untracked_*_repo_internal_orchestrator_buffer.go`.
//!
//! A buffer is scoped to one graph run. [`DataBuffer::with_permissions`] returns
//! a view that shares the same data and per-key locks with the parent, exactly
//! like upstream's scoped views. Reads return `serde_json::Value::Null` for a
//! missing key, mirroring Python's `dict.get`.
//!
//! `Parity-exempt`: upstream has no `merge`, typed accessors or `snapshot`
//! helper; they are thin compositions of `write`/`read_all` added for the Rust
//! runtime seam. All of them apply the same permission and hallucination
//! screening rules as [`DataBuffer::write`].

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard};

use serde::de::DeserializeOwned;
use serde_json::Value;
use thiserror::Error;

use crate::code::{char_length, contains_code_indicator};

/// Maximum character count above which string writes are screened.
const WRITE_SCREEN_THRESHOLD: usize = 5_000;

/// Code indicators used by `DataBuffer.write` (upstream list, including the
/// markdown Python fence which the validator list does not have).
const DATA_BUFFER_CODE_INDICATORS: &[&str] = &[
    "```python",
    "def ",
    "class ",
    "import ",
    "async def ",
    "from ",
    "function ",
    "const ",
    "let ",
    "=> {",
    "require(",
    "export ",
    "SELECT ",
    "INSERT ",
    "UPDATE ",
    "DELETE ",
    "DROP ",
    "<script",
    "<?php",
    "<%",
];

/// Errors from buffer permissions, write screening and typed access.
///
/// Upstream raises `PermissionError` / `DataBufferWriteError`; the message text
/// is preserved because callers can observe it (R-011).
#[derive(Debug, Error)]
pub enum DataBufferError {
    /// Upstream `PermissionError(f"Node not allowed to read key: {key}")`.
    #[error("Node not allowed to read key: {0}")]
    ReadDenied(String),
    /// Upstream `PermissionError(f"Node not allowed to write key: {key}")`.
    #[error("Node not allowed to write key: {0}")]
    WriteDenied(String),
    /// Upstream `DataBufferWriteError("Rejected suspicious content ...")`.
    #[error(
        "Rejected suspicious content for key '{key}': appears to be hallucinated code \
         ({length} chars). If this is intentional, use validate=False."
    )]
    SuspiciousContent {
        /// Key the write targeted.
        key: String,
        /// Python character length of the rejected string.
        length: usize,
    },
    /// Typed access failed to deserialize the stored JSON value.
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}

struct BufferState {
    data: Mutex<BTreeMap<String, Value>>,
    key_locks: Mutex<HashMap<String, Arc<Mutex<()>>>>,
}

impl BufferState {
    fn new() -> Self {
        Self {
            data: Mutex::new(BTreeMap::new()),
            key_locks: Mutex::new(HashMap::new()),
        }
    }
}

/// Shared typed data buffer for one graph execution.
#[derive(Clone)]
pub struct DataBuffer {
    state: Arc<BufferState>,
    allowed_read: Option<Arc<HashSet<String>>>,
    allowed_write: Option<Arc<HashSet<String>>>,
}

impl Default for DataBuffer {
    fn default() -> Self {
        Self::new()
    }
}

impl DataBuffer {
    /// Create an empty, unrestricted buffer.
    pub fn new() -> Self {
        Self {
            state: Arc::new(BufferState::new()),
            allowed_read: None,
            allowed_write: None,
        }
    }

    /// Create a restricted view sharing this buffer's data and locks.
    ///
    /// An empty key list means "no restriction", matching upstream's truthiness
    /// check on the permission set.
    pub fn with_permissions<R, W>(&self, read_keys: &[R], write_keys: &[W]) -> Self
    where
        R: AsRef<str>,
        W: AsRef<str>,
    {
        Self {
            state: Arc::clone(&self.state),
            allowed_read: permission_set(read_keys),
            allowed_write: permission_set(write_keys),
        }
    }

    fn can_read(&self, key: &str) -> bool {
        self.allowed_read
            .as_ref()
            .is_none_or(|allowed| allowed.contains(key))
    }

    fn can_write(&self, key: &str) -> bool {
        self.allowed_write
            .as_ref()
            .is_none_or(|allowed| allowed.contains(key))
    }

    fn data(&self) -> MutexGuard<'_, BTreeMap<String, Value>> {
        // INFALLIBLE: a panic in another lock holder cannot leave the map in an
        // invalid state; recover the guard instead of propagating poisoning.
        self.state
            .data
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn key_lock(&self, key: &str) -> Arc<Mutex<()>> {
        let mut locks = self
            .state
            .key_locks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        Arc::clone(locks.entry(key.to_owned()).or_default())
    }

    /// Read a key; missing keys yield [`Value::Null`].
    pub fn read(&self, key: &str) -> Result<Value, DataBufferError> {
        if !self.can_read(key) {
            return Err(DataBufferError::ReadDenied(key.to_owned()));
        }
        Ok(self.data().get(key).cloned().unwrap_or(Value::Null))
    }

    /// Typed read. A missing key yields `None` (upstream returns `None` too).
    pub fn read_typed<T: DeserializeOwned>(&self, key: &str) -> Result<Option<T>, DataBufferError> {
        let value = self.read(key)?;
        if value.is_null() {
            Ok(None)
        } else {
            Ok(Some(serde_json::from_value(value)?))
        }
    }

    /// Write a key, screening suspicious string content as upstream does.
    pub fn write(&self, key: &str, value: impl Into<Value>) -> Result<(), DataBufferError> {
        self.write_with_validation(key, value.into(), true)
    }

    /// Write a key, optionally bypassing hallucination screening.
    pub fn write_with_validation(
        &self,
        key: &str,
        value: Value,
        validate: bool,
    ) -> Result<(), DataBufferError> {
        if !self.can_write(key) {
            return Err(DataBufferError::WriteDenied(key.to_owned()));
        }
        screen_write(key, &value, validate)?;
        self.data().insert(key.to_owned(), value);
        Ok(())
    }

    /// Thread-safe write with a per-key lock (upstream `write_async`).
    ///
    /// The Rust buffer is synchronous; the per-key lock still serializes
    /// concurrent writers, which is the observable guarantee upstream provides.
    pub fn write_locked(
        &self,
        key: &str,
        value: impl Into<Value>,
        validate: bool,
    ) -> Result<(), DataBufferError> {
        if !self.can_write(key) {
            return Err(DataBufferError::WriteDenied(key.to_owned()));
        }
        let lock = self.key_lock(key);
        let _guard = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        self.write_with_validation(key, value.into(), validate)
    }

    /// Merge `(key, value)` pairs, overwriting existing keys.
    ///
    /// Each pair goes through `write_with_validation`; the first rejection stops
    /// the merge, leaving earlier keys written (matching an upstream loop).
    pub fn merge<I>(&self, values: I) -> Result<(), DataBufferError>
    where
        I: IntoIterator<Item = (String, Value)>,
    {
        for (key, value) in values {
            self.write_with_validation(&key, value, true)?;
        }
        Ok(())
    }

    /// Merge every readable key from `other`, overwriting this buffer's keys.
    pub fn merge_from(&self, other: &Self) -> Result<(), DataBufferError> {
        self.merge(other.read_all())
    }

    /// Snapshot of all readable keys, in deterministic key order.
    pub fn read_all(&self) -> BTreeMap<String, Value> {
        let data = self.data();
        match &self.allowed_read {
            None => data.clone(),
            Some(allowed) => data
                .iter()
                .filter(|(key, _)| allowed.contains(*key))
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect(),
        }
    }

    /// Alias for [`DataBuffer::read_all`] (upstream `read_all` is a snapshot).
    pub fn snapshot(&self) -> BTreeMap<String, Value> {
        self.read_all()
    }

    /// Snapshot as a JSON object.
    pub fn snapshot_json(&self) -> Value {
        Value::Object(self.read_all().into_iter().collect())
    }

    /// Number of stored keys (ignores view permissions).
    pub fn len(&self) -> usize {
        self.data().len()
    }

    /// Whether the underlying buffer has no keys.
    pub fn is_empty(&self) -> bool {
        self.data().is_empty()
    }

    /// Whether `key` is readable and present.
    pub fn contains_key(&self, key: &str) -> bool {
        self.can_read(key) && self.data().contains_key(key)
    }

    /// Key names visible to this view, in deterministic order.
    pub fn keys(&self) -> Vec<String> {
        let data = self.data();
        match &self.allowed_read {
            None => data.keys().cloned().collect(),
            Some(allowed) => data
                .keys()
                .filter(|key| allowed.contains(*key))
                .cloned()
                .collect(),
        }
    }
}

fn permission_set<K: AsRef<str>>(keys: &[K]) -> Option<Arc<HashSet<String>>> {
    if keys.is_empty() {
        return None;
    }
    Some(Arc::new(
        keys.iter().map(|key| key.as_ref().to_owned()).collect(),
    ))
}

fn screen_write(key: &str, value: &Value, validate: bool) -> Result<(), DataBufferError> {
    if !validate {
        return Ok(());
    }
    let Value::String(text) = value else {
        return Ok(());
    };
    let length = char_length(text);
    if length <= WRITE_SCREEN_THRESHOLD {
        return Ok(());
    }
    if contains_code_indicator(text, DATA_BUFFER_CODE_INDICATORS) {
        return Err(DataBufferError::SuspiciousContent {
            key: key.to_owned(),
            length,
        });
    }
    Ok(())
}
