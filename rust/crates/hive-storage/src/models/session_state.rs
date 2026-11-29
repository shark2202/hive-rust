//! Session state, progress, result and metrics models.
//!
//! Trace: DATA-03. Parity: `framework/schemas/session_state.py`. Pydantic
//! `extra="allow"` maps to the flattened `extra` object and the three computed
//! fields (`duration_ms`, `is_resumable`, `is_resumable_from_checkpoint`) are
//! emitted on serialization, exactly as `model_dump_json(indent=2)` does.

use indexmap::IndexMap;
use serde::de::Error as _;
use serde::ser::Error as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Value};

use crate::timestamp::Timestamp;

/// Status of a session execution.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum SessionStatus {
    /// Currently executing.
    #[default]
    Active,
    /// Waiting for resume (client input, pause node).
    Paused,
    /// Finished successfully.
    Completed,
    /// Finished with an error.
    Failed,
    /// User/system cancelled.
    Cancelled,
}

impl SessionStatus {
    /// Lowercase wire value.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Paused => "paused",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }
}

/// Timestamps tracking the session lifecycle.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionTimestamps {
    /// ISO-8601 start time.
    pub started_at: Timestamp,
    /// ISO-8601 time of the last state write.
    pub updated_at: Timestamp,
    /// ISO-8601 completion time.
    #[serde(default)]
    pub completed_at: Option<Timestamp>,
    /// ISO-8601 pause time.
    #[serde(default)]
    pub paused_at_time: Option<Timestamp>,
    /// Unknown upstream fields (Pydantic `extra="allow"`).
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl SessionTimestamps {
    /// Build timestamps with the two required fields.
    pub fn new(started_at: impl Into<Timestamp>, updated_at: impl Into<Timestamp>) -> Self {
        Self {
            started_at: started_at.into(),
            updated_at: updated_at.into(),
            completed_at: None,
            paused_at_time: None,
            extra: Map::new(),
        }
    }
}

/// Execution progress tracking.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SessionProgress {
    /// Node currently executing.
    #[serde(default)]
    pub current_node: Option<String>,
    /// Node ID where paused.
    #[serde(default)]
    pub paused_at: Option<String>,
    /// Node ID to resume from.
    #[serde(default)]
    pub resume_from: Option<String>,
    /// Steps executed so far.
    #[serde(default)]
    pub steps_executed: i64,
    /// Tokens consumed.
    #[serde(default)]
    pub total_tokens: i64,
    /// Latency in milliseconds.
    #[serde(default)]
    pub total_latency_ms: i64,
    /// Node IDs traversed.
    #[serde(default)]
    pub path: Vec<String>,
    /// Total retries.
    #[serde(default)]
    pub total_retries: i64,
    /// Nodes that failed.
    #[serde(default)]
    pub nodes_with_failures: Vec<String>,
    /// Retry counts by node.
    #[serde(default)]
    pub retry_details: IndexMap<String, i64>,
    /// Whether partial failures occurred.
    #[serde(default)]
    pub had_partial_failures: bool,
    /// `"clean"`, `"degraded"` or `"failed"`.
    #[serde(default = "default_execution_quality")]
    pub execution_quality: String,
    /// Visit counts by node.
    #[serde(default)]
    pub node_visit_counts: IndexMap<String, i64>,
    /// Unknown upstream fields.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

fn default_execution_quality() -> String {
    "clean".to_string()
}

impl Default for SessionProgress {
    fn default() -> Self {
        Self {
            current_node: None,
            paused_at: None,
            resume_from: None,
            steps_executed: 0,
            total_tokens: 0,
            total_latency_ms: 0,
            path: Vec::new(),
            total_retries: 0,
            nodes_with_failures: Vec::new(),
            retry_details: IndexMap::new(),
            had_partial_failures: false,
            execution_quality: default_execution_quality(),
            node_visit_counts: IndexMap::new(),
            extra: Map::new(),
        }
    }
}

