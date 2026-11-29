//! Session state schema — unified state for session execution.
//!
//! Trace: DATA-02. Upstream: `framework/schemas/session_state.py`; reference:
//! go_hive/go-hive/internal/schemas/session_state.go.

use indexmap::IndexMap;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Value, json};

use crate::error::SchemaError;
use crate::run::{Run, RunStatus};
use crate::timestamp::{Timestamp, parse_iso};
use crate::util::value_of;

/// Status of a session execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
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

fn default_schema_version() -> String {
    "1.1".to_string()
}

fn default_entry_point() -> String {
    "start".to_string()
}

fn default_isolation_level() -> String {
    "shared".to_string()
}

fn default_execution_quality() -> String {
    "clean".to_string()
}

/// Timestamps tracking session lifecycle.
///
/// These are `str` upstream (ISO 8601), not `datetime`, so an arbitrary string
/// round-trips unchanged; [`SessionState::duration_ms`] parses them on demand.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionTimestamps {
    /// ISO 8601 format (required).
    pub started_at: String,
    /// ISO 8601 format, updated on every state write (required).
    pub updated_at: String,
    #[serde(default)]
    pub completed_at: Option<String>,
    #[serde(default)]
    pub paused_at_time: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// Execution progress tracking.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionProgress {
    pub current_node: Option<String>,
    pub paused_at: Option<String>,
    pub resume_from: Option<String>,
    pub steps_executed: i64,
    pub total_tokens: i64,
    pub total_latency_ms: i64,
    pub path: Vec<String>,
    pub total_retries: i64,
    pub nodes_with_failures: Vec<String>,
    pub retry_details: IndexMap<String, i64>,
    pub had_partial_failures: bool,
    pub execution_quality: String,
    pub node_visit_counts: IndexMap<String, i64>,
    pub extra: Map<String, Value>,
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

impl Serialize for SessionProgress {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct Plain<'a> {
            current_node: &'a Option<String>,
            paused_at: &'a Option<String>,
            resume_from: &'a Option<String>,
            steps_executed: i64,
            total_tokens: i64,
            total_latency_ms: i64,
            path: &'a Vec<String>,
            total_retries: i64,
            nodes_with_failures: &'a Vec<String>,
            retry_details: &'a IndexMap<String, i64>,
            had_partial_failures: bool,
            execution_quality: &'a str,
            node_visit_counts: &'a IndexMap<String, i64>,
            #[serde(flatten)]
            extra: &'a Map<String, Value>,
        }
        Plain {
            current_node: &self.current_node,
            paused_at: &self.paused_at,
            resume_from: &self.resume_from,
            steps_executed: self.steps_executed,
            total_tokens: self.total_tokens,
            total_latency_ms: self.total_latency_ms,
            path: &self.path,
            total_retries: self.total_retries,
            nodes_with_failures: &self.nodes_with_failures,
            retry_details: &self.retry_details,
            had_partial_failures: self.had_partial_failures,
            execution_quality: &self.execution_quality,
            node_visit_counts: &self.node_visit_counts,
            extra: &self.extra,
        }
        .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for SessionProgress {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Wire {
            #[serde(default)]
            current_node: Option<String>,
            #[serde(default)]
            paused_at: Option<String>,
            #[serde(default)]
            resume_from: Option<String>,
            #[serde(default)]
            steps_executed: i64,
            #[serde(default)]
            total_tokens: i64,
            #[serde(default)]
            total_latency_ms: i64,
            #[serde(default)]
            path: Vec<String>,
            #[serde(default)]
            total_retries: i64,
            #[serde(default)]
            nodes_with_failures: Vec<String>,
            #[serde(default)]
            retry_details: IndexMap<String, i64>,
            #[serde(default)]
            had_partial_failures: bool,
            #[serde(default = "default_execution_quality")]
            execution_quality: String,
            #[serde(default)]
            node_visit_counts: IndexMap<String, i64>,
            #[serde(flatten)]
            extra: Map<String, Value>,
        }
        let wire = Wire::deserialize(deserializer)?;
        Ok(Self {
            current_node: wire.current_node,
            paused_at: wire.paused_at,
            resume_from: wire.resume_from,
            steps_executed: wire.steps_executed,
            total_tokens: wire.total_tokens,
            total_latency_ms: wire.total_latency_ms,
            path: wire.path,
            total_retries: wire.total_retries,
            nodes_with_failures: wire.nodes_with_failures,
            retry_details: wire.retry_details,
            had_partial_failures: wire.had_partial_failures,
            execution_quality: wire.execution_quality,
            node_visit_counts: wire.node_visit_counts,
            extra: wire.extra,
        })
    }
}

