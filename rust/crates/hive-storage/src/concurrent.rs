//! Thread-safe run storage with caching and batched writes.
//!
//! Trace: DATA-03. Parity: `framework/storage/concurrent.py`; reference
//! `go_hive/go-hive/internal/storage/concurrent.go`.
//!
//! Python's asyncio queue becomes a background thread guarded by a mutex. The
//! observable contract is unchanged: `save_run(immediate=false)` defers the
//! write while the storage is running, `stop()` flushes it, and reads are
//! served from a TTL cache.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::error::{StorageError, StorageResult};
use crate::jsonfmt;
use crate::models::run::{Run, RunSummary};

/// A cached run or summary.
#[derive(Clone, Debug)]
pub enum CacheValue {
    /// Full run.
    Run(Box<Run>),
    /// Condensed summary.
    Summary(Box<RunSummary>),
}

/// Cached value with its insertion timestamp.
#[derive(Clone, Debug)]
pub struct CacheEntry {
    /// Cached value.
    pub value: CacheValue,
    /// Monotonic insertion time.
    pub timestamp: Instant,
}

impl CacheEntry {
    fn now(value: CacheValue) -> Self {
        Self {
            value,
            timestamp: Instant::now(),
        }
    }

    /// Whether the entry is older than `ttl` seconds.
    pub fn is_expired(&self, ttl: f64) -> bool {
        self.timestamp.elapsed().as_secs_f64() > ttl
    }
}

/// Cache statistics.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct CacheStats {
    /// Total entries.
    pub total_entries: usize,
    /// Expired entries.
    pub expired_entries: usize,
    /// Live entries.
    pub valid_entries: usize,
}

/// Storage statistics.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StorageStats {
    /// Number of run files.
    pub total_runs: usize,
    /// Storage root.
    pub storage_path: PathBuf,
    /// Cache statistics.
    pub cache: CacheStats,
    /// Queued writes.
    pub pending_writes: usize,
    /// Whether the batch writer is running.
    pub running: bool,
}

#[derive(Debug, Default)]
struct Inner {
    cache: HashMap<String, CacheEntry>,
    pending: Vec<Run>,
    running: bool,
    stop: Option<Arc<AtomicBool>>,
    handle: Option<JoinHandle<()>>,
}

/// Thread-safe storage backend with file locking and batch writes.
#[derive(Debug)]
pub struct ConcurrentStorage {
    base_path: PathBuf,
    inner: Arc<Mutex<Inner>>,
    cache_ttl: f64,
    batch_interval: Duration,
    max_batch_size: usize,
}

impl ConcurrentStorage {
    /// Create a storage backend.
    ///
    /// `max_locks` is accepted for API parity with the Python constructor; the
    /// weak-reference lock eviction it controls is an optimization, not
    /// observable behaviour.
    pub fn new(
        base_path: impl AsRef<Path>,
        cache_ttl: f64,
        batch_interval: f64,
        max_batch_size: usize,
        _max_locks: usize,
    ) -> Self {
        Self {
            base_path: base_path.as_ref().to_path_buf(),
            inner: Arc::new(Mutex::new(Inner::default())),
            cache_ttl,
            batch_interval: Duration::from_secs_f64(if batch_interval > 0.0 {
                batch_interval
            } else {
                0.1
            }),
            max_batch_size: if max_batch_size == 0 {
                100
            } else {
                max_batch_size
            },
        }
    }

    /// Constructor with upstream defaults (60s TTL, 0.1s batch interval).
    pub fn with_defaults(base_path: impl AsRef<Path>) -> Self {
        Self::new(base_path, 60.0, 0.1, 100, 1000)
    }

