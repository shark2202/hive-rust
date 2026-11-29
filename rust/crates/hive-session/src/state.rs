//! Session state document (`state.json`).
//!
//! Trace: DATA-12. Authoritative upstream: `framework/schemas/session_state.py`;
//! reference `go_hive/go-hive/internal/schemas/session_state.go` (NOT
//! `internal/session/session.go`, whose shape is a different legacy model).

use std::collections::BTreeMap;

use chrono::{DateTime, Local};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// Session lifecycle status.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SessionStatus {
    #[default]
    Active,
    Paused,
    Completed,
    Failed,
    Cancelled,
}

/// Timestamps tracking session lifecycle (ISO 8601 strings).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SessionTimestamps {
    pub started_at: String,
    pub updated_at: String,
    #[serde(default)]
    pub completed_at: Option<String>,
    #[serde(default)]
    pub paused_at_time: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// Execution progress tracking.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SessionProgress {
    #[serde(default)]
    pub current_node: Option<String>,
    #[serde(default)]
    pub paused_at: Option<String>,
    #[serde(default)]
    pub resume_from: Option<String>,
    #[serde(default)]
    pub steps_executed: i64,
    #[serde(default)]
    pub total_tokens: i64,
    #[serde(default)]
    pub total_latency_ms: i64,
    #[serde(default)]
    pub path: Vec<String>,
    #[serde(default)]
    pub total_retries: i64,
    #[serde(default)]
    pub nodes_with_failures: Vec<String>,
    #[serde(default)]
    pub retry_details: BTreeMap<String, i64>,
    #[serde(default)]
    pub had_partial_failures: bool,
    #[serde(default = "clean_quality")]
    pub execution_quality: String,
    #[serde(default)]
    pub node_visit_counts: BTreeMap<String, i64>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

fn clean_quality() -> String {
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
            retry_details: BTreeMap::new(),
            had_partial_failures: false,
            execution_quality: clean_quality(),
            node_visit_counts: BTreeMap::new(),
            extra: Map::new(),
        }
    }
}

/// Final result of session execution.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SessionResult {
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
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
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

/// The complete `state.json` document.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SessionState {
    #[serde(default = "schema_version")]
    pub schema_version: String,
    pub session_id: String,
    #[serde(default)]
    pub stream_id: String,
    #[serde(default)]
    pub correlation_id: String,
    #[serde(default)]
    pub status: SessionStatus,
    pub goal_id: String,
    #[serde(default)]
    pub agent_id: String,
    #[serde(default = "entry_point")]
    pub entry_point: String,
    pub timestamps: SessionTimestamps,
    #[serde(default)]
    pub progress: SessionProgress,
    #[serde(default)]
    pub result: SessionResult,
    #[serde(default, alias = "memory")]
    pub data_buffer: Map<String, Value>,
    #[serde(default)]
    pub metrics: SessionMetrics,
    #[serde(default)]
    pub problems: Vec<Map<String, Value>>,
    #[serde(default)]
    pub decisions: Vec<Map<String, Value>>,
    #[serde(default)]
    pub input_data: Map<String, Value>,
    #[serde(default)]
    pub current_run_id: Option<String>,
    #[serde(default)]
    pub pid: Option<i64>,
    #[serde(default = "isolation_level")]
    pub isolation_level: String,
    #[serde(default)]
    pub checkpoint_enabled: bool,
    #[serde(default)]
    pub latest_checkpoint_id: Option<String>,
    #[serde(default)]
    pub active_triggers: Vec<String>,
    #[serde(default)]
    pub trigger_tasks: BTreeMap<String, String>,
    #[serde(default)]
    pub worker_configured: bool,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

fn schema_version() -> String {
    "1.1".to_string()
}

fn entry_point() -> String {
    "start".to_string()
}

fn isolation_level() -> String {
    "shared".to_string()
}

/// Python `datetime.isoformat()` for a naive local datetime.
pub fn python_iso(now: DateTime<Local>) -> String {
    now.format("%Y-%m-%dT%H:%M:%S%.6f").to_string()
}

impl SessionState {
    /// A fresh session in the upstream `NewSessionState` shape.
    pub fn new(
        session_id: impl Into<String>,
        goal_id: impl Into<String>,
        now: DateTime<Local>,
    ) -> Self {
        let stamp = python_iso(now);
        Self {
            schema_version: schema_version(),
            session_id: session_id.into(),
            stream_id: String::new(),
            correlation_id: String::new(),
            status: SessionStatus::Active,
            goal_id: goal_id.into(),
            agent_id: String::new(),
            entry_point: entry_point(),
            timestamps: SessionTimestamps {
                started_at: stamp.clone(),
                updated_at: stamp,
                ..SessionTimestamps::default()
            },
            progress: SessionProgress::default(),
            result: SessionResult::default(),
            data_buffer: Map::new(),
            metrics: SessionMetrics::default(),
            problems: Vec::new(),
            decisions: Vec::new(),
            input_data: Map::new(),
            current_run_id: None,
            pid: None,
            isolation_level: isolation_level(),
            checkpoint_enabled: false,
            latest_checkpoint_id: None,
            active_triggers: Vec::new(),
            trigger_tasks: BTreeMap::new(),
            worker_configured: false,
            extra: Map::new(),
        }
    }

    /// Validate required fields and enums.
    pub fn validate(&self) -> Result<(), String> {
        if self.session_id.is_empty() {
            return Err("session_id is required".into());
        }
        if self.goal_id.is_empty() {
            return Err("goal_id is required".into());
        }
        if self.timestamps.started_at.is_empty() {
            return Err("timestamps.started_at is required".into());
        }
        if self.timestamps.updated_at.is_empty() {
            return Err("timestamps.updated_at is required".into());
        }
        Ok(())
    }