/// Final result of session execution.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct SessionResult {
    /// `None` if still running.
    #[serde(default)]
    pub success: Option<bool>,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub output: Map<String, Value>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// Execution metrics (from `Run.metrics`).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct SessionMetrics {
    #[serde(default)]
    pub decision_count: i64,
    #[serde(default)]
    pub problem_count: i64,
    #[serde(default)]
    pub total_input_tokens: i64,
    #[serde(default)]
    pub total_output_tokens: i64,
    #[serde(default)]
    pub nodes_executed: Vec<String>,
    #[serde(default)]
    pub edges_traversed: Vec<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// Complete state for a session execution.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionState {
    /// Schema version for forward/backward compatibility (default "1.1").
    pub schema_version: String,
    /// Format: `session_YYYYMMDD_HHMMSS_{uuid_8char}` (required).
    pub session_id: String,
    pub stream_id: String,
    pub correlation_id: String,
    pub status: SessionStatus,
    pub goal_id: String,
    pub agent_id: String,
    pub entry_point: String,
    pub timestamps: SessionTimestamps,
    pub progress: SessionProgress,
    pub result: SessionResult,
    /// Data buffer; accepts the legacy alias `memory` on input.
    pub data_buffer: Map<String, Value>,
    pub metrics: SessionMetrics,
    pub problems: Vec<Map<String, Value>>,
    pub decisions: Vec<Map<String, Value>>,
    pub input_data: Map<String, Value>,
    pub current_run_id: Option<String>,
    /// PID of the owning process (cross-process stale-session detection).
    pub pid: Option<i64>,
    pub isolation_level: String,
    pub checkpoint_enabled: bool,
    pub latest_checkpoint_id: Option<String>,
    pub active_triggers: Vec<String>,
    /// Per-trigger task strings, keyed by trigger ID.
    pub trigger_tasks: IndexMap<String, String>,
    pub worker_configured: bool,
    pub extra: Map<String, Value>,
}

impl SessionState {
    /// Backward-compatible alias for legacy callers.
    #[must_use]
    pub fn memory(&self) -> &Map<String, Value> {
        &self.data_buffer
    }

    /// Backward-compatible alias setter.
    pub fn set_memory(&mut self, value: Map<String, Value>) {
        self.data_buffer = value;
    }

    /// Duration of the session in milliseconds (computed field).
    #[must_use]
    pub fn duration_ms(&self) -> i64 {
        let Some(completed_text) = self
            .timestamps
            .completed_at
            .as_deref()
            .filter(|text| !text.is_empty())
        else {
            return 0;
        };
        let Ok(started) = parse_iso(&self.timestamps.started_at) else {
            return 0;
        };
        let Ok(completed) = parse_iso(completed_text) else {
            return 0;
        };
        completed.duration_ms_since(&started)
    }

    /// Can this session be resumed from a checkpoint? (computed field)
    #[must_use]
    pub fn is_resumable_from_checkpoint(&self) -> bool {
        self.checkpoint_enabled && self.latest_checkpoint_id.is_some()
    }

    /// Can this session be resumed? (computed field)
    ///
    /// State-based resume is deprecated; only checkpoints make a session
    /// resumable.
    #[must_use]
    pub fn is_resumable(&self) -> bool {
        self.is_resumable_from_checkpoint()
    }

    /// Enforce the reference port's required-field checks.
    ///
    /// Pydantic already enforces presence/types on deserialize; these
    /// non-empty checks mirror the reference Go port's `Validate`.
    pub fn validate(&self) -> Result<(), SchemaError> {
        if self.session_id.is_empty() {
            return Err(SchemaError::MissingField {
                kind: "session state",
                field: "session_id",
            });
        }
        if self.goal_id.is_empty() {
            return Err(SchemaError::MissingField {
                kind: "session state",
                field: "goal_id",
            });
        }
        if self.timestamps.started_at.is_empty() {
            return Err(SchemaError::MissingField {
                kind: "session state",
                field: "timestamps.started_at",
            });
        }
        if self.timestamps.updated_at.is_empty() {
            return Err(SchemaError::MissingField {
                kind: "session state",
                field: "timestamps.updated_at",
            });
        }
        Ok(())
    }

