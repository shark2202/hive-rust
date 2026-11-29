//! Session state document (`state.json`).

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// Session lifecycle status.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SessionStatus {
    Active,
    Paused,
    Completed,
    Failed,
    Cancelled,
}

/// Session timestamps.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Timestamps {
    pub created_at: Option<DateTime<Utc>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub started_at: Option<DateTime<Utc>>,
    pub updated_at: Option<DateTime<Utc>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub completed_at: Option<DateTime<Utc>>,
}

/// Progress counters.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Progress {
    pub current_step: i64,
    pub total_steps: i64,
    pub percent: f64,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub message: String,
}

/// Terminal result.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ResultBody {
    pub success: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub output: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub error: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<Map<String, Value>>,
}

/// Run metrics.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Metrics {
    pub iterations: i64,
    pub tool_calls: i64,
    pub input_tokens: i64,
    pub output_tokens: i64,
}

/// The `state.json` document.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SessionState {
    pub schema_version: String,
    pub session_id: String,
    #[serde(skip_serializing_if = "String::is_empty", default)]
    pub stream_id: String,
    #[serde(skip_serializing_if = "String::is_empty", default)]
    pub correlation_id: String,
    pub status: SessionStatus,
    pub goal_id: String,
    #[serde(skip_serializing_if = "String::is_empty", default)]
    pub agent_id: String,
    #[serde(skip_serializing_if = "String::is_empty", default)]
    pub entry_point: String,
    pub timestamps: Timestamps,
    pub progress: Progress,
    pub result: ResultBody,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data_buffer: Option<Map<String, Value>>,
    pub metrics: Metrics,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub problems: Option<Vec<Map<String, Value>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decisions: Option<Vec<Map<String, Value>>>,
    #[serde(skip_serializing_if = "String::is_empty", default)]
    pub current_run_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pid: Option<i64>,
    #[serde(skip_serializing_if = "String::is_empty", default)]
    pub isolation_level: String,
}

impl SessionState {
    /// Validate required fields and the status enum.
    pub fn validate(&self) -> Result<(), String> {
        if self.session_id.is_empty() {
            return Err("session_id is required".into());
        }
        if self.goal_id.is_empty() {
            return Err("goal_id is required".into());
        }
        Ok(())
    }

    /// Touch `updated_at`, initializing `created_at` when absent.
    pub fn touch(&mut self, now: DateTime<Utc>) {
        self.timestamps.updated_at = Some(now);
        if self.timestamps.created_at.is_none() {
            self.timestamps.created_at = Some(now);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state() -> SessionState {
        SessionState {
            schema_version: "1.1".into(),
            session_id: "session_20260101_000000_abcdef12".into(),
            stream_id: String::new(),
            correlation_id: String::new(),
            status: SessionStatus::Active,
            goal_id: "goal".into(),
            agent_id: String::new(),
            entry_point: "start".into(),
            timestamps: Timestamps::default(),
            progress: Progress::default(),
            result: ResultBody::default(),
            data_buffer: None,
            metrics: Metrics::default(),
            problems: None,
            decisions: None,
            current_run_id: String::new(),
            pid: None,
            isolation_level: "shared".into(),
        }
    }

    #[test]
    fn validates_required_fields() {
        assert!(state().validate().is_ok());
        let mut missing = state();
        missing.goal_id.clear();
        assert_eq!(missing.validate().unwrap_err(), "goal_id is required");
    }

    #[test]
    fn touch_sets_created_once() {
        let mut doc = state();
        let first = Utc::now();
        doc.touch(first);
        assert_eq!(doc.timestamps.created_at, Some(first));
        let second = first + chrono::Duration::seconds(5);
        doc.touch(second);
        assert_eq!(doc.timestamps.created_at, Some(first));
        assert_eq!(doc.timestamps.updated_at, Some(second));
    }

    #[test]
    fn serializes_lowercase_status_and_skips_empty() {
        let value = serde_json::to_value(state()).unwrap();
        assert_eq!(value["status"], "active");
        assert!(value.get("stream_id").is_none());
        assert!(value.get("pid").is_none());
    }
}
