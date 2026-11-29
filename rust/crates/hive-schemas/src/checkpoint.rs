//! Checkpoint schema — execution state snapshots for resumability.
//!
//! Trace: DATA-02. Upstream: `framework/schemas/checkpoint.py`; reference:
//! go_hive/go-hive/internal/schemas/checkpoint.go.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::timestamp::Timestamp;

/// Python `str.title()`: capitalize every word, lower-case the rest.
fn title_case(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut new_word = true;
    for character in text.chars() {
        if character.is_alphabetic() {
            if new_word {
                out.extend(character.to_uppercase());
            } else {
                out.extend(character.to_lowercase());
            }
            new_word = false;
        } else {
            out.push(character);
            new_word = true;
        }
    }
    out
}

/// A single checkpoint in an execution timeline.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Checkpoint {
    /// Format: `cp_{type}_{node_id}_{timestamp}` (required).
    pub checkpoint_id: String,
    /// `node_start` | `node_complete` | `loop_iteration` (required).
    pub checkpoint_type: String,
    /// Session this checkpoint belongs to (required).
    pub session_id: String,
    #[serde(default)]
    pub run_id: Option<String>,
    /// ISO 8601 timestamp (required, stored as a string upstream).
    pub created_at: String,
    #[serde(default)]
    pub current_node: Option<String>,
    #[serde(default)]
    pub next_node: Option<String>,
    #[serde(default)]
    pub execution_path: Vec<String>,
    #[serde(default)]
    pub data_buffer: Map<String, Value>,
    #[serde(default)]
    pub accumulated_outputs: Map<String, Value>,
    #[serde(default)]
    pub metrics_snapshot: Map<String, Value>,
    #[serde(default = "crate::util::default_true")]
    pub is_clean: bool,
    #[serde(default)]
    pub description: String,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl Checkpoint {
    /// Create a checkpoint with a generated ID and timestamp.
    ///
    /// Mirrors `Checkpoint.create`; `description` falls back to the
    /// title-cased checkpoint type plus the node id.
    #[allow(clippy::too_many_arguments)]
    #[must_use]
    pub fn create(
        checkpoint_type: &str,
        session_id: &str,
        run_id: Option<String>,
        current_node: &str,
        execution_path: Vec<String>,
        data_buffer: Map<String, Value>,
        next_node: Option<String>,
        accumulated_outputs: Option<Map<String, Value>>,
        metrics_snapshot: Option<Map<String, Value>>,
        is_clean: bool,
        description: &str,
    ) -> Self {
        let now = Timestamp::now();
        // The stamp format (YYYYMMDD_HHMMSS) comes from the same instant as
        // created_at; render both from one captured `now`.
        let compact = format_compact(now);
        let checkpoint_id = format!("cp_{checkpoint_type}_{current_node}_{compact}");
        let description = if description.is_empty() {
            format!(
                "{}: {}",
                title_case(&checkpoint_type.replace('_', " ")),
                current_node
            )
        } else {
            description.to_string()
        };
        Self {
            checkpoint_id,
            checkpoint_type: checkpoint_type.to_string(),
            session_id: session_id.to_string(),
            run_id,
            created_at: now.to_iso_string(),
            current_node: Some(current_node.to_string()),
            next_node,
            execution_path,
            data_buffer,
            accumulated_outputs: accumulated_outputs.unwrap_or_default(),
            metrics_snapshot: metrics_snapshot.unwrap_or_default(),
            is_clean,
            description,
            extra: Map::new(),
        }
    }
}

fn format_compact(now: Timestamp) -> String {
    use chrono::Timelike;
    let datetime = match now {
        Timestamp::Naive(datetime) => datetime,
        Timestamp::Aware(datetime) => datetime.naive_local(),
    };
    format!(
        "{:04}{:02}{:02}_{:02}{:02}{:02}",
        chrono::Datelike::year(&datetime),
        chrono::Datelike::month(&datetime),
        chrono::Datelike::day(&datetime),
        datetime.hour(),
        datetime.minute(),
        datetime.second()
    )
}