    /// Convert to the `session_state` dict consumed by `GraphExecutor.execute`.
    #[must_use]
    pub fn to_session_state_dict(&self) -> Map<String, Value> {
        let resume_from = self
            .progress
            .resume_from
            .clone()
            .or_else(|| self.progress.paused_at.clone())
            .or_else(|| self.progress.path.last().cloned());
        let resume_value = resume_from.map_or(Value::Null, Value::String);
        let node_visit_counts: Map<String, Value> = self
            .progress
            .node_visit_counts
            .iter()
            .map(|(key, value)| (key.clone(), json!(value)))
            .collect();
        let mut map = Map::new();
        map.insert("paused_at".to_string(), resume_value.clone());
        map.insert("resume_from".to_string(), resume_value);
        map.insert(
            "data_buffer".to_string(),
            Value::Object(self.data_buffer.clone()),
        );
        map.insert(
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
        map.insert(
            "node_visit_counts".to_string(),
            Value::Object(node_visit_counts),
        );
        map
    }

    /// Create a `SessionState` from an orchestrator `ExecutionResult`.
    #[allow(clippy::too_many_arguments)]
    #[must_use]
    pub fn from_execution_result(
        session_id: &str,
        goal_id: &str,
        result: &ExecutionResult,
        stream_id: &str,
        correlation_id: &str,
        started_at: &str,
        input_data: Option<Map<String, Value>>,
        agent_id: &str,
        entry_point: &str,
    ) -> Self {
        let now = Timestamp::now();
        let now_iso = now.to_iso_string();
        let paused = result
            .paused_at
            .as_deref()
            .is_some_and(|text| !text.is_empty());
        let status = if paused {
            SessionStatus::Paused
        } else if result.success {
            SessionStatus::Completed
        } else {
            SessionStatus::Failed
        };
        let started_iso = if started_at.is_empty() {
            now_iso.clone()
        } else {
            started_at.to_string()
        };
        let timestamps = SessionTimestamps {
            started_at: started_iso,
            updated_at: now_iso.clone(),
            completed_at: if paused { None } else { Some(now_iso.clone()) },
            paused_at_time: if paused { Some(now_iso) } else { None },
            extra: Map::new(),
        };
        let current_node = result
            .paused_at
            .clone()
            .or_else(|| result.path.last().cloned());
        let resume_from = result
            .session_state
            .as_ref()
            .and_then(|state| state.get("resume_from"))
            .and_then(Value::as_str)
            .map(ToString::to_string);
        let data_buffer = result
            .session_state
            .as_ref()
            .and_then(|state| state.get("data_buffer").or_else(|| state.get("memory")))
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        let entry_point = if entry_point.is_empty() {
            default_entry_point()
        } else {
            entry_point.to_string()
        };
        Self {
            schema_version: default_schema_version(),
            session_id: session_id.to_string(),
            stream_id: stream_id.to_string(),
            correlation_id: correlation_id.to_string(),
            status,
            goal_id: goal_id.to_string(),
            agent_id: agent_id.to_string(),
            entry_point,
            timestamps,
            progress: SessionProgress {
                current_node,
                paused_at: result.paused_at.clone(),
                resume_from,
                steps_executed: result.steps_executed,
                total_tokens: result.total_tokens,
                total_latency_ms: result.total_latency_ms,
                path: result.path.clone(),
                total_retries: result.total_retries,
                nodes_with_failures: result.nodes_with_failures.clone(),
                retry_details: result.retry_details.clone(),
                had_partial_failures: result.had_partial_failures,
                execution_quality: if result.execution_quality.is_empty() {
                    default_execution_quality()
                } else {
                    result.execution_quality.clone()
                },
                node_visit_counts: result.node_visit_counts.clone(),
                extra: Map::new(),
            },
            result: SessionResult {
                success: Some(result.success),
                error: result.error.clone(),
                output: result.output.clone(),
                extra: Map::new(),
            },
            data_buffer,
            metrics: SessionMetrics::default(),
            problems: Vec::new(),
            decisions: Vec::new(),
            input_data: input_data.unwrap_or_default(),
            current_run_id: None,
            pid: None,
            isolation_level: default_isolation_level(),
            checkpoint_enabled: false,
            latest_checkpoint_id: None,
            active_triggers: Vec::new(),
            trigger_tasks: IndexMap::new(),
            worker_configured: false,
            extra: Map::new(),
        }
    }

    /// Create a `SessionState` from a legacy `Run` object.
    #[must_use]
    pub fn from_legacy_run(run: &Run, session_id: &str, stream_id: &str) -> Self {
        let now_iso = Timestamp::now().to_iso_string();
        let status = match run.status {
            RunStatus::Running => SessionStatus::Active,
            RunStatus::Completed => SessionStatus::Completed,
            RunStatus::Failed => SessionStatus::Failed,
            RunStatus::Cancelled => SessionStatus::Cancelled,
            RunStatus::Stuck => SessionStatus::Failed,
        };
        let decisions = run.decisions.iter().filter_map(to_object).collect();
        let problems = run.problems.iter().filter_map(to_object).collect();
        Self {
            schema_version: "1.0".to_string(),
            session_id: session_id.to_string(),
            stream_id: stream_id.to_string(),
            correlation_id: String::new(),
            status,
            goal_id: run.goal_id.clone(),
            agent_id: String::new(),
            entry_point: default_entry_point(),
            timestamps: SessionTimestamps {
                started_at: run.started_at.to_iso_string(),
                updated_at: now_iso,
                completed_at: run.completed_at.map(|completed| completed.to_iso_string()),
                paused_at_time: None,
                extra: Map::new(),
            },
            progress: SessionProgress::default(),
            result: SessionResult {
                success: Some(run.status == RunStatus::Completed),
                error: None,
                output: run.output_data.clone(),
                extra: Map::new(),
            },
            data_buffer: Map::new(),
            metrics: SessionMetrics {
                decision_count: run.metrics.total_decisions,
                problem_count: run.problems.len() as i64,
                total_input_tokens: run.metrics.total_tokens,
                total_output_tokens: 0,
                nodes_executed: run.metrics.nodes_executed.clone(),
                edges_traversed: run.metrics.edges_traversed.clone(),
                extra: Map::new(),
            },
            problems,
            decisions,
            input_data: run.input_data.clone(),
            current_run_id: None,
            pid: None,
            isolation_level: default_isolation_level(),
            checkpoint_enabled: false,
            latest_checkpoint_id: None,
            active_triggers: Vec::new(),
            trigger_tasks: IndexMap::new(),
            worker_configured: false,
            extra: Map::new(),
        }
    }
}

fn to_object<T: Serialize>(value: &T) -> Option<Map<String, Value>> {
    match serde_json::to_value(value).ok()? {
        Value::Object(map) => Some(map),
        _ => None,
    }
}

impl Serialize for SessionState {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = Map::new();
        map.insert(
            "schema_version".to_string(),
            Value::String(self.schema_version.clone()),
        );
        map.insert(
            "session_id".to_string(),
            Value::String(self.session_id.clone()),
        );
        map.insert(
            "stream_id".to_string(),
            Value::String(self.stream_id.clone()),
        );
        map.insert(
            "correlation_id".to_string(),
            Value::String(self.correlation_id.clone()),
        );
        map.insert("status".to_string(), value_of(&self.status)?);
        map.insert("goal_id".to_string(), Value::String(self.goal_id.clone()));
        map.insert("agent_id".to_string(), Value::String(self.agent_id.clone()));
        map.insert(
            "entry_point".to_string(),
            Value::String(self.entry_point.clone()),
        );
        map.insert("timestamps".to_string(), value_of(&self.timestamps)?);
        map.insert("progress".to_string(), value_of(&self.progress)?);
        map.insert("result".to_string(), value_of(&self.result)?);
        map.insert(
            "data_buffer".to_string(),
            Value::Object(self.data_buffer.clone()),
        );
        map.insert("metrics".to_string(), value_of(&self.metrics)?);
        map.insert(
            "problems".to_string(),
            Value::Array(self.problems.iter().cloned().map(Value::Object).collect()),
        );
        map.insert(
            "decisions".to_string(),
            Value::Array(self.decisions.iter().cloned().map(Value::Object).collect()),
        );
        map.insert(
            "input_data".to_string(),
            Value::Object(self.input_data.clone()),
        );
        map.insert(
            "current_run_id".to_string(),
            value_of(&self.current_run_id)?,
        );
        map.insert("pid".to_string(), value_of(&self.pid)?);
        map.insert(
            "isolation_level".to_string(),
            Value::String(self.isolation_level.clone()),
        );
        map.insert(
            "checkpoint_enabled".to_string(),
            Value::Bool(self.checkpoint_enabled),
        );
        map.insert(
            "latest_checkpoint_id".to_string(),
            value_of(&self.latest_checkpoint_id)?,
        );
        map.insert(
            "active_triggers".to_string(),
            value_of(&self.active_triggers)?,
        );
        map.insert("trigger_tasks".to_string(), value_of(&self.trigger_tasks)?);
        map.insert(
            "worker_configured".to_string(),
            Value::Bool(self.worker_configured),
        );
        map.insert("duration_ms".to_string(), json!(self.duration_ms()));
        map.insert("is_resumable".to_string(), Value::Bool(self.is_resumable()));
        map.insert(
            "is_resumable_from_checkpoint".to_string(),
            Value::Bool(self.is_resumable_from_checkpoint()),
        );
        for (key, value) in &self.extra {
            map.entry(key.clone()).or_insert_with(|| value.clone());
        }
        map.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for SessionState {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        // Computed fields and the `memory` alias are accepted but never kept as
        // extras: they are recomputed on output, matching the reference port.
        #[derive(Deserialize)]
        #[allow(dead_code)]
        struct Wire {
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
            #[serde(default)]
            data_buffer: Option<Map<String, Value>>,
            // `memory` is a validation alias upstream. If both keys appear,
            // `data_buffer` wins and `memory` is preserved as an extra.
            #[serde(default)]
            memory: Option<Map<String, Value>>,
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
            #[serde(default)]
            duration_ms: Value,
            #[serde(default)]
            is_resumable: Value,
            #[serde(default)]
            is_resumable_from_checkpoint: Value,
            #[serde(flatten)]
            extra: Map<String, Value>,
        }
        let mut wire = Wire::deserialize(deserializer)?;
        let data_buffer = match (wire.data_buffer.take(), wire.memory.take()) {
            (Some(buffer), Some(memory)) => {
                wire.extra
                    .entry("memory".to_string())
                    .or_insert(Value::Object(memory));
                buffer
            }
            (Some(buffer), None) => buffer,
            (None, Some(memory)) => memory,
            (None, None) => Map::new(),
        };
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
            data_buffer,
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
            extra: wire.extra,
        })
    }
}