    /// Storage root.
    pub fn base_path(&self) -> &Path {
        &self.base_path
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Start the batch writer (idempotent).
    pub fn start(&self) {
        let mut inner = self.lock();
        if inner.running {
            return;
        }
        inner.running = true;
        let stop = Arc::new(AtomicBool::new(false));
        inner.stop = Some(Arc::clone(&stop));
        let inner_arc = Arc::clone(&self.inner);
        let base = self.base_path.clone();
        let interval = self.batch_interval;
        let max_batch = self.max_batch_size;
        inner.handle = Some(thread::spawn(move || {
            while !stop.load(Ordering::SeqCst) {
                thread::sleep(interval);
                flush_pending(&inner_arc, &base, max_batch);
            }
            flush_pending(&inner_arc, &base, max_batch);
        }));
    }

    /// Stop the batch writer and flush pending writes (idempotent).
    pub fn stop(&self) {
        let (stop, handle) = {
            let mut inner = self.lock();
            if !inner.running {
                return;
            }
            inner.running = false;
            (inner.stop.take(), inner.handle.take())
        };
        if let Some(stop) = stop {
            stop.store(true, Ordering::SeqCst);
        }
        if let Some(handle) = handle {
            let _ = handle.join();
        }
        flush_pending(&self.inner, &self.base_path, self.max_batch_size);
    }

    /// Whether the batch writer is running.
    pub fn running(&self) -> bool {
        self.lock().running
    }

    /// Save a run. `immediate` bypasses batching.
    pub fn save_run(&self, run: &Run, immediate: bool) -> StorageResult<()> {
        {
            let mut inner = self.lock();
            inner.cache.remove(&summary_key(&run.id));
            if !immediate && inner.running {
                inner.pending.push(run.clone());
                return Ok(());
            }
        }
        self.save_run_file(run)?;
        let mut inner = self.lock();
        inner.cache.insert(
            run_key(&run.id),
            CacheEntry::now(CacheValue::Run(Box::new(run.clone()))),
        );
        Ok(())
    }

    /// Load a run, optionally from cache.
    pub fn load_run(&self, run_id: &str, use_cache: bool) -> StorageResult<Option<Run>> {
        validate_key(run_id)?;
        if use_cache {
            let inner = self.lock();
            if let Some(entry) = inner.cache.get(&run_key(run_id))
                && !entry.is_expired(self.cache_ttl)
                && let CacheValue::Run(run) = &entry.value
            {
                return Ok(Some((**run).clone()));
            }
        }
        let run = self.load_run_file(run_id)?;
        if let Some(run) = &run {
            let mut inner = self.lock();
            inner.cache.insert(
                run_key(run_id),
                CacheEntry::now(CacheValue::Run(Box::new(run.clone()))),
            );
        }
        Ok(run)
    }

    /// Load just the summary, deriving it from the run when no sidecar exists.
    pub fn load_summary(&self, run_id: &str, use_cache: bool) -> StorageResult<Option<RunSummary>> {
        validate_key(run_id)?;
        if use_cache {
            let inner = self.lock();
            if let Some(entry) = inner.cache.get(&summary_key(run_id))
                && !entry.is_expired(self.cache_ttl)
                && let CacheValue::Summary(summary) = &entry.value
            {
                return Ok(Some((**summary).clone()));
            }
        }
        let summary = self.load_summary_file(run_id)?;
        if let Some(summary) = &summary {
            let mut inner = self.lock();
            inner.cache.insert(
                summary_key(run_id),
                CacheEntry::now(CacheValue::Summary(Box::new(summary.clone()))),
            );
        }
        Ok(summary)
    }

    /// Delete a run and its summary.
    pub fn delete_run(&self, run_id: &str) -> StorageResult<bool> {
        validate_key(run_id)?;
        let deleted = self.delete_run_files(run_id)?;
        let mut inner = self.lock();
        inner.cache.remove(&run_key(run_id));
        inner.cache.remove(&summary_key(run_id));
        Ok(deleted)
    }

    /// List run IDs, sorted for determinism (R-012).
    pub fn list_all_runs(&self) -> StorageResult<Vec<String>> {
        let runs_dir = self.base_path.join("runs");
        let entries = match std::fs::read_dir(&runs_dir) {
            Ok(entries) => entries,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(err) => return Err(err.into()),
        };
        let mut ids = Vec::new();
        for entry in entries {
            let entry = entry?;
            if entry.file_type()?.is_dir() {
                continue;
            }
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            if let Some(id) = name.strip_suffix(".json") {
                ids.push(id.to_string());
            }
        }
        ids.sort();
        Ok(ids)
    }

    /// Clear all cached values.
    pub fn clear_cache(&self) {
        self.lock().cache.clear();
    }

    /// Invalidate one cache key (`run:{id}` or `summary:{id}`).
    pub fn invalidate_cache(&self, key: &str) {
        self.lock().cache.remove(key);
    }

    /// Cache statistics.
    pub fn get_cache_stats(&self) -> CacheStats {
        let inner = self.lock();
        let total = inner.cache.len();
        let expired = inner
            .cache
            .values()
            .filter(|entry| entry.is_expired(self.cache_ttl))
            .count();
        CacheStats {
            total_entries: total,
            expired_entries: expired,
            valid_entries: total - expired,
        }
    }

    /// Storage statistics.
    pub fn get_stats(&self) -> StorageStats {
        let total_runs = self.list_all_runs().map(|runs| runs.len()).unwrap_or(0);
        let cache = self.get_cache_stats();
        let inner = self.lock();
        StorageStats {
            total_runs,
            storage_path: self.base_path.clone(),
            cache,
            pending_writes: inner.pending.len(),
            running: inner.running,
        }
    }

    /// Synchronous save — persists immediately.
    pub fn save_run_sync(&self, run: &Run) -> StorageResult<()> {
        validate_key(&run.id)?;
        {
            let mut inner = self.lock();
            inner.cache.remove(&summary_key(&run.id));
        }
        self.save_run_file(run)?;
        let mut inner = self.lock();
        inner.cache.insert(
            run_key(&run.id),
            CacheEntry::now(CacheValue::Run(Box::new(run.clone()))),
        );
        Ok(())
    }

    /// Synchronous load.
    pub fn load_run_sync(&self, run_id: &str) -> StorageResult<Option<Run>> {
        validate_key(run_id)?;
        self.load_run_file(run_id)
    }

    fn save_run_file(&self, run: &Run) -> StorageResult<()> {
        validate_key(&run.id)?;
        let runs_dir = self.base_path.join("runs");
        std::fs::create_dir_all(&runs_dir)?;
        jsonfmt::write_pydantic_json(&runs_dir.join(format!("{}.json", run.id)), run)
    }

    fn load_run_file(&self, run_id: &str) -> StorageResult<Option<Run>> {
        let path = self.base_path.join("runs").join(format!("{run_id}.json"));
        match std::fs::read(&path) {
            Ok(data) => Ok(Some(serde_json::from_slice(&data)?)),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(err.into()),
        }
    }

    fn load_summary_file(&self, run_id: &str) -> StorageResult<Option<RunSummary>> {
        validate_key(run_id)?;
        let path = self
            .base_path
            .join("summaries")
            .join(format!("{run_id}.json"));
        match std::fs::read(&path) {
            Ok(data) => Ok(Some(serde_json::from_slice(&data)?)),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(self
                .load_run_file(run_id)?
                .map(|run| RunSummary::from_run(&run))),
            Err(err) => Err(err.into()),
        }
    }

    fn delete_run_files(&self, run_id: &str) -> StorageResult<bool> {
        let run_path = self.base_path.join("runs").join(format!("{run_id}.json"));
        let summary_path = self
            .base_path
            .join("summaries")
            .join(format!("{run_id}.json"));
        match std::fs::remove_file(&run_path) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(err) => return Err(err.into()),
        }
        match std::fs::remove_file(&summary_path) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(err.into()),
        }
        Ok(true)
    }
}