/// Final result of session execution.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
pub struct SessionResult {
    /// `None` while still running.
    #[serde(default)]
    pub success: Option<bool>,
    /// Error message.
    #[serde(default)]
    pub error: Option<String>,
    /// Output payload.
    #[serde(default)]
    pub output: Map<String, Value>,
    /// Unknown upstream fields.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// Execution metrics (from `Run.metrics`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
pub struct SessionMetrics {
    /// Decisions made.
    #[serde(default)]
    pub decision_count: i64,
    /// Problems recorded.
    #[serde(default)]
    pub problem_count: i64,
    /// Input tokens.
    #[serde(default)]
    pub total_input_tokens: i64,
    /// Output tokens.
    #[serde(default)]
    pub total_output_tokens: i64,
    /// Nodes executed.
    #[serde(default)]
    pub nodes_executed: Vec<String>,
    /// Edges traversed.
    #[serde(default)]
    pub edges_traversed: Vec<String>,
    /// Unknown upstream fields.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

const SESSION_STATE_KNOWN: &[&str] = &[
    "schema_version",
    "session_id",
    "stream_id",
    "correlation_id",
    "status",
    "goal_id",
    "agent_id",
    "entry_point",
    "timestamps",
    "progress",
    "result",
    "data_buffer",
    "memory",
    "metrics",
    "problems",
    "decisions",
    "input_data",
    "current_run_id",
    "pid",
    "isolation_level",
    "checkpoint_enabled",
    "latest_checkpoint_id",
    "active_triggers",
    "trigger_tasks",
    "worker_configured",
];

const SESSION_STATE_COMPUTED: &[&str] = &[
    "duration_ms",
    "is_resumable",
    "is_resumable_from_checkpoint",
];

/// Complete state for a session execution — the single source of truth for
/// status and resumability.
#[derive(Clone, Debug, PartialEq)]
pub struct SessionState {
    /// Schema version (`"1.1"`).
    pub schema_version: String,
    /// Session ID.
    pub session_id: String,
    /// Execution stream that created the session.
    pub stream_id: String,
    /// Correlation ID for related executions.
    pub correlation_id: String,
    /// Execution status.
    pub status: SessionStatus,
    /// Goal ID.
    pub goal_id: String,
    /// Agent ID.
    pub agent_id: String,
    /// Entry point node.
    pub entry_point: String,
    /// Lifecycle timestamps.
    pub timestamps: SessionTimestamps,
    /// Progress.
    pub progress: SessionProgress,
    /// Final result.
    pub result: SessionResult,
    /// Data buffer (legacy `memory` alias on input).
    pub data_buffer: Map<String, Value>,
    /// Metrics.
    pub metrics: SessionMetrics,
    /// Problems.
    pub problems: Vec<Map<String, Value>>,
    /// Decisions.
    pub decisions: Vec<Map<String, Value>>,
    /// Input data.
    pub input_data: Map<String, Value>,
    /// Current run ID.
    pub current_run_id: Option<String>,
    /// Owning process ID for stale-session detection.
    pub pid: Option<i64>,
    /// Isolation level.
    pub isolation_level: String,
    /// Whether checkpointing is enabled.
    pub checkpoint_enabled: bool,
    /// Latest checkpoint ID.
    pub latest_checkpoint_id: Option<String>,
    /// Active trigger IDs.
    pub active_triggers: Vec<String>,
    /// Per-trigger task strings.
    pub trigger_tasks: IndexMap<String, String>,
    /// Whether a worker has been configured.
    pub worker_configured: bool,
    /// Unknown upstream fields.
    pub extra: Map<String, Value>,
}

impl SessionState {
    /// Construct the default state for a new session.
    pub fn new(session_id: impl Into<String>, goal_id: impl Into<String>, now: Timestamp) -> Self {
        Self {
            schema_version: "1.1".to_string(),
            session_id: session_id.into(),
            stream_id: String::new(),
            correlation_id: String::new(),
            status: SessionStatus::Active,
            goal_id: goal_id.into(),
            agent_id: String::new(),
            entry_point: "start".to_string(),
            timestamps: SessionTimestamps::new(now.clone(), now),
            progress: SessionProgress::default(),
            result: SessionResult::default(),
            data_buffer: Map::new(),
            metrics: SessionMetrics::default(),
            problems: Vec::new(),
            decisions: Vec::new(),
            input_data: Map::new(),
            current_run_id: None,
            pid: None,
            isolation_level: "shared".to_string(),
            checkpoint_enabled: false,
            latest_checkpoint_id: None,
            active_triggers: Vec::new(),
            trigger_tasks: IndexMap::new(),
            worker_configured: false,
            extra: Map::new(),
        }
    }

    /// Backward-compatible alias for `data_buffer`.
    pub fn memory(&self) -> &Map<String, Value> {
        &self.data_buffer
    }