    /// Touch `updated_at` on every write.
    pub fn touch(&mut self, now: DateTime<Local>) {
        let stamp = python_iso(now);
        self.timestamps.updated_at = stamp.clone();
        if self.timestamps.started_at.is_empty() {
            self.timestamps.started_at = stamp;
        }
    }

    /// Backward-compatible alias for `data_buffer`.
    pub fn memory(&self) -> &Map<String, Value> {
        &self.data_buffer
    }

    /// Backward-compatible alias setter.
    pub fn set_memory(&mut self, value: Map<String, Value>) {
        self.data_buffer = value;
    }

    /// Completed duration in milliseconds (0 while running).
    pub fn duration_ms(&self) -> i64 {
        let Some(completed) = &self.timestamps.completed_at else {
            return 0;
        };
        let (Ok(start), Ok(end)) = (
            DateTime::parse_from_rfc3339(&self.timestamps.started_at),
            DateTime::parse_from_rfc3339(completed),
        ) else {
            return 0;
        };
        (end - start).num_milliseconds()
    }

    /// Can this session resume from a checkpoint?
    pub fn is_resumable(&self) -> bool {
        self.checkpoint_enabled && self.latest_checkpoint_id.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state() -> SessionState {
        SessionState::new("session_20260101_000000_abcdef12", "goal", Local::now())
    }

    #[test]
    fn validates_required_fields_and_timestamps() {
        assert!(state().validate().is_ok());
        let mut missing = state();
        missing.goal_id.clear();
        assert_eq!(missing.validate().unwrap_err(), "goal_id is required");
        let mut unstamped = state();
        unstamped.timestamps.started_at.clear();
        assert_eq!(
            unstamped.validate().unwrap_err(),
            "timestamps.started_at is required"
        );
    }

    #[test]
    fn touch_updates_only_updated_at() {
        let mut doc = state();
        let started = doc.timestamps.started_at.clone();
        doc.touch(Local::now());
        assert_eq!(doc.timestamps.started_at, started);
        assert!(!doc.timestamps.updated_at.is_empty());
    }

    #[test]
    fn upstream_fixture_round_trips() {
        // Shape written by Python SessionState.model_dump().
        let fixture = serde_json::json!({
            "schema_version": "1.1",
            "session_id": "session_20260101_000000_abcdef12",
            "stream_id": "s",
            "correlation_id": "",
            "status": "paused",
            "goal_id": "g",
            "agent_id": "a",
            "entry_point": "start",
            "timestamps": {
                "started_at": "2026-01-01T00:00:00",
                "updated_at": "2026-01-01T00:00:01",
                "completed_at": null,
                "paused_at_time": "2026-01-01T00:00:01"
            },
            "progress": {
                "current_node": "n1",
                "paused_at": "n1",
                "resume_from": null,
                "steps_executed": 3,
                "total_tokens": 12,
                "total_latency_ms": 9,
                "path": ["n1"],
                "total_retries": 0,
                "nodes_with_failures": [],
                "retry_details": {},
                "had_partial_failures": false,
                "execution_quality": "clean",
                "node_visit_counts": {"n1": 1}
            },
            "result": {"success": null, "error": null, "output": {}},
            "data_buffer": {"k": 1},
            "metrics": {
                "decision_count": 0, "problem_count": 0,
                "total_input_tokens": 0, "total_output_tokens": 0,
                "nodes_executed": [], "edges_traversed": []
            },
            "problems": [],
            "decisions": [],
            "input_data": {},
            "current_run_id": null,
            "pid": 42,
            "isolation_level": "shared",
            "checkpoint_enabled": true,
            "latest_checkpoint_id": "cp1",
            "active_triggers": [],
            "trigger_tasks": {},
            "worker_configured": false,
            "duration_ms": 1000,
            "is_resumable": true
        });
        let parsed: SessionState = serde_json::from_value(fixture).unwrap();
        assert_eq!(parsed.status, SessionStatus::Paused);
        assert_eq!(parsed.progress.current_node.as_deref(), Some("n1"));
        assert_eq!(parsed.progress.steps_executed, 3);
        assert_eq!(parsed.data_buffer["k"], 1);
        assert!(parsed.is_resumable());
        // Unknown computed fields survive via `extra`.
        assert_eq!(parsed.extra["duration_ms"], 1000);

        let dumped = serde_json::to_value(&parsed).unwrap();
        assert_eq!(dumped["timestamps"]["started_at"], "2026-01-01T00:00:00");
        assert_eq!(dumped["progress"]["current_node"], "n1");
        assert_eq!(dumped["result"]["output"], serde_json::json!({}));
        assert_eq!(dumped["isolation_level"], "shared");
    }

    #[test]
    fn memory_alias_is_accepted() {
        let fixture = serde_json::json!({
            "session_id": "s", "goal_id": "g",
            "timestamps": {"started_at": "a", "updated_at": "b"},
            "memory": {"legacy": true}
        });
        let parsed: SessionState = serde_json::from_value(fixture).unwrap();
        assert_eq!(parsed.data_buffer["legacy"], true);
    }

    #[test]
    fn computed_helpers() {
        let mut doc = state();
        assert_eq!(doc.duration_ms(), 0);
        assert!(!doc.is_resumable());
        doc.timestamps.completed_at = Some(doc.timestamps.started_at.clone());
        assert_eq!(doc.duration_ms(), 0);
        doc.checkpoint_enabled = true;
        doc.latest_checkpoint_id = Some("cp".into());
        assert!(doc.is_resumable());
        doc.set_memory(Map::new());
        assert!(doc.memory().is_empty());
    }
}
