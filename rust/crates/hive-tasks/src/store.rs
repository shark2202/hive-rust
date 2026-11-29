//! File-backed task store.
//!
//! Trace: DATA-06. Parity: `framework/tasks/store.py`. Go reference:
//! `go_hive/go-hive/internal/tasks/store.go`.
//!
//! Layout per session:
//!
//! ```text
//! {session_storage_dir}/tasks.json   -- TaskListDocument (meta + hwm + tasks)
//! ```
//!
//! `session_storage_dir` is the canonical session folder, located by scanning
//! the three known session layouts (queen DM, colony queen overseer, colony
//! worker); unknown ids fall back to `_misc/<id>/` inside `HIVE_HOME`.
//!
//! Each session has a single owning agent, so writes are serialised by an
//! in-process `std::sync::Mutex` keyed by session id — no cross-process file
//! lock is needed. All file writes go through
//! [`hive_foundation::atomicfs`] (temp file + rename, 0600), so readers never
//! observe a half-written document.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};

use serde_json::{Map, Value};

use crate::TaskError;
use crate::models::{
    ClaimResult, TaskListDocument, TaskListMeta, TaskRecord, TaskStatus, is_task_idle, now_seconds,
};

/// Filename of the per-session task document.
pub const DOC_FILENAME: &str = "tasks.json";

// ---------------------------------------------------------------------------
// Hive root
// ---------------------------------------------------------------------------

/// Location of the Hive data dir, honouring `HIVE_HOME` (upstream
/// `_hive_root`). The store itself receives its root by construction; this is
/// only the fallback for a store built without one.
pub fn hive_root() -> PathBuf {
    match std::env::var_os("HIVE_HOME") {
        Some(value) if !value.is_empty() => PathBuf::from(value),
        _ => hive_home::default_root().unwrap_or_else(|_| PathBuf::from(".hive")),
    }
}

// ---------------------------------------------------------------------------
// Session-dir resolution + cache
// ---------------------------------------------------------------------------

type SessionDirKey = (String, String);

static SESSION_DIR_CACHE: LazyLock<Mutex<HashMap<SessionDirKey, PathBuf>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

thread_local! {
    /// Per-thread count of directory scans, for the cache regression test.
    static SESSION_DIR_SCANS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn record_scan() {
    SESSION_DIR_SCANS.with(|count| count.set(count.get() + 1));
}

#[cfg(test)]
fn reset_scan_count() {
    SESSION_DIR_SCANS.with(|count| count.set(0));
}

#[cfg(test)]
fn scan_count() -> usize {
    SESSION_DIR_SCANS.with(std::cell::Cell::get)
}

fn cache_guard() -> MutexGuard<'static, HashMap<SessionDirKey, PathBuf>> {
    SESSION_DIR_CACHE
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
}

/// Drop every cached session-dir resolution. Test/relocation helper; negative
/// (unresolved) lookups are never cached, so this only forgets positives.
pub fn reset_session_dir_cache() {
    cache_guard().clear();
}

fn sorted_dirs(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut dirs: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .filter(|entry| entry.path().is_dir())
        .map(|entry| entry.path())
        .collect();
    dirs.sort();
    dirs
}

/// Return the on-disk session folder if one exists, regardless of agent type.
///
/// Three canonical homes (session id is globally unique, so at most one
/// matches):
/// * Queen DM: `queens/<queen>/sessions/<session_id>/`
/// * Colony queen overseer: `colonies/<c>/queens/<queen>/sessions/<session_id>/`
/// * Worker: `colonies/<c>/workers/<session_id>/`
fn find_session_dir(session_id: &str, hive_root: &Path) -> Option<PathBuf> {
    record_scan();

    for queen_root in sorted_dirs(&hive_root.join("queens")) {
        let candidate = queen_root.join("sessions").join(session_id);
        if candidate.is_dir() {
            return Some(candidate);
        }
    }

    for colony_root in sorted_dirs(&hive_root.join("colonies")) {
        // Worker session: colonies/<c>/workers/<sid>/
        let candidate = colony_root.join("workers").join(session_id);
        if candidate.is_dir() {
            return Some(candidate);
        }
        // Queen overseer session: colonies/<c>/queens/<q>/sessions/<sid>/
        for queen_root in sorted_dirs(&colony_root.join("queens")) {
            let candidate = queen_root.join("sessions").join(session_id);
            if candidate.is_dir() {
                return Some(candidate);
            }
        }
    }
    None
}

fn slugify(session_id: &str) -> String {
    session_id
        .chars()
        .map(|ch| {
            if ch.is_alphanumeric() || ch == '-' || ch == '_' {
                ch
            } else {
                '_'
            }
        })
        .collect()
}

/// Resolve a session id to the directory containing its `tasks.json`.
///
/// A positive resolution is cached for the process (session folders never
/// move); it is re-validated with one `stat` on each read so a deleted or
/// relocated session falls back to a fresh scan. Negative results are *not*
/// cached — a session folder frequently appears moments after the first lookup.
/// Unknown ids resolve to a sandboxed `_misc/<slug>/` so a malformed id cannot
/// escape `hive_root`.
pub fn session_storage_dir(session_id: &str, hive_root: &Path) -> Result<PathBuf, TaskError> {
    if session_id.is_empty() {
        return Err(TaskError::EmptySessionId);
    }
    let key: SessionDirKey = (
        session_id.to_string(),
        hive_root.to_string_lossy().into_owned(),
    );
    {
        let mut cache = cache_guard();
        if let Some(cached) = cache.get(&key).cloned() {
            if cached.is_dir() {
                return Ok(cached);
            }
            // The cached folder vanished (session deleted/relocated) — drop the
            // stale entry and fall through to a fresh scan.
            cache.remove(&key);
        }
    }
    if let Some(canonical) = find_session_dir(session_id, hive_root) {
        cache_guard().insert(key, canonical.clone());
        return Ok(canonical);
    }
    Ok(hive_root.join("_misc").join(slugify(session_id)))
}

// ---------------------------------------------------------------------------
// Per-session in-process locks
// ---------------------------------------------------------------------------

static INPROC_LOCKS: LazyLock<Mutex<HashMap<String, Arc<Mutex<()>>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn get_inproc_lock(session_id: &str) -> Arc<Mutex<()>> {
    let mut locks = INPROC_LOCKS
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    locks
        .entry(session_id.to_string())
        .or_insert_with(|| Arc::new(Mutex::new(())))
        .clone()
}

fn lock_guard(lock: &Arc<Mutex<()>>) -> MutexGuard<'_, ()> {
    // A panic in another writer must not poison the list lock; the document is
    // re-read from disk under the lock, so recovering is safe.
    lock.lock().unwrap_or_else(|poison| poison.into_inner())
}

// ---------------------------------------------------------------------------
// Inputs
// ---------------------------------------------------------------------------

/// One entry of a [`TaskStore::create_tasks_batch`] call.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TaskSpec {
    pub subject: String,
    pub description: String,
    pub active_form: Option<String>,
    pub owner: Option<String>,
    pub metadata: Map<String, Value>,
}

impl TaskSpec {
    pub fn new(subject: impl Into<String>) -> Self {
        Self {
            subject: subject.into(),
            ..Self::default()
        }
    }
}

/// Arguments to [`TaskStore::create_task`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct NewTask {
    pub subject: String,
    pub description: String,
    pub active_form: Option<String>,
    pub owner: Option<String>,
    pub metadata: Map<String, Value>,
}

impl NewTask {
    pub fn new(subject: impl Into<String>) -> Self {
        Self {
            subject: subject.into(),
            ..Self::default()
        }
    }
}

/// Tri-state owner patch: `None` means "not provided" (leave owner), while
/// `Clear` sets it to `None` (upstream's `owner=_UNSET` sentinel).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum OwnerPatch {
    #[default]
    Unset,
    Clear,
    Set(String),
}

/// Arguments to [`TaskStore::update_task`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct UpdateTaskOptions {
    pub subject: Option<String>,
    pub description: Option<String>,
    pub active_form: Option<String>,
    pub owner: OwnerPatch,
    pub status: Option<TaskStatus>,
    pub add_blocks: Vec<i64>,
    pub add_blocked_by: Vec<i64>,
    pub metadata_patch: Option<Map<String, Value>>,
}

// ---------------------------------------------------------------------------
// TaskStore
// ---------------------------------------------------------------------------

