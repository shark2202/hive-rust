//! Task data models.
//!
//! Trace: DATA-06. Parity: `framework/tasks/models.py`. Go reference:
//! `go_hive/go-hive/internal/tasks/models.go`.

use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// Seconds an `in_progress` task may stay untouched before `sweep_idle_tasks`
/// marks it `abandoned`. Upstream: `IDLE_TASK_THRESHOLD_SECONDS = 30 * 60`.
pub const IDLE_TASK_THRESHOLD_SECONDS: f64 = 30.0 * 60.0;

/// Wall-clock seconds since the Unix epoch as a float, mirroring Python's
/// `time.time()`.
pub fn now_seconds() -> f64 {
    match std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) {
        Ok(duration) => duration.as_secs_f64(),
        // The clock predates the epoch; upstream's `time.time()` never does,
        // but returning 0 keeps every arithmetic path total.
        Err(_) => 0.0,
    }
}

/// One task lifecycle state. Upstream: `class TaskStatus(StrEnum)`.
///
/// The `archived` state is distinct from deletion: archived tasks leave the
/// default plan but stay readable/editable and can be restored; deleted ids are
/// retired permanently and never reused (see the high-water-mark).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    #[default]
    Pending,
    InProgress,
    Completed,
    Abandoned,
    Archived,
}

impl TaskStatus {
    /// Every valid status, in upstream declaration order.
    pub const ALL: [TaskStatus; 5] = [
        TaskStatus::Pending,
        TaskStatus::InProgress,
        TaskStatus::Completed,
        TaskStatus::Abandoned,
        TaskStatus::Archived,
    ];

    /// The on-disk/user-facing string form (`"in_progress"`, …).
    pub fn as_str(self) -> &'static str {
        match self {
            TaskStatus::Pending => "pending",
            TaskStatus::InProgress => "in_progress",
            TaskStatus::Completed => "completed",
            TaskStatus::Abandoned => "abandoned",
            TaskStatus::Archived => "archived",
        }
    }

    /// Parse an exact status string. Upstream's `TaskStatus(value)` raises on
    /// anything else; callers that restore archived tasks fall back to
    /// `pending` instead.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "pending" => Some(TaskStatus::Pending),
            "in_progress" => Some(TaskStatus::InProgress),
            "completed" => Some(TaskStatus::Completed),
            "abandoned" => Some(TaskStatus::Abandoned),
            "archived" => Some(TaskStatus::Archived),
            _ => None,
        }
    }
}

impl fmt::Display for TaskStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One unit of work tracked by an agent.
///
/// Field order matches `TaskRecord` so the on-disk JSON is byte-compatible with
/// pydantic's `model_dump_json(indent=2)`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TaskRecord {
    /// Monotonic, never reused — see [`crate::TaskStore`].
    pub id: i64,
    pub subject: String,
    #[serde(default)]
    pub description: String,
    /// Present-continuous label surfaced in the UI.
    #[serde(default)]
    pub active_form: Option<String>,
    /// `agent_id` of the owning agent.
    #[serde(default)]
    pub owner: Option<String>,
    #[serde(default)]
    pub status: TaskStatus,
    #[serde(default)]
    pub blocks: Vec<i64>,
    #[serde(default)]
    pub blocked_by: Vec<i64>,
    #[serde(default)]
    pub metadata: Map<String, Value>,
    #[serde(default = "now_seconds")]
    pub created_at: f64,
    #[serde(default = "now_seconds")]
    pub updated_at: f64,
}

impl TaskRecord {
    /// A fresh `pending` record with empty dependency lists and metadata.
    pub fn new(id: i64, subject: impl Into<String>) -> Self {
        let now = now_seconds();
        Self {
            id,
            subject: subject.into(),
            description: String::new(),
            active_form: None,
            owner: None,
            status: TaskStatus::Pending,
            blocks: Vec::new(),
            blocked_by: Vec::new(),
            metadata: Map::new(),
            created_at: now,
            updated_at: now,
        }
    }
}

/// Per-list metadata, embedded in [`TaskListDocument`].
///
/// The list's identity comes from its on-disk path; `session_id` is not stored
/// here because it is already encoded in the parent folder.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TaskListMeta {
    /// Always `"session"` — colony template lists were removed upstream.
    #[serde(default = "default_role")]
    pub role: String,
    #[serde(default)]
    pub creator_agent_id: Option<String>,
    /// The user-facing goal this task list serves.
    #[serde(default)]
    pub goal: Option<String>,
    #[serde(default = "now_seconds")]
    pub created_at: f64,
    #[serde(default = "default_schema_version")]
    pub schema_version: i64,
}

fn default_role() -> String {
    "session".to_string()
}

fn default_schema_version() -> i64 {
    1
}

impl TaskListMeta {
    /// Upstream defaults: `role="session"`, `schema_version=1`,
    /// `created_at=time.time()`.
    pub fn new() -> Self {
        Self {
            role: default_role(),
            creator_agent_id: None,
            goal: None,
            created_at: now_seconds(),
            schema_version: default_schema_version(),
        }
    }
}