impl Drop for ConcurrentStorage {
    fn drop(&mut self) {
        let (stop, handle) = {
            let mut inner = self
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            inner.running = false;
            (inner.stop.take(), inner.handle.take())
        };
        if let Some(stop) = stop {
            stop.store(true, Ordering::SeqCst);
        }
        if let Some(handle) = handle {
            let _ = handle.join();
        }
        flush_pending(&self.inner, &self.base_path, self.max_batch_size);
    }
}

fn flush_pending(inner: &Arc<Mutex<Inner>>, base_path: &Path, max_batch_size: usize) {
    let items = {
        let mut state = inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        std::mem::take(&mut state.pending)
    };
    let batch_size = max_batch_size.max(1);
    for chunk in items.chunks(batch_size) {
        for run in chunk {
            let runs_dir = base_path.join("runs");
            if std::fs::create_dir_all(&runs_dir).is_err() {
                continue;
            }
            if jsonfmt::write_pydantic_json(&runs_dir.join(format!("{}.json", run.id)), run)
                .is_err()
            {
                continue;
            }
            let mut state = inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.cache.insert(
                run_key(&run.id),
                CacheEntry::now(CacheValue::Run(Box::new(run.clone()))),
            );
        }
    }
}

fn run_key(run_id: &str) -> String {
    format!("run:{run_id}")
}

fn summary_key(run_id: &str) -> String {
    format!("summary:{run_id}")
}