/// Lightweight checkpoint metadata for index listings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CheckpointSummary {
    /// Checkpoint identifier (required).
    pub checkpoint_id: String,
    /// Checkpoint type (required).
    pub checkpoint_type: String,
    /// ISO 8601 creation timestamp (required).
    pub created_at: String,
    #[serde(default)]
    pub current_node: Option<String>,
    #[serde(default)]
    pub next_node: Option<String>,
    #[serde(default = "crate::util::default_true")]
    pub is_clean: bool,
    #[serde(default)]
    pub description: String,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl CheckpointSummary {
    /// Create a summary from a full checkpoint.
    #[must_use]
    pub fn from_checkpoint(checkpoint: &Checkpoint) -> Self {
        Self {
            checkpoint_id: checkpoint.checkpoint_id.clone(),
            checkpoint_type: checkpoint.checkpoint_type.clone(),
            created_at: checkpoint.created_at.clone(),
            current_node: checkpoint.current_node.clone(),
            next_node: checkpoint.next_node.clone(),
            is_clean: checkpoint.is_clean,
            description: checkpoint.description.clone(),
            extra: Map::new(),
        }
    }
}

/// Manifest of all checkpoints for a session.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct CheckpointIndex {
    /// Session identifier (required).
    pub session_id: String,
    #[serde(default)]
    pub checkpoints: Vec<CheckpointSummary>,
    #[serde(default)]
    pub latest_checkpoint_id: Option<String>,
    #[serde(default)]
    pub total_checkpoints: i64,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl CheckpointIndex {
    /// Add a checkpoint to the index, updating the latest id and count.
    pub fn add_checkpoint(&mut self, checkpoint: &Checkpoint) {
        self.checkpoints
            .push(CheckpointSummary::from_checkpoint(checkpoint));
        self.latest_checkpoint_id = Some(checkpoint.checkpoint_id.clone());
        self.total_checkpoints = self.checkpoints.len() as i64;
    }

    /// Get a checkpoint summary by ID.
    #[must_use]
    pub fn get_checkpoint_summary(&self, checkpoint_id: &str) -> Option<&CheckpointSummary> {
        self.checkpoints
            .iter()
            .find(|summary| summary.checkpoint_id == checkpoint_id)
    }

    /// Filter checkpoints by type.
    #[must_use]
    pub fn filter_by_type(&self, checkpoint_type: &str) -> Vec<CheckpointSummary> {
        self.checkpoints
            .iter()
            .filter(|summary| summary.checkpoint_type == checkpoint_type)
            .cloned()
            .collect()
    }

    /// Filter checkpoints by `current_node`.
    #[must_use]
    pub fn filter_by_node(&self, node_id: &str) -> Vec<CheckpointSummary> {
        self.checkpoints
            .iter()
            .filter(|summary| summary.current_node.as_deref() == Some(node_id))
            .cloned()
            .collect()
    }

    /// Get all clean checkpoints.
    #[must_use]
    pub fn get_clean_checkpoints(&self) -> Vec<CheckpointSummary> {
        self.checkpoints
            .iter()
            .filter(|summary| summary.is_clean)
            .cloned()
            .collect()
    }

    /// Get the most recent clean checkpoint.
    #[must_use]
    pub fn get_latest_clean_checkpoint(&self) -> Option<CheckpointSummary> {
        self.get_clean_checkpoints().last().cloned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sample_checkpoint(checkpoint_type: &str, node: &str, clean: bool) -> Checkpoint {
        let mut buffer = Map::new();
        buffer.insert("k".to_string(), json!(1));
        Checkpoint::create(
            checkpoint_type,
            "session_x",
            Some("run_1".to_string()),
            node,
            vec!["start".to_string()],
            buffer,
            None,
            None,
            None,
            clean,
            "",
        )
    }

    // Parity: framework/schemas/checkpoint.py::Checkpoint.create
    #[test]
    fn create_generates_id_and_description() {
        let checkpoint = sample_checkpoint("node_start", "start", true);
        assert!(checkpoint.checkpoint_id.starts_with("cp_node_start_start_"));
        assert_eq!(checkpoint.description, "Node Start: start");
        assert!(checkpoint.next_node.is_none());
        assert_eq!(checkpoint.current_node.as_deref(), Some("start"));
        assert_eq!(checkpoint.data_buffer["k"], json!(1));
        assert!(checkpoint.accumulated_outputs.is_empty());
    }

    // Parity: framework/schemas/checkpoint.py::Checkpoint (defaults + extra allow)
    #[test]
    fn defaults_and_extra() {
        let checkpoint: Checkpoint = serde_json::from_str(
            r#"{"checkpoint_id":"cp","checkpoint_type":"node_start","session_id":"s","created_at":"2026-01-01T00:00:00","custom":true}"#,
        )
        .unwrap();
        assert!(checkpoint.is_clean);
        assert_eq!(checkpoint.description, "");
        assert!(checkpoint.execution_path.is_empty());
        assert_eq!(checkpoint.extra["custom"], json!(true));
        let encoded = serde_json::to_string(&checkpoint).unwrap();
        assert!(encoded.contains(r#""custom":true"#));
        assert!(encoded.contains(r#""is_clean":true"#));
    }

    // Parity: go_hive/internal/schemas/parity_test.go (required fields)
    #[test]
    fn required_fields_rejected() {
        assert!(
            serde_json::from_str::<Checkpoint>(
                r#"{"checkpoint_type":"node_start","session_id":"s","created_at":"x"}"#
            )
            .is_err()
        );
        assert!(
            serde_json::from_str::<CheckpointSummary>(
                r#"{"checkpoint_id":"cp","checkpoint_type":"node_start"}"#
            )
            .is_err()
        );
        assert!(serde_json::from_str::<CheckpointIndex>("{}").is_err());
    }

    // Parity: framework/schemas/checkpoint.py::CheckpointIndex methods
    #[test]
    fn index_tracks_latest_and_filters() {
        let mut index = CheckpointIndex {
            session_id: "s".to_string(),
            ..Default::default()
        };
        index.add_checkpoint(&sample_checkpoint("node_start", "a", true));
        index.add_checkpoint(&sample_checkpoint("node_complete", "b", false));
        index.add_checkpoint(&sample_checkpoint("node_start", "c", true));
        assert_eq!(index.total_checkpoints, 3);
        assert_eq!(
            index.latest_checkpoint_id.as_deref(),
            Some(index.checkpoints[2].checkpoint_id.as_str())
        );
        assert_eq!(index.filter_by_type("node_start").len(), 2);
        assert_eq!(index.filter_by_node("b").len(), 1);
        assert_eq!(index.get_clean_checkpoints().len(), 2);
        let latest_clean = index.get_latest_clean_checkpoint().unwrap();
        assert_eq!(latest_clean.current_node.as_deref(), Some("c"));
        assert!(
            index
                .get_checkpoint_summary(&index.checkpoints[0].checkpoint_id)
                .is_some()
        );
        assert!(index.get_checkpoint_summary("missing").is_none());
    }

    // Parity: framework/schemas/checkpoint.py::CheckpointIndex (extra="allow").
    #[test]
    fn index_json_round_trip() {
        let mut index = CheckpointIndex {
            session_id: "s".to_string(),
            ..Default::default()
        };
        index.add_checkpoint(&sample_checkpoint("loop_iteration", "n", true));
        let encoded = serde_json::to_string(&index).unwrap();
        let decoded: CheckpointIndex = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, index);
        assert!(encoded.contains(r#""checkpoints":["#));
        assert!(encoded.contains(r#""total_checkpoints":1"#));
    }
}