impl Default for TaskListMeta {
    fn default() -> Self {
        Self::new()
    }
}

/// The whole task list, persisted as one JSON document at
/// `{session_storage_dir}/tasks.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TaskListDocument {
    pub meta: TaskListMeta,
    #[serde(default)]
    pub highwatermark: i64,
    #[serde(default)]
    pub tasks: Vec<TaskRecord>,
}

impl TaskListDocument {
    pub fn new(meta: TaskListMeta) -> Self {
        Self {
            meta,
            highwatermark: 0,
            tasks: Vec::new(),
        }
    }

    /// Next monotonic id: `max(existing ids, highwatermark) + 1`.
    pub fn next_id(&self) -> i64 {
        let max_existing = self.tasks.iter().map(|record| record.id).max().unwrap_or(0);
        max_existing.max(self.highwatermark) + 1
    }
}

/// Outcome of an atomic owner-claim. Tagged union mirroring the upstream
/// `ClaimOk | ClaimNotFound | ClaimAlreadyOwned | ClaimAlreadyCompleted |
/// ClaimBlocked` dataclasses.
#[derive(Debug, Clone, PartialEq)]
pub enum ClaimResult {
    Ok(Box<TaskRecord>),
    NotFound,
    AlreadyOwned { by: String },
    AlreadyCompleted,
    Blocked { by: Vec<i64> },
}

impl ClaimResult {
    /// The upstream `.kind` discriminator.
    pub fn kind(&self) -> &'static str {
        match self {
            ClaimResult::Ok(_) => "ok",
            ClaimResult::NotFound => "not_found",
            ClaimResult::AlreadyOwned { .. } => "already_owned",
            ClaimResult::AlreadyCompleted => "already_completed",
            ClaimResult::Blocked { .. } => "blocked",
        }
    }

    /// The claimed record for `ok`.
    pub fn record(&self) -> Option<&TaskRecord> {
        match self {
            ClaimResult::Ok(record) => Some(record.as_ref()),
            _ => None,
        }
    }

    /// The current owner for `already_owned`.
    pub fn owner(&self) -> Option<&str> {
        match self {
            ClaimResult::AlreadyOwned { by } => Some(by),
            _ => None,
        }
    }

    /// The unresolved blocker ids for `blocked`.
    pub fn blocked_by(&self) -> &[i64] {
        match self {
            ClaimResult::Blocked { by } => by,
            _ => &[],
        }
    }
}

/// Pure predicate: an `in_progress` task whose `updated_at` is older than
/// [`IDLE_TASK_THRESHOLD_SECONDS`] is idle.
///
/// Upstream `is_task_idle(record, *, now=None)`; pass the sweep's `now` so all
/// records in one pass share a clock.
pub fn is_task_idle(record: &TaskRecord, now: f64) -> bool {
    record.status == TaskStatus::InProgress && now - record.updated_at > IDLE_TASK_THRESHOLD_SECONDS
}