/// Synchronous, shareable wrapper around the on-disk store.
///
/// Locking is in-memory per session id, so multi-process access is not
/// supported (and not needed — each session is owned by a single process).
#[derive(Debug, Clone, Default)]
pub struct TaskStore {
    hive_root: Option<PathBuf>,
}

impl TaskStore {
    /// Build a store rooted at `hive_root` (a test `HIVE_HOME`).
    pub fn new(hive_root: impl Into<PathBuf>) -> Self {
        Self {
            hive_root: Some(hive_root.into()),
        }
    }

    /// Build a store from a resolved [`hive_home::Home`].
    pub fn from_home(home: &hive_home::Home) -> Self {
        Self {
            hive_root: Some(home.root.clone()),
        }
    }

    /// Build a store that resolves `HIVE_HOME` (or `~/.hive`) lazily.
    pub fn with_default_root() -> Self {
        Self { hive_root: None }
    }

    fn root(&self) -> PathBuf {
        self.hive_root.clone().unwrap_or_else(hive_root)
    }

    fn list_dir(&self, session_id: &str) -> Result<PathBuf, TaskError> {
        session_storage_dir(session_id, &self.root())
    }

    fn doc_path(&self, session_id: &str) -> Result<PathBuf, TaskError> {
        Ok(self.list_dir(session_id)?.join(DOC_FILENAME))
    }

    /// Create the session folder and return its lock.
    fn list_lock(&self, session_id: &str) -> Result<Arc<Mutex<()>>, TaskError> {
        let dir = self.list_dir(session_id)?;
        std::fs::create_dir_all(&dir)?;
        Ok(get_inproc_lock(session_id))
    }

    // ----- document IO --------------------------------------------------

    /// Lock-free read; a missing or corrupt document reads as `None`.
    ///
    /// Upstream logs corrupt documents and returns `None`; an invalid status
    /// string makes pydantic reject the whole document, so every task in it
    /// disappears. Serde's enum decoding gives the same behaviour.
    fn read_doc(&self, session_id: &str) -> Option<TaskListDocument> {
        let path = self.doc_path(session_id).ok()?;
        let text = std::fs::read_to_string(&path).ok()?;
        match serde_json::from_str(&text) {
            Ok(doc) => Some(doc),
            Err(error) => {
                eprintln!("WARNING: Corrupt tasks.json at {}: {error}", path.display());
                None
            }
        }
    }

    /// Atomically rewrite the document. Caller must hold the list lock.
    fn write_doc(&self, session_id: &str, doc: &TaskListDocument) -> Result<(), TaskError> {
        let path = self.doc_path(session_id)?;
        // `serde_json::to_vec_pretty` matches pydantic's
        // `model_dump_json(indent=2)`: 2-space indent, no trailing newline.
        let data = serde_json::to_vec_pretty(doc)?;
        hive_foundation::atomicfs::write_file(&path, &data, Some(0o600))?;
        Ok(())
    }

    // ----- list-level ---------------------------------------------------

    /// Create the session's task list if absent. Idempotent.
    pub fn ensure_task_list(
        &self,
        session_id: &str,
        creator_agent_id: Option<&str>,
    ) -> Result<TaskListMeta, TaskError> {
        let lock = self.list_lock(session_id)?;
        let _guard = lock_guard(&lock);
        match self.read_doc(session_id) {
            Some(doc) => Ok(doc.meta),
            None => {
                let mut meta = TaskListMeta::new();
                meta.creator_agent_id = creator_agent_id.map(str::to_string);
                let doc = TaskListDocument::new(meta.clone());
                self.write_doc(session_id, &doc)?;
                Ok(meta)
            }
        }
    }

    /// Write `meta.goal` without creating any tasks.
    pub fn set_goal(&self, session_id: &str, goal: &str) -> Result<(), TaskError> {
        let lock = self.list_lock(session_id)?;
        let _guard = lock_guard(&lock);
        let mut doc = self
            .read_doc(session_id)
            .unwrap_or_else(|| TaskListDocument::new(TaskListMeta::new()));
        doc.meta.goal = Some(goal.to_string());
        self.write_doc(session_id, &doc)
    }

    /// True iff `tasks.json` is on disk for this session.
    pub fn list_exists(&self, session_id: &str) -> bool {
        self.doc_path(session_id)
            .map(|path| path.exists())
            .unwrap_or(false)
    }

    /// Read the list metadata, or `None` if the list does not exist (or is
    /// unreadable).
    pub fn get_meta(&self, session_id: &str) -> Option<TaskListMeta> {
        self.read_doc(session_id).map(|doc| doc.meta)
    }

    /// Delete all tasks but preserve the high-water-mark.
    pub fn reset_task_list(&self, session_id: &str) -> Result<(), TaskError> {
        let lock = self.list_lock(session_id)?;
        let _guard = lock_guard(&lock);
        let Some(mut doc) = self.read_doc(session_id) else {
            return Ok(());
        };
        let max_id = doc.tasks.iter().map(|record| record.id).max().unwrap_or(0);
        doc.highwatermark = doc.highwatermark.max(max_id);
        doc.tasks.clear();
        self.write_doc(session_id, &doc)
    }

    /// Archive every completed task and return the archived records.
    ///
    /// Stamps the same `archived_from`/`archived_at`/`archived_goal` markers
    /// the agent's own `task_update(status="archived")` path uses, so
    /// button-archived and agent-archived tasks land in one History batch.
    /// Non-completed and already-archived tasks are left untouched.
    pub fn archive_completed_tasks(&self, session_id: &str) -> Result<Vec<TaskRecord>, TaskError> {
        let lock = self.list_lock(session_id)?;
        let _guard = lock_guard(&lock);
        let Some(mut doc) = self.read_doc(session_id) else {
            return Ok(Vec::new());
        };
        let now = now_seconds();
        let goal = doc
            .meta
            .goal
            .clone()
            .map(Value::String)
            .unwrap_or(Value::Null);
        let mut archived = Vec::new();
        for record in &mut doc.tasks {
            if record.status != TaskStatus::Completed {
                continue;
            }
            record.metadata.insert(
                "archived_from".to_string(),
                Value::String("completed".to_string()),
            );
            record
                .metadata
                .insert("archived_at".to_string(), Value::from(now));
            record
                .metadata
                .insert("archived_goal".to_string(), goal.clone());
            record.status = TaskStatus::Archived;
            record.updated_at = now;
            archived.push(record.clone());
        }
        if archived.is_empty() {
            return Ok(Vec::new());
        }
        self.write_doc(session_id, &doc)?;
        Ok(archived)
    }

    /// Restore archived tasks to their pre-archive status; return the restored
    /// ids. Ids not found or not currently archived are skipped.
    pub fn unarchive_tasks(
        &self,
        session_id: &str,
        task_ids: &[i64],
    ) -> Result<Vec<i64>, TaskError> {
        let lock = self.list_lock(session_id)?;
        let _guard = lock_guard(&lock);
        let Some(mut doc) = self.read_doc(session_id) else {
            return Ok(Vec::new());
        };
        let wanted: std::collections::HashSet<i64> = task_ids.iter().copied().collect();
        let now = now_seconds();
        let mut restored = Vec::new();
        for record in &mut doc.tasks {
            if !wanted.contains(&record.id) || record.status != TaskStatus::Archived {
                continue;
            }
            let origin = record
                .metadata
                .remove("archived_from")
                .and_then(|value| value.as_str().map(str::to_string));
            record.metadata.remove("archived_at");
            record.metadata.remove("archived_goal");
            record.status = origin
                .as_deref()
                .and_then(TaskStatus::parse)
                .unwrap_or(TaskStatus::Pending);
            record.updated_at = now;
            restored.push(record.id);
        }
        if restored.is_empty() {
            return Ok(Vec::new());
        }
        self.write_doc(session_id, &doc)?;
        Ok(restored)
    }

    // ----- task CRUD ----------------------------------------------------