/// Validate a run ID against path traversal and shell metacharacters.
///
/// Parity: `ConcurrentStorage._validate_key`.
pub fn validate_key(key: &str) -> StorageResult<()> {
    if key.trim().is_empty() {
        return Err(StorageError::InvalidKey("Key cannot be empty".to_string()));
    }
    if key.contains('/') || key.contains('\\') {
        return Err(StorageError::InvalidKey(format!(
            "Invalid key format: path separators not allowed in '{key}'"
        )));
    }
    if key.contains("..") || key.starts_with('.') {
        return Err(StorageError::InvalidKey(format!(
            "Invalid key format: path traversal detected in '{key}'"
        )));
    }
    if key.starts_with('/') || key.chars().nth(1) == Some(':') {
        return Err(StorageError::InvalidKey(format!(
            "Invalid key format: absolute paths not allowed in '{key}'"
        )));
    }
    if key.contains('\0') {
        return Err(StorageError::InvalidKey(
            "Invalid key format: null bytes not allowed".to_string(),
        ));
    }
    if key.chars().any(|ch| "<>|&$`'\"".contains(ch)) {
        return Err(StorageError::InvalidKey(format!(
            "Invalid key format: contains dangerous characters in '{key}'"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    // Parity: tests/test_storage.py::TestConcurrentStorage*, tests/test_path_traversal_fix.py
    use super::*;
    use crate::models::run::{Outcome, RunStatus};
    use serde_json::{Map, Value};

    fn run(id: &str) -> Run {
        let mut run = Run::new(id, "goal");
        run.metrics.total_decisions = 1;
        run.metrics.successful_decisions = 1;
        run.narrative = "Test run completed.".to_string();
        run
    }

    #[test]
    fn cache_entry_expiry() {
        let entry = CacheEntry::now(CacheValue::Run(Box::new(run("r"))));
        assert!(!entry.is_expired(60.0));
        let old = CacheEntry {
            value: entry.value,
            timestamp: Instant::now() - Duration::from_secs(120),
        };
        assert!(old.is_expired(60.0));
    }

    #[test]
    fn start_and_stop_are_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let store = ConcurrentStorage::with_defaults(dir.path());
        assert!(!store.running());
        store.start();
        assert!(store.running());
        store.start();
        assert!(store.running());
        store.stop();
        assert!(!store.running());
        store.stop();
        assert!(!store.running());
    }

    #[test]
    fn save_and_load_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let store = ConcurrentStorage::with_defaults(dir.path());
        let run = run("run_roundtrip");
        store.save_run(&run, true).unwrap();
        let loaded = store.load_run("run_roundtrip", true).unwrap().unwrap();
        assert_eq!(loaded.id, run.id);
        assert_eq!(loaded.narrative, run.narrative);
        assert!(store.base_path().join("runs/run_roundtrip.json").exists());
        assert!(store.delete_run("run_roundtrip").unwrap());
        assert!(!store.delete_run("run_roundtrip").unwrap());
    }

    #[test]
    fn batched_write_is_flushed_on_stop() {
        let dir = tempfile::tempdir().unwrap();
        let store = ConcurrentStorage::new(dir.path(), 60.0, 0.01, 100, 1000);
        store.start();
        store.save_run(&run("queued"), false).unwrap();
        assert_eq!(store.get_stats().pending_writes, 1);
        store.stop();
        assert!(store.base_path().join("runs/queued.json").exists());
        assert_eq!(store.get_stats().pending_writes, 0);
    }

    #[test]
    fn summary_falls_back_to_run_and_sidecar_wins() {
        let dir = tempfile::tempdir().unwrap();
        let store = ConcurrentStorage::with_defaults(dir.path());
        let mut run = run("r1");
        run.metrics.total_decisions = 2;
        run.metrics.successful_decisions = 1;
        store.save_run_sync(&run).unwrap();
        let summary = store.load_summary("r1", false).unwrap().unwrap();
        assert_eq!(summary.decision_count, 2);

        let sidecar = dir.path().join("summaries");
        std::fs::create_dir_all(&sidecar).unwrap();
        let mut custom = RunSummary::from_run(&run);
        custom.narrative = "sidecar".to_string();
        std::fs::write(
            sidecar.join("r1.json"),
            serde_json::to_vec(&custom).unwrap(),
        )
        .unwrap();
        let summary = store.load_summary("r1", false).unwrap().unwrap();
        assert_eq!(summary.narrative, "sidecar");
    }

    #[test]
    fn cache_management_stats() {
        let dir = tempfile::tempdir().unwrap();
        let store = ConcurrentStorage::with_defaults(dir.path());
        {
            let mut inner = store.lock();
            inner.cache.insert(
                "fresh".to_string(),
                CacheEntry::now(CacheValue::Run(Box::new(run("f")))),
            );
            inner.cache.insert(
                "expired".to_string(),
                CacheEntry {
                    value: CacheValue::Run(Box::new(run("e"))),
                    timestamp: Instant::now() - Duration::from_secs(120),
                },
            );
        }
        let stats = store.get_cache_stats();
        assert_eq!(stats.total_entries, 2);
        assert_eq!(stats.expired_entries, 1);
        assert_eq!(stats.valid_entries, 1);

        store.invalidate_cache("fresh");
        store.clear_cache();
        assert_eq!(store.get_cache_stats().total_entries, 0);
    }

    #[test]
    fn list_all_runs_is_sorted() {
        let dir = tempfile::tempdir().unwrap();
        let store = ConcurrentStorage::with_defaults(dir.path());
        for id in ["b", "a", "c"] {
            store.save_run_sync(&run(id)).unwrap();
        }
        assert_eq!(store.list_all_runs().unwrap(), vec!["a", "b", "c"]);
        let stats = store.get_stats();
        assert_eq!(stats.total_runs, 3);
        assert_eq!(stats.storage_path, dir.path());
    }

    #[test]
    fn path_traversal_keys_are_rejected() {
        for key in [
            "../../../etc/passwd",
            "..\\..\\windows\\system32",
            "goal/../../../.env",
            ".env",
            ".ssh/id_rsa",
            "/etc/passwd",
            "C:\\Windows\\System32",
            "goal\x00passwd",
            "goal`whoami`",
            "goal$(cat)",
            "goal|nc",
            "goal&& rm",
            "",
            "   ",
        ] {
            assert!(
                validate_key(key).is_err(),
                "expected {key:?} to be rejected"
            );
        }
        for key in ["goal_123", "run_abc_def", "status_completed", "goal-123"] {
            assert!(validate_key(key).is_ok(), "expected {key:?} to be accepted");
        }
    }

    #[test]
    fn traversal_blocks_operations_before_io() {
        let dir = tempfile::tempdir().unwrap();
        let secret = dir.path().join("secret.txt");
        std::fs::write(&secret, b"SENSITIVE_DATA").unwrap();
        let store = ConcurrentStorage::with_defaults(dir.path().join("storage"));
        assert!(store.load_run("../../../secret", true).is_err());
        assert!(store.load_run_sync("../../../.env").is_err());
        assert!(store.delete_run("../etc/passwd").is_err());
        assert!(store.load_summary("../../../.env", true).is_err());
        let mut bad = run("bad");
        bad.id = "../../../.env".to_string();
        assert!(store.save_run_sync(&bad).is_err());
        assert_eq!(std::fs::read(&secret).unwrap(), b"SENSITIVE_DATA");
    }

    #[test]
    fn corrupt_run_file_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        let store = ConcurrentStorage::with_defaults(dir.path());
        let runs = dir.path().join("runs");
        std::fs::create_dir_all(&runs).unwrap();
        std::fs::write(runs.join("broken.json"), b"{\"id\":").unwrap();
        assert!(store.load_run_sync("broken").is_err());
    }

    #[test]
    fn run_file_uses_pydantic_format_owner_only() {
        let dir = tempfile::tempdir().unwrap();
        let store = ConcurrentStorage::with_defaults(dir.path());
        store.save_run_sync(&run("perm")).unwrap();
        let path = dir.path().join("runs/perm.json");
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.starts_with("{\n  \"id\""));
        assert!(!text.ends_with('\n'));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
    }

    #[test]
    fn record_outcome_through_cache_value_types() {
        // Ensure the cache can hold both variants without panicking.
        let dir = tempfile::tempdir().unwrap();
        let store = ConcurrentStorage::with_defaults(dir.path());
        let mut run = run("r");
        run.record_outcome(
            "missing",
            Outcome {
                success: true,
                result: Value::Null,
                error: None,
                state_changes: Map::new(),
                tokens_used: 0,
                latency_ms: 0,
                summary: String::new(),
                timestamp: crate::timestamp::Timestamp::now(),
                extra: Map::new(),
            },
        );
        run.status = RunStatus::Completed;
        store.save_run_sync(&run).unwrap();
        assert!(store.load_summary("r", true).unwrap().is_some());
    }
}