/// The orchestrator `ExecutionResult` consumed by
/// [`SessionState::from_execution_result`].
#[derive(Debug, Clone, Default)]
pub struct ExecutionResult {
    pub paused_at: Option<String>,
    pub success: bool,
    pub error: Option<String>,
    pub output: Map<String, Value>,
    pub path: Vec<String>,
    pub steps_executed: i64,
    pub total_tokens: i64,
    pub total_latency_ms: i64,
    pub total_retries: i64,
    pub nodes_with_failures: Vec<String>,
    pub retry_details: IndexMap<String, i64>,
    pub had_partial_failures: bool,
    pub execution_quality: String,
    pub node_visit_counts: IndexMap<String, i64>,
    pub session_state: Option<Map<String, Value>>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decision::{Decision, DecisionOption, DecisionType};
    use crate::run::{Problem, RunMetrics};
    use crate::timestamp::Timestamp;

    fn session_state_json() -> &'static str {
        r#"{
            "schema_version":"1.1","session_id":"session_1","stream_id":"","correlation_id":"",
            "status":"active","goal_id":"goal_1","agent_id":"","entry_point":"start",
            "timestamps":{"started_at":"2026-01-01T00:00:00","updated_at":"2026-01-01T00:00:01"}
        }"#
    }

    // Parity: go_hive/internal/schemas/session_state.go (defaults + NewSessionState)
    #[test]
    fn defaults_applied() {
        let state: SessionState = serde_json::from_str(session_state_json()).unwrap();
        assert_eq!(state.schema_version, "1.1");
        assert_eq!(state.status, SessionStatus::Active);
        assert_eq!(state.isolation_level, "shared");
        assert_eq!(state.progress.execution_quality, "clean");
        assert!(state.data_buffer.is_empty());
        assert!(!state.checkpoint_enabled);
        assert!(state.latest_checkpoint_id.is_none());
        assert!(state.active_triggers.is_empty());
        assert!(state.trigger_tasks.is_empty());
        assert!(!state.worker_configured);
        assert_eq!(state.duration_ms(), 0);
        assert!(!state.is_resumable());
    }

    // Parity: framework/schemas/session_state.py::SessionState (memory alias)
    #[test]
    fn memory_alias_on_input() {
        let input = r#"{
            "session_id":"s","goal_id":"g",
            "timestamps":{"started_at":"2026-01-01T00:00:00","updated_at":"2026-01-01T00:00:00"},
            "memory":{"k":1}
        }"#;
        let state: SessionState = serde_json::from_str(input).unwrap();
        assert_eq!(state.data_buffer["k"], json!(1));
        assert!(!state.extra.contains_key("memory"));
        let encoded = serde_json::to_string(&state).unwrap();
        assert!(encoded.contains(r#""data_buffer":{"k":1}"#), "{encoded}");
        assert!(!encoded.contains(r#""memory""#), "{encoded}");
    }

    // Verifier REG-010: both keys are accepted; data_buffer wins and the
    // legacy `memory` value stays in extras, as pydantic does.
    #[test]
    fn data_buffer_and_memory_together_do_not_duplicate() {
        let input = r#"{
            "session_id":"s","goal_id":"g",
            "timestamps":{"started_at":"2026-01-01T00:00:00","updated_at":"2026-01-01T00:00:00"},
            "data_buffer":{"winner":1},"memory":{"loser":2}
        }"#;
        let state: SessionState = serde_json::from_str(input).unwrap();
        assert_eq!(state.data_buffer["winner"], json!(1));
        assert_eq!(state.extra["memory"]["loser"], json!(2));
    }

    // Parity: go_hive/internal/schemas/session_state.go (data_buffer wins over
    // memory, computed fields recomputed and not kept as extras)
    #[test]
    fn computed_fields_not_extras() {
        let input = r#"{
            "session_id":"s","goal_id":"g",
            "timestamps":{"started_at":"2026-01-01T00:00:00","updated_at":"2026-01-01T00:00:00"},
            "duration_ms":999,"is_resumable":true,"is_resumable_from_checkpoint":true
        }"#;
        let state: SessionState = serde_json::from_str(input).unwrap();
        assert_eq!(state.duration_ms(), 0);
        assert!(!state.is_resumable());
        assert!(!state.extra.contains_key("duration_ms"));
        assert!(!state.extra.contains_key("is_resumable"));
        let encoded = serde_json::to_string(&state).unwrap();
        assert!(encoded.contains(r#""duration_ms":0"#), "{encoded}");
        assert!(encoded.contains(r#""is_resumable":false"#), "{encoded}");
    }

    // Parity: framework/schemas/session_state.py::SessionState.duration_ms
    #[test]
    fn duration_ms_from_iso_strings() {
        let mut state: SessionState = serde_json::from_str(session_state_json()).unwrap();
        assert_eq!(state.duration_ms(), 0);
        state.timestamps.completed_at = Some("2026-01-01T00:00:02.500000".to_string());
        assert_eq!(state.duration_ms(), 2_500);
    }

    // Parity: framework/schemas/session_state.py::SessionState.is_resumable*
    #[test]
    fn resumable_requires_checkpoint() {
        let mut state: SessionState = serde_json::from_str(session_state_json()).unwrap();
        assert!(!state.is_resumable_from_checkpoint());
        state.checkpoint_enabled = true;
        assert!(!state.is_resumable_from_checkpoint());
        state.latest_checkpoint_id = Some("cp_1".to_string());
        assert!(state.is_resumable_from_checkpoint());
        assert!(state.is_resumable());
    }

    // Parity: framework/schemas/session_state.py::SessionState.to_session_state_dict
    #[test]
    fn to_session_state_dict_derives_resume_target() {
        let mut state: SessionState = serde_json::from_str(session_state_json()).unwrap();
        state.progress.path = vec!["a".to_string(), "b".to_string()];
        state.progress.node_visit_counts.insert("a".to_string(), 2);
        let dict = state.to_session_state_dict();
        assert_eq!(dict["paused_at"], json!("b"));
        assert_eq!(dict["resume_from"], json!("b"));
        assert_eq!(dict["execution_path"], json!(["a", "b"]));
        assert_eq!(dict["node_visit_counts"], json!({"a": 2}));

        state.progress.resume_from = Some("explicit".to_string());
        let dict = state.to_session_state_dict();
        assert_eq!(dict["resume_from"], json!("explicit"));

        state.progress.resume_from = None;
        state.progress.paused_at = Some("paused".to_string());
        let dict = state.to_session_state_dict();
        assert_eq!(dict["resume_from"], json!("paused"));

        let empty: SessionState = serde_json::from_str(session_state_json()).unwrap();
        let dict = empty.to_session_state_dict();
        assert_eq!(dict["paused_at"], Value::Null);
    }

    // Parity: go_hive/internal/schemas/session_state.go::SessionStateFromExecutionResult
    #[test]
    fn from_execution_result_paused() {
        let result = ExecutionResult {
            paused_at: Some("node_pause".to_string()),
            success: false,
            path: vec!["start".to_string(), "node_pause".to_string()],
            steps_executed: 3,
            total_tokens: 42,
            total_latency_ms: 500,
            session_state: Some(Map::from_iter([(
                "resume_from".to_string(),
                json!("node_pause"),
            )])),
            ..Default::default()
        };
        let state = SessionState::from_execution_result(
            "session_1",
            "goal_1",
            &result,
            "stream_1",
            "corr",
            "2026-01-01T00:00:00",
            None,
            "agent_1",
            "",
        );
        assert_eq!(state.status, SessionStatus::Paused);
        assert_eq!(state.progress.current_node.as_deref(), Some("node_pause"));
        assert_eq!(state.progress.resume_from.as_deref(), Some("node_pause"));
        assert_eq!(state.progress.steps_executed, 3);
        assert_eq!(state.progress.total_tokens, 42);
        assert_eq!(state.entry_point, "start");
        assert!(state.timestamps.completed_at.is_none());
        assert!(state.timestamps.paused_at_time.is_some());
        assert_eq!(state.result.success, Some(false));
    }

    // Parity: go_hive/internal/schemas/session_state.go::SessionStateFromExecutionResult
    #[test]
    fn from_execution_result_completed_and_data_buffer() {
        let mut session_state = Map::new();
        session_state.insert("memory".to_string(), json!({"k": "v"}));
        let result = ExecutionResult {
            success: true,
            path: vec!["start".to_string()],
            session_state: Some(session_state),
            ..Default::default()
        };
        let state =
            SessionState::from_execution_result("s", "g", &result, "", "", "", None, "", "custom");
        assert_eq!(state.status, SessionStatus::Completed);
        assert_eq!(state.progress.current_node.as_deref(), Some("start"));
        assert_eq!(state.data_buffer["k"], json!("v"));
        assert_eq!(state.entry_point, "custom");
        assert!(state.timestamps.completed_at.is_some());
        assert!(state.timestamps.paused_at_time.is_none());
        assert_eq!(state.result.success, Some(true));
    }

    // Parity: go_hive/internal/schemas/session_state.go::SessionStateFromLegacyRun
    #[test]
    fn from_legacy_run_maps_status_and_metrics() {
        let run = Run {
            id: "run_1".to_string(),
            goal_id: "goal_1".to_string(),
            started_at: Timestamp::now(),
            status: RunStatus::Stuck,
            completed_at: Some(Timestamp::now()),
            decisions: vec![Decision {
                id: "d".to_string(),
                timestamp: Timestamp::now(),
                node_id: "n".to_string(),
                intent: "i".to_string(),
                decision_type: DecisionType::Custom,
                options: Vec::<DecisionOption>::new(),
                chosen_option_id: String::new(),
                reasoning: String::new(),
                active_constraints: Vec::new(),
                input_context: Map::new(),
                outcome: None,
                evaluation: None,
                extra: Map::new(),
            }],
            problems: vec![Problem {
                id: "prob_0".to_string(),
                severity: "critical".to_string(),
                description: "p".to_string(),
                root_cause: None,
                decision_id: None,
                timestamp: Timestamp::now(),
                suggested_fix: None,
                extra: Map::new(),
            }],
            metrics: RunMetrics {
                total_decisions: 1,
                total_tokens: 7,
                nodes_executed: vec!["n".to_string()],
                ..Default::default()
            },
            narrative: String::new(),
            goal_description: String::new(),
            input_data: Map::from_iter([("in".to_string(), json!(1))]),
            output_data: Map::new(),
            extra: Map::new(),
        };
        let state = SessionState::from_legacy_run(&run, "session_1", "stream_1");
        assert_eq!(state.schema_version, "1.0");
        assert_eq!(state.status, SessionStatus::Failed, "stuck maps to failed");
        assert_eq!(state.goal_id, "goal_1");
        assert_eq!(state.metrics.decision_count, 1);
        assert_eq!(state.metrics.problem_count, 1);
        assert_eq!(state.metrics.total_input_tokens, 7);
        assert_eq!(state.metrics.total_output_tokens, 0);
        assert_eq!(state.metrics.nodes_executed, vec!["n".to_string()]);
        assert_eq!(state.result.success, Some(false));
        assert_eq!(state.decisions.len(), 1);
        assert_eq!(state.problems.len(), 1);
        assert_eq!(state.input_data["in"], json!(1));
        assert_eq!(state.progress.execution_quality, "clean");
    }

    // Parity: go_hive/internal/schemas/session_state.go (required fields)
    // Parity: framework/schemas/session_state.py::SessionState (required fields).
    #[test]
    fn required_fields_rejected() {
        assert!(serde_json::from_str::<SessionState>("{}").is_err());
        assert!(
            serde_json::from_str::<SessionState>(
                r#"{"session_id":"s","timestamps":{"started_at":"a","updated_at":"b"}}"#
            )
            .is_err()
        );
        assert!(
            serde_json::from_str::<SessionState>(r#"{"session_id":"s","goal_id":"g"}"#).is_err()
        );
        assert!(serde_json::from_str::<SessionTimestamps>(r#"{"started_at":"a"}"#).is_err());
    }

    // Parity: go_hive/internal/schemas/session_state.go::SessionState.Validate
    #[test]
    fn validate_requires_ids_and_timestamps() {
        let mut state: SessionState = serde_json::from_str(session_state_json()).unwrap();
        assert!(state.validate().is_ok());
        state.session_id.clear();
        assert!(matches!(
            state.validate(),
            Err(SchemaError::MissingField {
                field: "session_id",
                ..
            })
        ));
        let mut state: SessionState = serde_json::from_str(session_state_json()).unwrap();
        state.timestamps.started_at.clear();
        assert!(matches!(
            state.validate(),
            Err(SchemaError::MissingField {
                field: "timestamps.started_at",
                ..
            })
        ));
    }

    // Parity: framework/schemas/session_state.py::SessionStatus (enum variants).
    #[test]
    fn session_status_values() {
        for (variant, text) in [
            (SessionStatus::Active, "\"active\""),
            (SessionStatus::Paused, "\"paused\""),
            (SessionStatus::Completed, "\"completed\""),
            (SessionStatus::Failed, "\"failed\""),
            (SessionStatus::Cancelled, "\"cancelled\""),
        ] {
            assert_eq!(serde_json::to_string(&variant).unwrap(), text);
            assert_eq!(
                serde_json::from_str::<SessionStatus>(text).unwrap(),
                variant
            );
        }
        assert!(serde_json::from_str::<SessionStatus>("\"running\"").is_err());
    }

    // Parity: framework/schemas/session_state.py::SessionState (extra="allow").
    #[test]
    fn json_round_trip_preserves_extras() {
        let input = r#"{
            "session_id":"s","goal_id":"g",
            "timestamps":{"started_at":"2026-01-01T00:00:00","updated_at":"2026-01-01T00:00:00"},
            "custom":{"a":1}
        }"#;
        let state: SessionState = serde_json::from_str(input).unwrap();
        assert_eq!(state.extra["custom"], json!({"a": 1}));
        let encoded = serde_json::to_string(&state).unwrap();
        let decoded: SessionState = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, state);
        assert!(encoded.contains(r#""duration_ms":0"#));
        assert!(encoded.contains(r#""is_resumable_from_checkpoint":false"#));
    }
}