    /// Atomically create N tasks under one list-lock acquisition.
    ///
    /// Each spec's subject must be a non-empty string; a malformed spec rejects
    /// the whole batch before any write. `goal`, when `Some`, also writes
    /// `meta.goal` under the same lock.
    pub fn create_tasks_batch(
        &self,
        session_id: &str,
        specs: &[TaskSpec],
        goal: Option<&str>,
    ) -> Result<Vec<TaskRecord>, TaskError> {
        if specs.is_empty() {
            return Ok(Vec::new());
        }
        for (index, spec) in specs.iter().enumerate() {
            if spec.subject.trim().is_empty() {
                return Err(TaskError::EmptyBatchSubject { index });
            }
        }
        let lock = self.list_lock(session_id)?;
        let _guard = lock_guard(&lock);
        let mut doc = self
            .read_doc(session_id)
            .unwrap_or_else(|| TaskListDocument::new(TaskListMeta::new()));
        if let Some(goal) = goal {
            doc.meta.goal = Some(goal.to_string());
        }
        let base_id = doc.next_id();
        let now = now_seconds();
        let mut records = Vec::with_capacity(specs.len());
        for (offset, spec) in specs.iter().enumerate() {
            records.push(TaskRecord {
                id: base_id + offset as i64,
                subject: spec.subject.clone(),
                description: spec.description.clone(),
                active_form: spec.active_form.clone(),
                owner: spec.owner.clone(),
                status: TaskStatus::Pending,
                blocks: Vec::new(),
                blocked_by: Vec::new(),
                metadata: spec.metadata.clone(),
                created_at: now,
                updated_at: now,
            });
        }
        let highest = records.last().map(|record| record.id).unwrap_or(base_id);
        doc.tasks.extend(records.iter().cloned());
        if highest > doc.highwatermark {
            doc.highwatermark = highest;
        }
        self.write_doc(session_id, &doc)?;
        Ok(records)
    }

    /// Create one task.
    pub fn create_task(&self, session_id: &str, spec: NewTask) -> Result<TaskRecord, TaskError> {
        let lock = self.list_lock(session_id)?;
        let _guard = lock_guard(&lock);
        let mut doc = self
            .read_doc(session_id)
            .unwrap_or_else(|| TaskListDocument::new(TaskListMeta::new()));
        let new_id = doc.next_id();
        let now = now_seconds();
        let record = TaskRecord {
            id: new_id,
            subject: spec.subject,
            description: spec.description,
            active_form: spec.active_form,
            owner: spec.owner,
            status: TaskStatus::Pending,
            blocks: Vec::new(),
            blocked_by: Vec::new(),
            metadata: spec.metadata,
            created_at: now,
            updated_at: now,
        };
        doc.tasks.push(record.clone());
        if new_id > doc.highwatermark {
            doc.highwatermark = new_id;
        }
        self.write_doc(session_id, &doc)?;
        Ok(record)
    }

    /// Fetch one task by id.
    pub fn get_task(&self, session_id: &str, task_id: i64) -> Option<TaskRecord> {
        let doc = self.read_doc(session_id)?;
        doc.tasks.into_iter().find(|record| record.id == task_id)
    }

    /// List tasks ascending by id. Internal (`metadata._internal` truthy)
    /// tasks are hidden unless `include_internal`.
    pub fn list_tasks(&self, session_id: &str, include_internal: bool) -> Vec<TaskRecord> {
        let Some(doc) = self.read_doc(session_id) else {
            return Vec::new();
        };
        let mut records = doc.tasks;
        records.sort_by_key(|record| record.id);
        if include_internal {
            return records;
        }
        records
            .into_iter()
            .filter(|record| !record.metadata.get("_internal").is_some_and(json_truthy))
            .collect()
    }

    /// Update a task; returns `(new_record, fields_changed)` or `(None, [])`
    /// when the list or task is missing.
    pub fn update_task(
        &self,
        session_id: &str,
        task_id: i64,
        opts: &UpdateTaskOptions,
    ) -> Result<(Option<TaskRecord>, Vec<String>), TaskError> {
        let lock = self.list_lock(session_id)?;
        let _guard = lock_guard(&lock);
        let Some(mut doc) = self.read_doc(session_id) else {
            return Ok((None, Vec::new()));
        };
        let Some(index) = doc.tasks.iter().position(|record| record.id == task_id) else {
            return Ok((None, Vec::new()));
        };
        let changed = update_task_in_doc(&mut doc, index, opts);
        if !changed.is_empty() {
            self.write_doc(session_id, &doc)?;
        }
        Ok((Some(doc.tasks[index].clone()), changed))
    }

    /// Flip stale `in_progress` tasks to `abandoned` and persist; return the
    /// records that changed (idempotent — a second sweep writes nothing).
    pub fn sweep_idle_tasks(&self, session_id: &str) -> Result<Vec<TaskRecord>, TaskError> {
        let lock = self.list_lock(session_id)?;
        let _guard = lock_guard(&lock);
        let Some(mut doc) = self.read_doc(session_id) else {
            return Ok(Vec::new());
        };
        let now = now_seconds();
        let mut changed = Vec::new();
        for record in &mut doc.tasks {
            if is_task_idle(record, now) {
                record.status = TaskStatus::Abandoned;
                record.updated_at = now;
                changed.push(record.clone());
            }
        }
        if changed.is_empty() {
            return Ok(Vec::new());
        }
        self.write_doc(session_id, &doc)?;
        Ok(changed)
    }

    /// Delete a task; returns `(was_deleted, cascaded_ids)`.
    ///
    /// `cascaded_ids` are tasks whose `blocks`/`blocked_by` referenced the
    /// deleted id and were stripped.
    pub fn delete_task(
        &self,
        session_id: &str,
        task_id: i64,
    ) -> Result<(bool, Vec<i64>), TaskError> {
        let lock = self.list_lock(session_id)?;
        let _guard = lock_guard(&lock);
        let Some(mut doc) = self.read_doc(session_id) else {
            return Ok((false, Vec::new()));
        };
        let Some(index) = doc.tasks.iter().position(|record| record.id == task_id) else {
            return Ok((false, Vec::new()));
        };
        // Bump the high-water-mark before removing so a crash mid-write can't
        // cause id reuse on the next create.
        if task_id > doc.highwatermark {
            doc.highwatermark = task_id;
        }
        doc.tasks.remove(index);
        let now = now_seconds();
        let mut cascaded = Vec::new();
        for other in &mut doc.tasks {
            let mut touched = false;
            if other.blocks.contains(&task_id) {
                other.blocks.retain(|block| *block != task_id);
                touched = true;
            }
            if other.blocked_by.contains(&task_id) {
                other.blocked_by.retain(|block| *block != task_id);
                touched = true;
            }
            if touched {
                other.updated_at = now;
                cascaded.push(other.id);
            }
        }
        self.write_doc(session_id, &doc)?;
        Ok((true, cascaded))
    }

    /// Atomic owner-claim under the list lock.
    pub fn claim_task_with_busy_check(
        &self,
        session_id: &str,
        task_id: i64,
        claimant: &str,
    ) -> Result<ClaimResult, TaskError> {
        let lock = self.list_lock(session_id)?;
        let _guard = lock_guard(&lock);
        let Some(mut doc) = self.read_doc(session_id) else {
            return Ok(ClaimResult::NotFound);
        };
        let Some(index) = doc.tasks.iter().position(|record| record.id == task_id) else {
            return Ok(ClaimResult::NotFound);
        };
        if doc.tasks[index].status == TaskStatus::Completed {
            return Ok(ClaimResult::AlreadyCompleted);
        }
        if let Some(owner) = doc.tasks[index].owner.as_deref()
            && owner != claimant
        {
            return Ok(ClaimResult::AlreadyOwned {
                by: owner.to_string(),
            });
        }
        let blocked_by = doc.tasks[index].blocked_by.clone();
        let mut unresolved = Vec::new();
        for blocker_id in blocked_by {
            if let Some(blocker) = doc.tasks.iter().find(|record| record.id == blocker_id)
                && blocker.status != TaskStatus::Completed
            {
                unresolved.push(blocker_id);
            }
        }
        if !unresolved.is_empty() {
            return Ok(ClaimResult::Blocked { by: unresolved });
        }
        let opts = UpdateTaskOptions {
            owner: OwnerPatch::Set(claimant.to_string()),
            ..UpdateTaskOptions::default()
        };
        update_task_in_doc(&mut doc, index, &opts);
        let record = doc.tasks[index].clone();
        self.write_doc(session_id, &doc)?;
        Ok(ClaimResult::Ok(Box::new(record)))
    }
}

/// Truthiness of a JSON value, matching Python's `bool(value)` (upstream
/// filters `_internal` with a truthiness check).
fn json_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().is_some_and(|float| float != 0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
    }
}