    /// Backward-compatible alias for `data_buffer`.
    pub fn set_memory(&mut self, value: Map<String, Value>) {
        self.data_buffer = value;
    }

    /// Duration in milliseconds (0 without `completed_at`).
    pub fn duration_ms(&self) -> i64 {
        let Some(completed) = self.timestamps.completed_at.as_ref() else {
            return 0;
        };
        let (Some(started), Some(completed)) = (
            self.timestamps.started_at.to_naive_local(),
            completed.to_naive_local(),
        ) else {
            return 0;
        };
        completed.signed_duration_since(started).num_milliseconds()
    }

    /// Whether the session can be resumed from a checkpoint.
    pub fn is_resumable_from_checkpoint(&self) -> bool {
        self.checkpoint_enabled && self.latest_checkpoint_id.is_some()
    }

    /// Whether the session can be resumed.
    pub fn is_resumable(&self) -> bool {
        self.is_resumable_from_checkpoint()
    }

    /// State dictionary consumed by `GraphExecutor.execute()`.
    pub fn to_session_state_dict(&self) -> Map<String, Value> {
        let resume_from = self
            .progress
            .resume_from
            .clone()
            .or_else(|| self.progress.paused_at.clone())
            .or_else(|| self.progress.path.last().cloned());
        let mut out = Map::new();
        out.insert(
            "paused_at".to_string(),
            resume_from
                .as_ref()
                .map(|value| Value::String(value.clone()))
                .unwrap_or(Value::Null),
        );
        out.insert(
            "resume_from".to_string(),
            resume_from.map(Value::String).unwrap_or(Value::Null),
        );
        out.insert(
            "data_buffer".to_string(),
            Value::Object(self.data_buffer.clone()),
        );
        out.insert(
            "execution_path".to_string(),
            Value::Array(
                self.progress
                    .path
                    .iter()
                    .cloned()
                    .map(Value::String)
                    .collect(),
            ),
        );
        out.insert(
            "node_visit_counts".to_string(),
            serde_json::to_value(&self.progress.node_visit_counts)
                .unwrap_or(Value::Object(Map::new())),
        );
        out
    }
}

#[derive(Serialize)]
struct SessionStateWire<'a> {
    schema_version: &'a str,
    session_id: &'a str,
    stream_id: &'a str,
    correlation_id: &'a str,
    status: SessionStatus,
    goal_id: &'a str,
    agent_id: &'a str,
    entry_point: &'a str,
    timestamps: &'a SessionTimestamps,
    progress: &'a SessionProgress,
    result: &'a SessionResult,
    data_buffer: &'a Map<String, Value>,
    metrics: &'a SessionMetrics,
    problems: &'a [Map<String, Value>],
    decisions: &'a [Map<String, Value>],
    input_data: &'a Map<String, Value>,
    current_run_id: &'a Option<String>,
    pid: Option<i64>,
    isolation_level: &'a str,
    checkpoint_enabled: bool,
    latest_checkpoint_id: &'a Option<String>,
    active_triggers: &'a [String],
    trigger_tasks: &'a IndexMap<String, String>,
    worker_configured: bool,
}

impl Serialize for SessionState {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let wire = SessionStateWire {
            schema_version: &self.schema_version,
            session_id: &self.session_id,
            stream_id: &self.stream_id,
            correlation_id: &self.correlation_id,
            status: self.status,
            goal_id: &self.goal_id,
            agent_id: &self.agent_id,
            entry_point: &self.entry_point,
            timestamps: &self.timestamps,
            progress: &self.progress,
            result: &self.result,
            data_buffer: &self.data_buffer,
            metrics: &self.metrics,
            problems: &self.problems,
            decisions: &self.decisions,
            input_data: &self.input_data,
            current_run_id: &self.current_run_id,
            pid: self.pid,
            isolation_level: &self.isolation_level,
            checkpoint_enabled: self.checkpoint_enabled,
            latest_checkpoint_id: &self.latest_checkpoint_id,
            active_triggers: &self.active_triggers,
            trigger_tasks: &self.trigger_tasks,
            worker_configured: self.worker_configured,
        };
        let mut map = match serde_json::to_value(&wire).map_err(S::Error::custom)? {
            Value::Object(map) => map,
            _ => return Err(S::Error::custom("session state is not an object")),
        };
        for (key, value) in &self.extra {
            if !SESSION_STATE_COMPUTED.contains(&key.as_str()) {
                map.insert(key.clone(), value.clone());
            }
        }
        map.insert("duration_ms".to_string(), Value::from(self.duration_ms()));
        map.insert("is_resumable".to_string(), Value::from(self.is_resumable()));
        map.insert(
            "is_resumable_from_checkpoint".to_string(),
            Value::from(self.is_resumable_from_checkpoint()),
        );
        map.serialize(serializer)
    }
}