/// [`is_task_idle`] with the current wall clock.
pub fn is_task_idle_now(record: &TaskRecord) -> bool {
    is_task_idle(record, now_seconds())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // Parity: framework/tasks/models.py::TaskStatus — all five members and
    // their exact serialized spellings.
    #[test]
    fn task_status_round_trips_all_values() {
        let expected = [
            (TaskStatus::Pending, "pending"),
            (TaskStatus::InProgress, "in_progress"),
            (TaskStatus::Completed, "completed"),
            (TaskStatus::Abandoned, "abandoned"),
            (TaskStatus::Archived, "archived"),
        ];
        assert_eq!(expected.len(), TaskStatus::ALL.len());
        for (status, text) in expected {
            assert_eq!(status.as_str(), text);
            assert_eq!(TaskStatus::parse(text), Some(status));
            let encoded = serde_json::to_string(&status).unwrap();
            assert_eq!(encoded, format!("\"{text}\""));
            let decoded: TaskStatus = serde_json::from_str(&encoded).unwrap();
            assert_eq!(decoded, status);
        }
        assert_eq!(TaskStatus::parse("bogus"), None);
        assert_eq!(TaskStatus::parse("Pending"), None);
    }

    // Parity: framework/tasks/models.py::TaskRecord — pydantic defaults.
    #[test]
    fn task_record_defaults_match_upstream() {
        let record = TaskRecord::new(1, "hi");
        assert_eq!(record.id, 1);
        assert_eq!(record.subject, "hi");
        assert_eq!(record.description, "");
        assert_eq!(record.active_form, None);
        assert_eq!(record.owner, None);
        assert_eq!(record.status, TaskStatus::Pending);
        assert!(record.blocks.is_empty());
        assert!(record.blocked_by.is_empty());
        assert!(record.metadata.is_empty());
        assert!(record.created_at > 0.0);
        assert_eq!(record.created_at, record.updated_at);
    }

    // Parity: framework/tasks/models.py::TaskListMeta / TaskListDocument —
    // role "session", schema_version 1, highwatermark 0, empty tasks.
    #[test]
    fn document_defaults_match_upstream() {
        let meta = TaskListMeta::new();
        assert_eq!(meta.role, "session");
        assert_eq!(meta.creator_agent_id, None);
        assert_eq!(meta.goal, None);
        assert_eq!(meta.schema_version, 1);
        assert!(meta.created_at > 0.0);

        let doc = TaskListDocument::new(meta);
        assert_eq!(doc.highwatermark, 0);
        assert!(doc.tasks.is_empty());
        assert_eq!(doc.next_id(), 1);
    }

    // Parity: framework/tasks/models.py::TaskRecord.model_dump_json —
    // key order and null/list defaults survive a serialize/deserialize round
    // trip.
    #[test]
    fn record_round_trip_preserves_fields_and_key_order() {
        let mut record = TaskRecord::new(7, "ship it");
        record.description = "a description".into();
        record.active_form = Some("shipping".into());
        record.owner = Some("agent_a".into());
        record.status = TaskStatus::InProgress;
        record.blocks = vec![8, 9];
        record.blocked_by = vec![3];
        record.metadata = json!({"k": "v", "n": 2}).as_object().unwrap().clone();

        let text = serde_json::to_string_pretty(&record).unwrap();
        let decoded: TaskRecord = serde_json::from_str(&text).unwrap();
        assert_eq!(decoded, record);

        let value: Value = serde_json::from_str(&text).unwrap();
        let object = value.as_object().unwrap();
        let keys: Vec<&str> = object.keys().map(String::as_str).collect();
        assert_eq!(
            keys,
            vec![
                "id",
                "subject",
                "description",
                "active_form",
                "owner",
                "status",
                "blocks",
                "blocked_by",
                "metadata",
                "created_at",
                "updated_at",
            ]
        );
        assert_eq!(object["status"], json!("in_progress"));
    }

    // Parity: framework/tasks/models.py::is_task_idle — only in_progress and
    // strictly past the 30-minute threshold.
    #[test]
    fn is_task_idle_threshold_and_status() {
        let mut record = TaskRecord::new(1, "x");
        record.updated_at = 1_000.0;
        let threshold = IDLE_TASK_THRESHOLD_SECONDS;

        record.status = TaskStatus::Pending;
        assert!(!is_task_idle(&record, 1_000.0 + threshold + 1.0));

        record.status = TaskStatus::InProgress;
        assert!(!is_task_idle(&record, 1_000.0));
        assert!(
            !is_task_idle(&record, 1_000.0 + threshold),
            "boundary is strict"
        );
        assert!(is_task_idle(&record, 1_000.0 + threshold + 0.001));
        assert_eq!(threshold, 1_800.0);
    }

    // Parity: framework/tasks/models.py::ClaimResult — kind discriminator and
    // payload accessors for all five variants.
    #[test]
    fn claim_result_kinds() {
        let record = TaskRecord::new(1, "x");
        assert_eq!(ClaimResult::Ok(Box::new(record.clone())).kind(), "ok");
        assert_eq!(
            ClaimResult::Ok(Box::new(record.clone())).record(),
            Some(&record)
        );
        assert_eq!(ClaimResult::NotFound.kind(), "not_found");
        assert_eq!(ClaimResult::NotFound.record(), None);
        let owned = ClaimResult::AlreadyOwned { by: "a".into() };
        assert_eq!(owned.kind(), "already_owned");
        assert_eq!(owned.owner(), Some("a"));
        assert_eq!(ClaimResult::AlreadyCompleted.kind(), "already_completed");
        let blocked = ClaimResult::Blocked { by: vec![2, 3] };
        assert_eq!(blocked.kind(), "blocked");
        assert_eq!(blocked.blocked_by(), &[2, 3]);
    }

    // Parity: framework/tasks/models.py::TaskListDocument.next_id — the
    // high-water-mark is the floor even when no live task carries that id.
    #[test]
    fn next_id_respects_highwatermark() {
        let mut doc = TaskListDocument::new(TaskListMeta::new());
        assert_eq!(doc.next_id(), 1);
        doc.tasks.push(TaskRecord::new(2, "a"));
        assert_eq!(doc.next_id(), 3);
        doc.highwatermark = 10;
        assert_eq!(doc.next_id(), 11);
    }

    // Parity-exempt: default README of a legacy document missing optional
    // fields (pydantic fills defaults).
    #[test]
    fn deserialize_fills_pydantic_defaults() {
        let text = r#"{"id":1,"subject":"x","created_at":1.0,"updated_at":2.0}"#;
        let record: TaskRecord = serde_json::from_str(text).unwrap();
        assert_eq!(record.status, TaskStatus::Pending);
        assert_eq!(record.description, "");
        assert!(record.blocks.is_empty());
        assert!(record.metadata.is_empty());
    }
}