/// Mutate `doc.tasks[index]` in place and return the changed field names.
/// Bidirectional `blocks`/`blocked_by` also mutate their targets in `doc`.
fn update_task_in_doc(
    doc: &mut TaskListDocument,
    index: usize,
    opts: &UpdateTaskOptions,
) -> Vec<String> {
    let mut changed = Vec::new();
    let current_id = doc.tasks[index].id;

    if let Some(subject) = &opts.subject
        && *subject != doc.tasks[index].subject
    {
        doc.tasks[index].subject = subject.clone();
        changed.push("subject".to_string());
    }
    if let Some(description) = &opts.description
        && *description != doc.tasks[index].description
    {
        doc.tasks[index].description = description.clone();
        changed.push("description".to_string());
    }
    if let Some(active_form) = &opts.active_form
        && Some(active_form) != doc.tasks[index].active_form.as_ref()
    {
        doc.tasks[index].active_form = Some(active_form.clone());
        changed.push("active_form".to_string());
    }
    match &opts.owner {
        OwnerPatch::Unset => {}
        OwnerPatch::Clear => {
            if doc.tasks[index].owner.is_some() {
                doc.tasks[index].owner = None;
                changed.push("owner".to_string());
            }
        }
        OwnerPatch::Set(owner) => {
            if doc.tasks[index].owner.as_deref() != Some(owner.as_str()) {
                doc.tasks[index].owner = Some(owner.clone());
                changed.push("owner".to_string());
            }
        }
    }

    if let Some(status) = opts.status
        && status != doc.tasks[index].status
    {
        let old_status = doc.tasks[index].status;
        if status == TaskStatus::Archived {
            // Archiving stamps the markers History groups by (goal) and
            // restore reads (archived_from).
            let goal = doc.meta.goal.clone();
            let metadata = &mut doc.tasks[index].metadata;
            metadata.insert(
                "archived_from".to_string(),
                Value::String(old_status.as_str().to_string()),
            );
            metadata.insert("archived_at".to_string(), Value::from(now_seconds()));
            metadata.insert(
                "archived_goal".to_string(),
                goal.map(Value::String).unwrap_or(Value::Null),
            );
        } else if old_status == TaskStatus::Archived {
            // Restoring an archived task by editing its status back to a
            // live one — clear the markers so it re-enters the plan clean.
            doc.tasks[index].metadata.remove("archived_from");
            doc.tasks[index].metadata.remove("archived_at");
            doc.tasks[index].metadata.remove("archived_goal");
        }
        doc.tasks[index].status = status;
        changed.push("status".to_string());
    }

    if !opts.add_blocks.is_empty() {
        for block in &opts.add_blocks {
            let block = *block;
            if block == current_id || doc.tasks[index].blocks.contains(&block) {
                continue;
            }
            doc.tasks[index].blocks.push(block);
            if !changed.iter().any(|field| field == "blocks") {
                changed.push("blocks".to_string());
            }
            if let Some(target) = doc.tasks.iter().position(|record| record.id == block)
                && !doc.tasks[target].blocked_by.contains(&current_id)
            {
                doc.tasks[target].blocked_by.push(current_id);
                doc.tasks[target].updated_at = now_seconds();
            }
        }
    }

    if !opts.add_blocked_by.is_empty() {
        for blocked_by in &opts.add_blocked_by {
            let blocked_by = *blocked_by;
            if blocked_by == current_id || doc.tasks[index].blocked_by.contains(&blocked_by) {
                continue;
            }
            doc.tasks[index].blocked_by.push(blocked_by);
            if !changed.iter().any(|field| field == "blocked_by") {
                changed.push("blocked_by".to_string());
            }
            if let Some(target) = doc.tasks.iter().position(|record| record.id == blocked_by)
                && !doc.tasks[target].blocks.contains(&current_id)
            {
                doc.tasks[target].blocks.push(current_id);
                doc.tasks[target].updated_at = now_seconds();
            }
        }
    }

    if let Some(patch) = &opts.metadata_patch {
        let old = doc.tasks[index].metadata.clone();
        let mut merged = old.clone();
        for (key, value) in patch {
            if value.is_null() {
                merged.remove(key);
            } else {
                merged.insert(key.clone(), value.clone());
            }
        }
        if merged != old {
            doc.tasks[index].metadata = merged;
            changed.push("metadata".to_string());
        }
    }

    if changed.is_empty() {
        return Vec::new();
    }
    doc.tasks[index].updated_at = now_seconds();
    changed
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc as StdArc;

    use crate::models::IDLE_TASK_THRESHOLD_SECONDS;
    use serde_json::json;

    fn meta_map(value: Value) -> Map<String, Value> {
        value.as_object().cloned().unwrap_or_default()
    }

    fn new_store() -> (TaskStore, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        reset_session_dir_cache();
        (TaskStore::new(dir.path()), dir)
    }

    // Parity: framework/tasks/tests/test_store.py::test_create_and_get
    #[test]
    fn create_and_get() {
        let (store, _dir) = new_store();
        store.ensure_task_list("test_session", None).unwrap();
        let record = store
            .create_task("test_session", NewTask::new("hi"))
            .unwrap();
        assert_eq!(record.id, 1);
        let fetched = store.get_task("test_session", 1).unwrap();
        assert_eq!(fetched.subject, "hi");
        assert_eq!(fetched.status, TaskStatus::Pending);
    }

    // Parity: framework/tasks/tests/test_store.py::test_get_missing_returns_none
    #[test]
    fn get_missing_returns_none() {
        let (store, _dir) = new_store();
        assert!(store.get_task("test_session", 999).is_none());
    }

    // Parity: framework/tasks/tests/test_store.py::test_list_ascending
    #[test]
    fn list_ascending() {
        let (store, _dir) = new_store();
        store.ensure_task_list("test_session", None).unwrap();
        for subject in ["a", "b", "c"] {
            store
                .create_task("test_session", NewTask::new(subject))
                .unwrap();
        }
        let ids: Vec<i64> = store
            .list_tasks("test_session", false)
            .iter()
            .map(|record| record.id)
            .collect();
        assert_eq!(ids, vec![1, 2, 3]);
    }

    // Parity: framework/tasks/tests/test_store.py::test_list_filters_internal
    #[test]
    fn list_filters_internal() {
        let (store, _dir) = new_store();
        store.ensure_task_list("test_session", None).unwrap();
        store
            .create_task("test_session", NewTask::new("visible"))
            .unwrap();
        let mut hidden = NewTask::new("hidden");
        hidden.metadata = meta_map(json!({"_internal": true}));
        store.create_task("test_session", hidden).unwrap();
        assert_eq!(store.list_tasks("test_session", false).len(), 1);
        assert_eq!(store.list_tasks("test_session", true).len(), 2);
    }

    // Parity: framework/tasks/tests/test_store.py::test_concurrent_create_distinct_ids
    #[test]
    fn concurrent_create_distinct_ids() {
        let (store, _dir) = new_store();
        store.ensure_task_list("test_session", None).unwrap();
        let store = StdArc::new(store);
        let mut handles = Vec::new();
        for i in 0..20 {
            let store = StdArc::clone(&store);
            handles.push(std::thread::spawn(move || {
                store
                    .create_task("test_session", NewTask::new(format!("t{i}")))
                    .unwrap()
                    .id
            }));
        }
        let mut ids: Vec<i64> = handles
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .collect();
        ids.sort_unstable();
        assert_eq!(ids, (1..=20).collect::<Vec<i64>>());
    }

    // Parity: framework/tasks/tests/test_store.py::test_update_returns_changed_fields
    #[test]
    fn update_returns_changed_fields() {
        let (store, _dir) = new_store();
        store.ensure_task_list("test_session", None).unwrap();
        let record = store
            .create_task("test_session", NewTask::new("orig"))
            .unwrap();
        let opts = UpdateTaskOptions {
            subject: Some("orig".to_string()),
            status: Some(TaskStatus::InProgress),
            ..UpdateTaskOptions::default()
        };
        let (updated, fields) = store.update_task("test_session", record.id, &opts).unwrap();
        assert_eq!(fields, vec!["status".to_string()]);
        assert_eq!(updated.unwrap().status, TaskStatus::InProgress);
    }

    // Parity: framework/tasks/tests/test_store.py::test_update_missing_returns_none
    #[test]
    fn update_missing_returns_none() {
        let (store, _dir) = new_store();
        let opts = UpdateTaskOptions {
            subject: Some("x".to_string()),
            ..UpdateTaskOptions::default()
        };
        let (updated, fields) = store.update_task("test_session", 42, &opts).unwrap();
        assert!(updated.is_none());
        assert!(fields.is_empty());
    }

    // Parity: framework/tasks/tests/test_store.py::test_metadata_patch_merges_and_deletes
    #[test]
    fn metadata_patch_merges_and_deletes() {
        let (store, _dir) = new_store();
        store.ensure_task_list("test_session", None).unwrap();
        let mut spec = NewTask::new("x");
        spec.metadata = meta_map(json!({"a": 1, "b": 2}));
        let record = store.create_task("test_session", spec).unwrap();
        let opts = UpdateTaskOptions {
            metadata_patch: Some(meta_map(json!({"a": 10, "b": null}))),
            ..UpdateTaskOptions::default()
        };
        let (updated, _) = store.update_task("test_session", record.id, &opts).unwrap();
        let updated = updated.unwrap();
        assert_eq!(updated.metadata.len(), 1);
        assert_eq!(updated.metadata.get("a"), Some(&json!(10)));
    }

    // Parity: framework/tasks/tests/test_store.py::test_blocks_bidirectional
    #[test]
    fn blocks_bidirectional() {
        let (store, _dir) = new_store();
        store.ensure_task_list("test_session", None).unwrap();
        let a = store
            .create_task("test_session", NewTask::new("a"))
            .unwrap();
        let b = store
            .create_task("test_session", NewTask::new("b"))
            .unwrap();
        let opts = UpdateTaskOptions {
            add_blocks: vec![b.id],
            ..UpdateTaskOptions::default()
        };
        let (updated_a, _) = store.update_task("test_session", a.id, &opts).unwrap();
        assert!(updated_a.unwrap().blocks.contains(&b.id));
        let fetched_b = store.get_task("test_session", b.id).unwrap();
        assert!(fetched_b.blocked_by.contains(&a.id));
    }

    // Parity: framework/tasks/tests/test_store.py::test_blocked_by_bidirectional
    #[test]
    fn blocked_by_bidirectional() {
        let (store, _dir) = new_store();
        store.ensure_task_list("test_session", None).unwrap();
        let a = store
            .create_task("test_session", NewTask::new("a"))
            .unwrap();
        let b = store
            .create_task("test_session", NewTask::new("b"))
            .unwrap();
        let opts = UpdateTaskOptions {
            add_blocked_by: vec![a.id],
            ..UpdateTaskOptions::default()
        };
        let (updated_b, _) = store.update_task("test_session", b.id, &opts).unwrap();
        assert!(updated_b.unwrap().blocked_by.contains(&a.id));
        let fetched_a = store.get_task("test_session", a.id).unwrap();
        assert!(fetched_a.blocks.contains(&b.id));
    }

    // Parity: framework/tasks/tests/test_store.py::test_delete_increments_highwatermark
    #[test]
    fn delete_increments_highwatermark() {
        let (store, _dir) = new_store();
        store.ensure_task_list("test_session", None).unwrap();
        store
            .create_task("test_session", NewTask::new("a"))
            .unwrap();
        let b = store
            .create_task("test_session", NewTask::new("b"))
            .unwrap();
        let (deleted, _) = store.delete_task("test_session", b.id).unwrap();
        assert!(deleted);
        let new_record = store
            .create_task("test_session", NewTask::new("c"))
            .unwrap();
        assert_eq!(new_record.id, b.id + 1, "deleted ids must never be reused");
    }

    // Parity: framework/tasks/tests/test_store.py::test_delete_cascades_blocks
    #[test]
    fn delete_cascades_blocks() {
        let (store, _dir) = new_store();
        store.ensure_task_list("test_session", None).unwrap();
        let a = store
            .create_task("test_session", NewTask::new("a"))
            .unwrap();
        let b = store
            .create_task("test_session", NewTask::new("b"))
            .unwrap();
        let c = store
            .create_task("test_session", NewTask::new("c"))
            .unwrap();
        store
            .update_task(
                "test_session",
                a.id,
                &UpdateTaskOptions {
                    add_blocks: vec![b.id],
                    ..UpdateTaskOptions::default()
                },
            )
            .unwrap();
        store
            .update_task(
                "test_session",
                c.id,
                &UpdateTaskOptions {
                    add_blocked_by: vec![b.id],
                    ..UpdateTaskOptions::default()
                },
            )
            .unwrap();
        let (_, cascade) = store.delete_task("test_session", b.id).unwrap();
        let mut sorted = cascade.clone();
        sorted.sort_unstable();
        let mut expected = vec![a.id, c.id];
        expected.sort_unstable();
        assert_eq!(sorted, expected);
        assert!(
            !store
                .get_task("test_session", a.id)
                .unwrap()
                .blocks
                .contains(&b.id)
        );
        assert!(
            !store
                .get_task("test_session", c.id)
                .unwrap()
                .blocked_by
                .contains(&b.id)
        );
    }

    // Parity: framework/tasks/tests/test_store.py::test_delete_missing_returns_false
    #[test]
    fn delete_missing_returns_false() {
        let (store, _dir) = new_store();
        let (deleted, cascade) = store.delete_task("test_session", 42).unwrap();
        assert!(!deleted);
        assert!(cascade.is_empty());
    }

    // Parity: framework/tasks/tests/test_store.py::test_reset_preserves_floor
    #[test]
    fn reset_preserves_floor() {
        let (store, _dir) = new_store();
        store.ensure_task_list("test_session", None).unwrap();
        for _ in 0..5 {
            store
                .create_task("test_session", NewTask::new("x"))
                .unwrap();
        }
        store.reset_task_list("test_session").unwrap();
        let new_record = store
            .create_task("test_session", NewTask::new("post-reset"))
            .unwrap();
        assert_eq!(new_record.id, 6);
    }

    // Parity: framework/tasks/tests/test_store.py::test_archiving_stamps_batch_markers
    #[test]
    fn archiving_stamps_batch_markers() {
        let (store, _dir) = new_store();
        store.ensure_task_list("test_session", None).unwrap();
        store
            .create_tasks_batch("test_session", &[TaskSpec::new("x")], Some("Grow pipeline"))
            .unwrap();
        store
            .update_task(
                "test_session",
                1,
                &UpdateTaskOptions {
                    status: Some(TaskStatus::Completed),
                    ..UpdateTaskOptions::default()
                },
            )
            .unwrap();
        store
            .update_task(
                "test_session",
                1,
                &UpdateTaskOptions {
                    status: Some(TaskStatus::Archived),
                    ..UpdateTaskOptions::default()
                },
            )
            .unwrap();

        let records = store.list_tasks("test_session", false);
        let record = &records[0];
        assert_eq!(record.status, TaskStatus::Archived);
        assert_eq!(
            record.metadata.get("archived_from"),
            Some(&json!("completed"))
        );
        assert_eq!(
            record.metadata.get("archived_goal"),
            Some(&json!("Grow pipeline"))
        );
        assert!(record.metadata.get("archived_at").unwrap().is_f64());
    }

    // Parity: framework/tasks/tests/test_store.py::test_unarchive_restores_prior_status_and_strips_markers
    #[test]
    fn unarchive_restores_prior_status_and_strips_markers() {
        let (store, _dir) = new_store();
        store.ensure_task_list("test_session", None).unwrap();
        store
            .create_task("test_session", NewTask::new("was-done"))
            .unwrap();
        store
            .create_task("test_session", NewTask::new("was-pending"))
            .unwrap();
        store
            .update_task(
                "test_session",
                1,
                &UpdateTaskOptions {
                    status: Some(TaskStatus::Completed),
                    ..UpdateTaskOptions::default()
                },
            )
            .unwrap();
        store
            .update_task(
                "test_session",
                1,
                &UpdateTaskOptions {
                    status: Some(TaskStatus::Archived),
                    ..UpdateTaskOptions::default()
                },
            )
            .unwrap();
        store
            .update_task(
                "test_session",
                2,
                &UpdateTaskOptions {
                    status: Some(TaskStatus::Archived),
                    ..UpdateTaskOptions::default()
                },
            )
            .unwrap();

        let restored = store.unarchive_tasks("test_session", &[1, 2]).unwrap();
        let mut sorted = restored.clone();
        sorted.sort_unstable();
        assert_eq!(sorted, vec![1, 2]);

        let by_id = |id: i64| store.get_task("test_session", id).unwrap();
        assert_eq!(by_id(1).status, TaskStatus::Completed);
        assert_eq!(by_id(2).status, TaskStatus::Pending);
        assert!(!by_id(1).metadata.contains_key("archived_from"));
        assert!(!by_id(1).metadata.contains_key("archived_at"));
    }

    // Parity: framework/tasks/tests/test_store.py::test_unarchive_ignores_non_archived_ids
    #[test]
    fn unarchive_ignores_non_archived_ids() {
        let (store, _dir) = new_store();
        store.ensure_task_list("test_session", None).unwrap();
        store
            .create_task("test_session", NewTask::new("active"))
            .unwrap();
        assert!(
            store
                .unarchive_tasks("test_session", &[1, 999])
                .unwrap()
                .is_empty()
        );
    }

    // Parity: framework/tasks/tests/test_store.py::test_archive_completed_archives_only_completed
    #[test]
    fn archive_completed_archives_only_completed() {
        let (store, _dir) = new_store();
        store.ensure_task_list("test_session", None).unwrap();
        store
            .create_tasks_batch(
                "test_session",
                &[
                    TaskSpec::new("done-1"),
                    TaskSpec::new("done-2"),
                    TaskSpec::new("open"),
                ],
                Some("Ship it"),
            )
            .unwrap();
        for id in [1, 2] {
            store
                .update_task(
                    "test_session",
                    id,
                    &UpdateTaskOptions {
                        status: Some(TaskStatus::Completed),
                        ..UpdateTaskOptions::default()
                    },
                )
                .unwrap();
        }
        let archived = store.archive_completed_tasks("test_session").unwrap();
        let mut ids: Vec<i64> = archived.iter().map(|record| record.id).collect();
        ids.sort_unstable();
        assert_eq!(ids, vec![1, 2]);
        assert_eq!(
            store.get_task("test_session", 1).unwrap().status,
            TaskStatus::Archived
        );
        assert_eq!(
            store.get_task("test_session", 2).unwrap().status,
            TaskStatus::Archived
        );
        assert_eq!(
            store.get_task("test_session", 3).unwrap().status,
            TaskStatus::Pending
        );
        let first = store.get_task("test_session", 1).unwrap();
        assert_eq!(
            first.metadata.get("archived_from"),
            Some(&json!("completed"))
        );
        assert_eq!(first.metadata.get("archived_goal"), Some(&json!("Ship it")));
        assert!(first.metadata.get("archived_at").unwrap().is_f64());
    }

    // Parity: framework/tasks/tests/test_store.py::test_archive_completed_is_noop_without_completed
    #[test]
    fn archive_completed_is_noop_without_completed() {
        let (store, _dir) = new_store();
        store.ensure_task_list("test_session", None).unwrap();
        store
            .create_task("test_session", NewTask::new("open"))
            .unwrap();
        store
            .update_task(
                "test_session",
                1,
                &UpdateTaskOptions {
                    status: Some(TaskStatus::InProgress),
                    ..UpdateTaskOptions::default()
                },
            )
            .unwrap();
        assert!(
            store
                .archive_completed_tasks("test_session")
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            store.get_task("test_session", 1).unwrap().status,
            TaskStatus::InProgress
        );
    }

    // Parity: framework/tasks/tests/test_store.py::test_archive_completed_missing_list_returns_empty
    #[test]
    fn archive_completed_missing_list_returns_empty() {
        let (store, _dir) = new_store();
        assert!(
            store
                .archive_completed_tasks("test_session")
                .unwrap()
                .is_empty()
        );
        assert!(!store.list_exists("test_session"));
    }

    // Parity: framework/tasks/tests/test_store.py::test_archive_completed_second_call_is_noop_and_preserves_stamps
    #[test]
    fn archive_completed_second_call_is_noop_and_preserves_stamps() {
        let (store, _dir) = new_store();
        store.ensure_task_list("test_session", None).unwrap();
        store
            .create_task("test_session", NewTask::new("done"))
            .unwrap();
        store
            .update_task(
                "test_session",
                1,
                &UpdateTaskOptions {
                    status: Some(TaskStatus::Completed),
                    ..UpdateTaskOptions::default()
                },
            )
            .unwrap();
        let first = store.archive_completed_tasks("test_session").unwrap();
        assert_eq!(first.len(), 1);
        let stamp = store
            .get_task("test_session", 1)
            .unwrap()
            .metadata
            .get("archived_at")
            .cloned();
        assert!(
            store
                .archive_completed_tasks("test_session")
                .unwrap()
                .is_empty()
        );
        let after = store.get_task("test_session", 1).unwrap();
        assert_eq!(after.status, TaskStatus::Archived);
        assert_eq!(after.metadata.get("archived_at").cloned(), stamp);
    }

    // Parity: framework/tasks/tests/test_store.py::test_archive_completed_then_unarchive_restores_completed
    #[test]
    fn archive_completed_then_unarchive_restores_completed() {
        let (store, _dir) = new_store();
        store.ensure_task_list("test_session", None).unwrap();
        store
            .create_tasks_batch(
                "test_session",
                &[TaskSpec::new("done"), TaskSpec::new("open")],
                Some("Ship it"),
            )
            .unwrap();
        store
            .update_task(
                "test_session",
                1,
                &UpdateTaskOptions {
                    status: Some(TaskStatus::Completed),
                    ..UpdateTaskOptions::default()
                },
            )
            .unwrap();
        assert_eq!(
            store.archive_completed_tasks("test_session").unwrap().len(),
            1
        );
        assert_eq!(
            store.unarchive_tasks("test_session", &[1]).unwrap(),
            vec![1]
        );
        let restored = store.get_task("test_session", 1).unwrap();
        assert_eq!(restored.status, TaskStatus::Completed);
        assert!(!restored.metadata.contains_key("archived_from"));
        assert!(!restored.metadata.contains_key("archived_at"));
    }

    // Parity: framework/tasks/tests/test_store.py::test_claim_ok
    #[test]
    fn claim_ok() {
        let (store, _dir) = new_store();
        store.ensure_task_list("test_session", None).unwrap();
        let record = store
            .create_task("test_session", NewTask::new("x"))
            .unwrap();
        let result = store
            .claim_task_with_busy_check("test_session", record.id, "agent_a")
            .unwrap();
        assert_eq!(result.kind(), "ok");
        assert_eq!(result.record().unwrap().owner.as_deref(), Some("agent_a"));
    }

    // Parity: framework/tasks/tests/test_store.py::test_claim_already_owned
    #[test]
    fn claim_already_owned() {
        let (store, _dir) = new_store();
        store.ensure_task_list("test_session", None).unwrap();
        let mut spec = NewTask::new("x");
        spec.owner = Some("agent_a".to_string());
        let record = store.create_task("test_session", spec).unwrap();
        let result = store
            .claim_task_with_busy_check("test_session", record.id, "agent_b")
            .unwrap();
        assert_eq!(result.kind(), "already_owned");
        assert_eq!(result.owner(), Some("agent_a"));
    }

    // Parity: framework/tasks/tests/test_store.py::test_claim_not_found
    #[test]
    fn claim_not_found() {
        let (store, _dir) = new_store();
        let result = store
            .claim_task_with_busy_check("test_session", 999, "agent_a")
            .unwrap();
        assert_eq!(result.kind(), "not_found");
    }

    // Parity: framework/tasks/tests/test_store.py::test_claim_blocked
    #[test]
    fn claim_blocked() {
        let (store, _dir) = new_store();
        store.ensure_task_list("test_session", None).unwrap();
        let a = store
            .create_task("test_session", NewTask::new("prereq"))
            .unwrap();
        let b = store
            .create_task("test_session", NewTask::new("dep"))
            .unwrap();
        store
            .update_task(
                "test_session",
                b.id,
                &UpdateTaskOptions {
                    add_blocked_by: vec![a.id],
                    ..UpdateTaskOptions::default()
                },
            )
            .unwrap();
        let result = store
            .claim_task_with_busy_check("test_session", b.id, "agent_a")
            .unwrap();
        assert_eq!(result.kind(), "blocked");
        assert!(result.blocked_by().contains(&a.id));
    }

    // Parity-exempt: claim state machine's fifth result — a completed task is
    // never claimable.
    #[test]
    fn claim_already_completed() {
        let (store, _dir) = new_store();
        store.ensure_task_list("test_session", None).unwrap();
        let record = store
            .create_task("test_session", NewTask::new("x"))
            .unwrap();
        store
            .update_task(
                "test_session",
                record.id,
                &UpdateTaskOptions {
                    status: Some(TaskStatus::Completed),
                    ..UpdateTaskOptions::default()
                },
            )
            .unwrap();
        let result = store
            .claim_task_with_busy_check("test_session", record.id, "agent_a")
            .unwrap();
        assert_eq!(result.kind(), "already_completed");
    }

    // Verifier REG-012: a failed write is an error, not `not_found`.
    #[cfg(unix)]
    #[test]
    fn claim_write_failure_is_an_error() {
        use std::os::unix::fs::PermissionsExt;
        let (store, _dir) = new_store();
        store.ensure_task_list("test_session", None).unwrap();
        let record = store
            .create_task("test_session", NewTask::new("x"))
            .unwrap();
        let dir = store.list_dir("test_session").unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o555)).unwrap();
        let result = store.claim_task_with_busy_check("test_session", record.id, "agent_a");
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(result.is_err(), "write failure must surface: {result:?}");
    }

    // Parity-exempt: re-claiming an already-owned task by the same claimant is
    // a no-op success.
    #[test]
    fn claim_same_owner_is_ok_and_keeps_updated_at() {
        let (store, _dir) = new_store();
        store.ensure_task_list("test_session", None).unwrap();
        let record = store
            .create_task("test_session", NewTask::new("x"))
            .unwrap();
        store
            .claim_task_with_busy_check("test_session", record.id, "agent_a")
            .unwrap();
        let before = store.get_task("test_session", record.id).unwrap();
        let result = store
            .claim_task_with_busy_check("test_session", record.id, "agent_a")
            .unwrap();
        assert_eq!(result.kind(), "ok");
        assert_eq!(result.record().unwrap().owner.as_deref(), Some("agent_a"));
        assert_eq!(result.record().unwrap().updated_at, before.updated_at);
    }

    // Parity: framework/tasks/tests/test_store.py::test_ensure_task_list_idempotent
    #[test]
    fn ensure_task_list_idempotent() {
        let (store, _dir) = new_store();
        let first = store.ensure_task_list("test_session", None).unwrap();
        let second = store.ensure_task_list("test_session", None).unwrap();
        assert_eq!(first.created_at, second.created_at);
    }

    // Parity: framework/tasks/tests/test_store.py::test_set_goal_before_any_tasks
    #[test]
    fn set_goal_before_any_tasks() {
        let (store, _dir) = new_store();
        store
            .set_goal("test_session", "Checking 20 Instagram profiles")
            .unwrap();
        let meta = store.get_meta("test_session").unwrap();
        assert_eq!(meta.goal.as_deref(), Some("Checking 20 Instagram profiles"));
        assert!(store.list_tasks("test_session", false).is_empty());
    }

    // Parity: framework/tasks/tests/test_store.py::test_task_create_without_goal_keeps_seeded_goal
    #[test]
    fn task_create_without_goal_keeps_seeded_goal() {
        let (store, _dir) = new_store();
        store
            .set_goal("test_session", "Checking 20 Instagram profiles")
            .unwrap();
        store
            .create_tasks_batch("test_session", &[TaskSpec::new("triage batch")], None)
            .unwrap();
        let meta = store.get_meta("test_session").unwrap();
        assert_eq!(meta.goal.as_deref(), Some("Checking 20 Instagram profiles"));
    }

    // Parity: framework/tasks/tests/test_store.py::test_task_create_with_goal_overwrites_seeded_goal
    #[test]
    fn task_create_with_goal_overwrites_seeded_goal() {
        let (store, _dir) = new_store();
        store.set_goal("test_session", "Seeded by queen").unwrap();
        store
            .create_tasks_batch(
                "test_session",
                &[TaskSpec::new("t")],
                Some("Refined by worker"),
            )
            .unwrap();
        let meta = store.get_meta("test_session").unwrap();
        assert_eq!(meta.goal.as_deref(), Some("Refined by worker"));
    }

    // Parity: framework/tasks/tests/test_store.py::test_fallback_path_for_unknown_session
    #[test]
    fn fallback_path_for_unknown_session() {
        let (store, dir) = new_store();
        store
            .ensure_task_list("free_floating_session", None)
            .unwrap();
        assert!(
            dir.path()
                .join("_misc")
                .join("free_floating_session")
                .join("tasks.json")
                .exists()
        );
    }

    // Parity: framework/tasks/tests/test_store.py::test_canonical_queen_session_dir_wins
    #[test]
    fn canonical_queen_session_dir_wins() {
        let (store, dir) = new_store();
        let sid = "session_20260429_test";
        let canonical = dir
            .path()
            .join("queens")
            .join("queen_growth")
            .join("sessions")
            .join(sid);
        std::fs::create_dir_all(&canonical).unwrap();
        std::fs::write(canonical.join("events.jsonl"), b"").unwrap();

        store.ensure_task_list(sid, None).unwrap();
        let record = store.create_task(sid, NewTask::new("hello")).unwrap();
        assert!(canonical.join("tasks.json").exists());
        assert!(
            !dir.path()
                .join("_misc")
                .join(sid)
                .join("tasks.json")
                .exists()
        );
        let fetched = store.list_tasks(sid, false);
        assert_eq!(fetched.len(), 1);
        assert_eq!(fetched[0].id, record.id);
    }

    // Parity: framework/tasks/tests/test_store.py::test_colony_queen_session_dir_wins
    #[test]
    fn colony_queen_session_dir_wins() {
        let (store, dir) = new_store();
        let sid = "session_20260429_overseer";
        let canonical = dir
            .path()
            .join("colonies")
            .join("alpha")
            .join("queens")
            .join("queen_growth")
            .join("sessions")
            .join(sid);
        std::fs::create_dir_all(&canonical).unwrap();
        std::fs::write(canonical.join("events.jsonl"), b"").unwrap();
        store.ensure_task_list(sid, None).unwrap();
        let record = store.create_task(sid, NewTask::new("oversee me")).unwrap();
        assert!(canonical.join("tasks.json").exists());
        let fetched = store.list_tasks(sid, false);
        assert_eq!(fetched.len(), 1);
        assert_eq!(fetched[0].id, record.id);
    }

    // Parity: framework/tasks/tests/test_store.py::test_colony_worker_session_dir_wins
    #[test]
    fn colony_worker_session_dir_wins() {
        let (store, dir) = new_store();
        let sid = "session_20260513_worker";
        let canonical = dir
            .path()
            .join("colonies")
            .join("alpha")
            .join("workers")
            .join(sid);
        std::fs::create_dir_all(&canonical).unwrap();
        std::fs::write(canonical.join("events.jsonl"), b"").unwrap();
        store.ensure_task_list(sid, None).unwrap();
        let record = store.create_task(sid, NewTask::new("worker work")).unwrap();
        assert!(canonical.join("tasks.json").exists());
        let fetched = store.list_tasks(sid, false);
        assert_eq!(fetched.len(), 1);
        assert_eq!(fetched[0].id, record.id);
    }

    /// Serialises the three cache tests: they all reset the process-global
    /// session-dir cache, and the avoids-rescan test asserts an exact scan
    /// count.
    static CACHE_TEST_LOCK: Mutex<()> = Mutex::new(());

    // Parity: framework/tasks/tests/test_store.py::test_session_dir_cache_avoids_rescan
    #[test]
    fn session_dir_cache_avoids_rescan() {
        let _serial = CACHE_TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let sid = "session_20260101_000000_abc";
        let canonical = dir
            .path()
            .join("queens")
            .join("vision_queen")
            .join("sessions")
            .join(sid);
        std::fs::create_dir_all(&canonical).unwrap();
        reset_session_dir_cache();
        reset_scan_count();

        let first = session_storage_dir(sid, dir.path()).unwrap();
        for _ in 0..20 {
            assert_eq!(session_storage_dir(sid, dir.path()).unwrap(), canonical);
        }
        assert_eq!(first, canonical);
        assert_eq!(scan_count(), 1, "scanned once; later lookups from cache");
    }

    // Parity: framework/tasks/tests/test_store.py::test_session_dir_cache_skips_negative
    #[test]
    fn session_dir_cache_skips_negative() {
        let _serial = CACHE_TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let sid = "session_20260101_000001_def";
        reset_session_dir_cache();
        assert_eq!(
            session_storage_dir(sid, dir.path()).unwrap(),
            dir.path().join("_misc").join(sid)
        );
        let canonical = dir
            .path()
            .join("queens")
            .join("q")
            .join("sessions")
            .join(sid);
        std::fs::create_dir_all(&canonical).unwrap();
        assert_eq!(session_storage_dir(sid, dir.path()).unwrap(), canonical);
    }

    // Parity: framework/tasks/tests/test_store.py::test_session_dir_cache_invalidates_on_delete
    #[test]
    fn session_dir_cache_invalidates_on_delete() {
        let _serial = CACHE_TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let sid = "session_20260101_000002_ghi";
        reset_session_dir_cache();
        let canonical = dir
            .path()
            .join("queens")
            .join("q")
            .join("sessions")
            .join(sid);
        std::fs::create_dir_all(&canonical).unwrap();
        assert_eq!(session_storage_dir(sid, dir.path()).unwrap(), canonical);
        std::fs::remove_dir_all(&canonical).unwrap();
        assert_eq!(
            session_storage_dir(sid, dir.path()).unwrap(),
            dir.path().join("_misc").join(sid)
        );
    }

    // Parity-exempt: empty session id is rejected (upstream ValueError text).
    #[test]
    fn empty_session_id_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let error = session_storage_dir("", dir.path()).unwrap_err();
        assert_eq!(error.to_string(), "session_id must be a non-empty string");
    }

    // Parity: framework/tasks/tests/test_e2e.py::test_graceful_no_op_preserves_files
    #[test]
    fn missing_document_reads_as_empty() {
        let (store, _dir) = new_store();
        assert!(store.get_task("absent", 1).is_none());
        assert!(store.list_tasks("absent", false).is_empty());
        assert!(store.get_meta("absent").is_none());
        assert!(!store.list_exists("absent"));
        let (updated, fields) = store
            .update_task("absent", 1, &UpdateTaskOptions::default())
            .unwrap();
        assert!(updated.is_none());
        assert!(fields.is_empty());
        assert!(!store.delete_task("absent", 1).unwrap().0);
        assert_eq!(
            store
                .claim_task_with_busy_check("absent", 1, "a")
                .unwrap()
                .kind(),
            "not_found"
        );
        // Reads never create the document as a side effect.
        assert!(!store.list_exists("absent"));
    }

    // Parity: core/framework/tasks/store.py::_read_doc_sync — invalid JSON or
    // an unknown status makes pydantic reject the document; the whole list
    // reads as empty.
    #[test]
    fn corrupt_document_reads_as_empty() {
        let (store, dir) = new_store();
        let record = store
            .create_task("test_session", NewTask::new("legacy"))
            .unwrap();
        let path = store.doc_path("test_session").unwrap();
        assert!(store.get_task("test_session", record.id).is_some());

        // Unknown status string.
        let raw = std::fs::read_to_string(&path).unwrap();
        let mut doc: Value = serde_json::from_str(&raw).unwrap();
        doc["tasks"][0]["status"] = json!("bogus");
        std::fs::write(&path, serde_json::to_vec(&doc).unwrap()).unwrap();
        assert!(store.get_task("test_session", record.id).is_none());
        assert!(store.list_tasks("test_session", false).is_empty());

        // Malformed JSON.
        std::fs::write(&path, b"{not json").unwrap();
        assert!(store.get_task("test_session", record.id).is_none());
        assert!(store.list_tasks("test_session", true).is_empty());

        // The fallback path for a corrupt str is a fresh canonical location;
        // writing again recovers.
        store
            .create_task("test_session", NewTask::new("fresh"))
            .unwrap();
        assert_eq!(store.list_tasks("test_session", false).len(), 1);
        let _ = dir;
    }

    // Parity-exempt: the document is written with a 2-space indent and no
    // trailing newline (pydantic `model_dump_json(indent=2)`), atomically and
    // owner-only (0600).
    #[test]
    fn document_write_format_and_permissions() {
        let (store, _dir) = new_store();
        store
            .create_task("test_session", NewTask::new("x"))
            .unwrap();
        let path = store.doc_path("test_session").unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(
            text.starts_with("{\n  \"meta\": {"),
            "unexpected format: {text}"
        );
        assert!(!text.ends_with('\n'), "pydantic emits no trailing newline");
        let value: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value["highwatermark"], json!(1));
        assert_eq!(value["tasks"][0]["status"], json!("pending"));

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
    }

    // Parity-exempt: idle sweep flips stale in_progress tasks to abandoned,
    // is idempotent, and leaves other statuses alone.
    #[test]
    fn sweep_idle_tasks_marks_stale_and_is_idempotent() {
        let (store, _dir) = new_store();
        store.ensure_task_list("test_session", None).unwrap();
        let stale = store
            .create_task("test_session", NewTask::new("stale"))
            .unwrap();
        let fresh = store
            .create_task("test_session", NewTask::new("fresh"))
            .unwrap();
        let pending = store
            .create_task("test_session", NewTask::new("pending"))
            .unwrap();

        let in_progress = UpdateTaskOptions {
            status: Some(TaskStatus::InProgress),
            ..UpdateTaskOptions::default()
        };
        store
            .update_task("test_session", stale.id, &in_progress)
            .unwrap();
        store
            .update_task("test_session", fresh.id, &in_progress)
            .unwrap();

        // Age the stale task past the 30-minute threshold by rewriting the
        // document's updated_at (exercise the persisted field).
        let path = store.doc_path("test_session").unwrap();
        let mut doc: Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        for task in doc["tasks"].as_array_mut().unwrap() {
            if task["id"] == json!(stale.id) {
                task["updated_at"] = json!(now_seconds() - IDLE_TASK_THRESHOLD_SECONDS - 10.0);
            }
        }
        std::fs::write(&path, serde_json::to_vec_pretty(&doc).unwrap()).unwrap();

        let changed = store.sweep_idle_tasks("test_session").unwrap();
        assert_eq!(changed.len(), 1);
        assert_eq!(changed[0].id, stale.id);
        assert_eq!(
            store.get_task("test_session", stale.id).unwrap().status,
            TaskStatus::Abandoned
        );
        assert_eq!(
            store.get_task("test_session", fresh.id).unwrap().status,
            TaskStatus::InProgress
        );
        assert_eq!(
            store.get_task("test_session", pending.id).unwrap().status,
            TaskStatus::Pending
        );

        // Second sweep is a no-op and writes nothing.
        assert!(store.sweep_idle_tasks("test_session").unwrap().is_empty());
    }

    // Parity-exempt: reset/delete/update on a missing document are graceful
    // no-ops (upstream returns early).
    #[test]
    fn mutations_on_missing_document_are_noops() {
        let (store, _dir) = new_store();
        store.reset_task_list("absent").unwrap();
        assert!(store.unarchive_tasks("absent", &[1]).unwrap().is_empty());
        assert!(store.sweep_idle_tasks("absent").unwrap().is_empty());
        // set_goal creates the document (upstream seeds meta.goal).
        store.set_goal("absent", "goal").unwrap();
        assert_eq!(
            store.get_meta("absent").unwrap().goal.as_deref(),
            Some("goal")
        );
    }

    // Parity-exempt: batch validation rejects the whole batch before writing.
    #[test]
    fn create_batch_rejects_empty_subject_atomically() {
        let (store, _dir) = new_store();
        let error = store
            .create_tasks_batch(
                "test_session",
                &[TaskSpec::new("good"), TaskSpec::new("   ")],
                None,
            )
            .unwrap_err();
        assert_eq!(
            error.to_string(),
            "specs[1].subject must be a non-empty string"
        );
        assert!(!store.list_exists("test_session"));
        assert!(
            store
                .create_tasks_batch("test_session", &[], None)
                .unwrap()
                .is_empty()
        );
        assert!(!store.list_exists("test_session"));
    }

    // Parity-exempt: `ensure_task_list` records the creator only on creation.
    #[test]
    fn ensure_task_list_records_creator_once() {
        let (store, _dir) = new_store();
        let first = store.ensure_task_list("s", Some("creator")).unwrap();
        assert_eq!(first.creator_agent_id.as_deref(), Some("creator"));
        let second = store.ensure_task_list("s", Some("other")).unwrap();
        assert_eq!(second.creator_agent_id.as_deref(), Some("creator"));
    }
}