#[derive(Deserialize)]
struct SessionStateDe {
    #[serde(default = "default_schema_version")]
    schema_version: String,
    session_id: String,
    #[serde(default)]
    stream_id: String,
    #[serde(default)]
    correlation_id: String,
    #[serde(default)]
    status: SessionStatus,
    goal_id: String,
    #[serde(default)]
    agent_id: String,
    #[serde(default = "default_entry_point")]
    entry_point: String,
    timestamps: SessionTimestamps,
    #[serde(default)]
    progress: SessionProgress,
    #[serde(default)]
    result: SessionResult,
    #[serde(default, alias = "memory")]
    data_buffer: Map<String, Value>,
    #[serde(default)]
    metrics: SessionMetrics,
    #[serde(default)]
    problems: Vec<Map<String, Value>>,
    #[serde(default)]
    decisions: Vec<Map<String, Value>>,
    #[serde(default)]
    input_data: Map<String, Value>,
    #[serde(default)]
    current_run_id: Option<String>,
    #[serde(default)]
    pid: Option<i64>,
    #[serde(default = "default_isolation_level")]
    isolation_level: String,
    #[serde(default)]
    checkpoint_enabled: bool,
    #[serde(default)]
    latest_checkpoint_id: Option<String>,
    #[serde(default)]
    active_triggers: Vec<String>,
    #[serde(default)]
    trigger_tasks: IndexMap<String, String>,
    #[serde(default)]
    worker_configured: bool,
}

fn default_schema_version() -> String {
    "1.1".to_string()
}

fn default_entry_point() -> String {
    "start".to_string()
}

fn default_isolation_level() -> String {
    "shared".to_string()
}

impl<'de> Deserialize<'de> for SessionState {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(deserializer)?;
        let Value::Object(mut map) = value else {
            return Err(D::Error::custom("session state must be an object"));
        };
        for key in SESSION_STATE_COMPUTED {
            map.remove(*key);
        }
        let mut extra = Map::new();
        for key in map.keys().cloned().collect::<Vec<_>>() {
            if !SESSION_STATE_KNOWN.contains(&key.as_str())
                && let Some(value) = map.remove(&key)
            {
                extra.insert(key, value);
            }
        }
        let wire: SessionStateDe =
            serde_json::from_value(Value::Object(map)).map_err(D::Error::custom)?;
        Ok(Self {
            schema_version: wire.schema_version,
            session_id: wire.session_id,
            stream_id: wire.stream_id,
            correlation_id: wire.correlation_id,
            status: wire.status,
            goal_id: wire.goal_id,
            agent_id: wire.agent_id,
            entry_point: wire.entry_point,
            timestamps: wire.timestamps,
            progress: wire.progress,
            result: wire.result,
            data_buffer: wire.data_buffer,
            metrics: wire.metrics,
            problems: wire.problems,
            decisions: wire.decisions,
            input_data: wire.input_data,
            current_run_id: wire.current_run_id,
            pid: wire.pid,
            isolation_level: wire.isolation_level,
            checkpoint_enabled: wire.checkpoint_enabled,
            latest_checkpoint_id: wire.latest_checkpoint_id,
            active_triggers: wire.active_triggers,
            trigger_tasks: wire.trigger_tasks,
            worker_configured: wire.worker_configured,
            extra,
        })
    }
}

#[cfg(test)]
mod tests {
    // Parity: framework/schemas/session_state.py (model_dump_json shape)
    use super::*;
    use serde_json::json;

    fn sample() -> SessionState {
        SessionState::new(
            "session_x",
            "goal",
            Timestamp::new("2026-01-01T00:00:00.000000"),
        )
    }

    #[test]
    fn serialization_includes_computed_fields_in_pydantic_order() {
        let text = String::from_utf8(crate::jsonfmt::to_pydantic_json(&sample()).unwrap()).unwrap();
        let expected = "{\n  \"schema_version\": \"1.1\",\n  \"session_id\": \"session_x\",\n  \"stream_id\": \"\",\n  \"correlation_id\": \"\",\n  \"status\": \"active\",\n  \"goal_id\": \"goal\",\n  \"agent_id\": \"\",\n  \"entry_point\": \"start\",\n  \"timestamps\": {\n    \"started_at\": \"2026-01-01T00:00:00.000000\",\n    \"updated_at\": \"2026-01-01T00:00:00.000000\",\n    \"completed_at\": null,\n    \"paused_at_time\": null\n  },\n  \"progress\": {\n    \"current_node\": null,\n    \"paused_at\": null,\n    \"resume_from\": null,\n    \"steps_executed\": 0,\n    \"total_tokens\": 0,\n    \"total_latency_ms\": 0,\n    \"path\": [],\n    \"total_retries\": 0,\n    \"nodes_with_failures\": [],\n    \"retry_details\": {},\n    \"had_partial_failures\": false,\n    \"execution_quality\": \"clean\",\n    \"node_visit_counts\": {}\n  },\n  \"result\": {\n    \"success\": null,\n    \"error\": null,\n    \"output\": {}\n  },\n  \"data_buffer\": {},\n  \"metrics\": {\n    \"decision_count\": 0,\n    \"problem_count\": 0,\n    \"total_input_tokens\": 0,\n    \"total_output_tokens\": 0,\n    \"nodes_executed\": [],\n    \"edges_traversed\": []\n  },\n  \"problems\": [],\n  \"decisions\": [],\n  \"input_data\": {},\n  \"current_run_id\": null,\n  \"pid\": null,\n  \"isolation_level\": \"shared\",\n  \"checkpoint_enabled\": false,\n  \"latest_checkpoint_id\": null,\n  \"active_triggers\": [],\n  \"trigger_tasks\": {},\n  \"worker_configured\": false,\n  \"duration_ms\": 0,\n  \"is_resumable\": false,\n  \"is_resumable_from_checkpoint\": false\n}";
        assert_eq!(text, expected);
    }

    #[test]
    fn memory_alias_is_accepted_and_not_treated_as_extra() {
        let payload = json!({
            "session_id": "s",
            "goal_id": "g",
            "timestamps": {"started_at": "a", "updated_at": "b"},
            "memory": {"k": 1}
        });
        let state: SessionState = serde_json::from_value(payload).unwrap();
        assert_eq!(state.data_buffer.get("k"), Some(&json!(1)));
        assert!(state.extra.is_empty());
    }

    #[test]
    fn computed_fields_are_stripped_from_extra() {
        let payload = json!({
            "session_id": "s",
            "goal_id": "g",
            "timestamps": {"started_at": "a", "updated_at": "b"},
            "duration_ms": 50,
            "custom": true
        });
        let state: SessionState = serde_json::from_value(payload).unwrap();
        assert_eq!(state.extra.get("custom"), Some(&json!(true)));
        assert!(!state.extra.contains_key("duration_ms"));
    }

    #[test]
    fn duration_and_resumability_follow_upstream_rules() {
        let mut state = sample();
        assert_eq!(state.duration_ms(), 0);
        state.timestamps.completed_at = Some(Timestamp::new("2026-01-01T00:00:01.500000"));
        assert_eq!(state.duration_ms(), 1500);
        assert!(!state.is_resumable());
        state.checkpoint_enabled = true;
        state.latest_checkpoint_id = Some("cp".to_string());
        assert!(state.is_resumable_from_checkpoint());
        assert!(state.is_resumable());
    }

    #[test]
    fn required_fields_are_enforced() {
        let missing = json!({"goal_id": "g", "timestamps": {"started_at": "a", "updated_at": "b"}});
        assert!(serde_json::from_value::<SessionState>(missing).is_err());
        let missing_timestamps = json!({"session_id": "s", "goal_id": "g"});
        assert!(serde_json::from_value::<SessionState>(missing_timestamps).is_err());
    }

    #[test]
    fn roundtrip_preserves_state() {
        let mut state = sample();
        state.status = SessionStatus::Paused;
        state.progress.path = vec!["a".to_string(), "b".to_string()];
        state.progress.retry_details.insert("a".to_string(), 2);
        state
            .trigger_tasks
            .insert("t".to_string(), "do".to_string());
        state.extra.insert("custom".to_string(), json!([1, 2]));
        let text = serde_json::to_string(&state).unwrap();
        let back: SessionState = serde_json::from_str(&text).unwrap();
        assert_eq!(back, state);
    }
}
