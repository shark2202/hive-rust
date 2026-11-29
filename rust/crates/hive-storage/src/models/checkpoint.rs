//! Checkpoint, checkpoint summary and checkpoint index models.
//!
//! Trace: DATA-03. Parity: `framework/schemas/checkpoint.py`.
//! `Checkpoint::create` mirrors the upstream ID/description generation.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::timestamp::Timestamp;

/// Compute Python's `str.title()` for a `snake_case` checkpoint type.
///
/// Python's `str.title()` upper-cases the first letter of each run of letters
/// and lower-cases the rest, leaving non-letters in place.
pub fn title_case(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut new_word = true;
    for ch in text.chars() {
        if ch.is_alphabetic() {
            if new_word {
                out.extend(ch.to_uppercase());
            } else {
                out.extend(ch.to_lowercase());
            }
            new_word = false;
        } else {
            out.push(ch);
            new_word = true;
        }
    }
    out
}

/// Single checkpoint in the execution timeline.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Checkpoint {
    /// `cp_{type}_{node}_{timestamp}`.
    pub checkpoint_id: String,
    /// `node_start` | `node_complete` | `loop_iteration`.
    pub checkpoint_type: String,
    /// Owning session.
    pub session_id: String,
    /// Logical run.
    #[serde(default)]
    pub run_id: Option<String>,
    /// ISO-8601 creation time.
    pub created_at: Timestamp,
    /// Node at checkpoint time.
    #[serde(default)]
    pub current_node: Option<String>,
    /// Next node for edge transitions.
    #[serde(default)]
    pub next_node: Option<String>,
    /// Nodes executed so far.
    #[serde(default)]
    pub execution_path: Vec<String>,
    /// Full `DataBuffer._data` snapshot.
    #[serde(default)]
    pub data_buffer: Map<String, Value>,
    /// Outputs accumulated so far.
    #[serde(default)]
    pub accumulated_outputs: Map<String, Value>,
    /// Execution metrics.
    #[serde(default)]
    pub metrics_snapshot: Map<String, Value>,
    /// No failures/retries before this checkpoint.
    #[serde(default = "default_true")]
    pub is_clean: bool,
    /// Human-readable description.
    #[serde(default)]
    pub description: String,
    /// Unknown upstream fields.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

fn default_true() -> bool {
    true
}

impl Checkpoint {
    /// Create a checkpoint with a generated ID, timestamp and description.
    #[allow(clippy::too_many_arguments)]
    pub fn create(
        checkpoint_type: impl Into<String>,
        session_id: impl Into<String>,
        run_id: Option<String>,
        current_node: impl Into<String>,
        execution_path: Vec<String>,
        data_buffer: Map<String, Value>,
        next_node: Option<String>,
        accumulated_outputs: Option<Map<String, Value>>,
        metrics_snapshot: Option<Map<String, Value>>,
        is_clean: bool,
        description: impl Into<String>,
    ) -> Self {
        let checkpoint_type = checkpoint_type.into();
        let current_node = current_node.into();
        let now = chrono::Local::now().naive_local();
        let stamp = now.format("%Y%m%d_%H%M%S").to_string();
        let checkpoint_id = format!("cp_{checkpoint_type}_{current_node}_{stamp}");
        let description = {
            let description = description.into();
            if description.is_empty() {
                format!(
                    "{}: {current_node}",
                    title_case(&checkpoint_type.replace('_', " "))
                )
            } else {
                description
            }
        };
        Self {
            checkpoint_id,
            checkpoint_type,
            session_id: session_id.into(),
            run_id,
            created_at: Timestamp::from_naive_local(now),
            current_node: Some(current_node),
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

/// Lightweight checkpoint metadata for index listings.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CheckpointSummary {
    /// Checkpoint ID.
    pub checkpoint_id: String,
    /// Checkpoint type.
    pub checkpoint_type: String,
    /// ISO-8601 creation time.
    pub created_at: Timestamp,
    /// Node at checkpoint time.
    #[serde(default)]
    pub current_node: Option<String>,
    /// Next node.
    #[serde(default)]
    pub next_node: Option<String>,
    /// Clean status.
    #[serde(default = "default_true")]
    pub is_clean: bool,
    /// Description.
    #[serde(default)]
    pub description: String,
    /// Unknown upstream fields.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl CheckpointSummary {
    /// Project a full checkpoint into its summary.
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
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CheckpointIndex {
    /// Owning session.
    pub session_id: String,
    /// Checkpoint summaries.
    #[serde(default)]
    pub checkpoints: Vec<CheckpointSummary>,
    /// Latest checkpoint ID.
    #[serde(default)]
    pub latest_checkpoint_id: Option<String>,
    /// Total checkpoint count.
    #[serde(default)]
    pub total_checkpoints: i64,
    /// Unknown upstream fields.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl CheckpointIndex {
    /// Create an empty index for a session.
    pub fn new(session_id: impl Into<String>) -> Self {
        Self {
            session_id: session_id.into(),
            checkpoints: Vec::new(),
            latest_checkpoint_id: None,
            total_checkpoints: 0,
            extra: Map::new(),
        }
    }

    /// Append a checkpoint summary and refresh the derived totals.
    pub fn add_checkpoint(&mut self, checkpoint: &Checkpoint) {
        self.checkpoints
            .push(CheckpointSummary::from_checkpoint(checkpoint));
        self.latest_checkpoint_id = Some(checkpoint.checkpoint_id.clone());
        self.total_checkpoints = self.checkpoints.len() as i64;
    }

    /// Summary by ID.
    pub fn get_checkpoint_summary(&self, checkpoint_id: &str) -> Option<&CheckpointSummary> {
        self.checkpoints
            .iter()
            .find(|summary| summary.checkpoint_id == checkpoint_id)
    }

    /// Summaries of one type.
    pub fn filter_by_type(&self, checkpoint_type: &str) -> Vec<&CheckpointSummary> {
        self.checkpoints
            .iter()
            .filter(|summary| summary.checkpoint_type == checkpoint_type)
            .collect()
    }

    /// Summaries whose `current_node` matches.
    pub fn filter_by_node(&self, node_id: &str) -> Vec<&CheckpointSummary> {
        self.checkpoints
            .iter()
            .filter(|summary| summary.current_node.as_deref() == Some(node_id))
            .collect()
    }

    /// All clean summaries.
    pub fn get_clean_checkpoints(&self) -> Vec<&CheckpointSummary> {
        self.checkpoints
            .iter()
            .filter(|summary| summary.is_clean)
            .collect()
    }

    /// Most recent clean summary.
    pub fn get_latest_clean_checkpoint(&self) -> Option<&CheckpointSummary> {
        self.checkpoints.iter().rfind(|summary| summary.is_clean)
    }
}

#[cfg(test)]
mod tests {
    // Parity: framework/schemas/checkpoint.py
    use super::*;
    use serde_json::json;

    fn checkpoint(id: &str, clean: bool) -> Checkpoint {
        Checkpoint {
            checkpoint_id: id.to_string(),
            checkpoint_type: "node_start".to_string(),
            session_id: "s".to_string(),
            run_id: None,
            created_at: Timestamp::new("2026-01-01T00:00:00"),
            current_node: Some("n1".to_string()),
            next_node: None,
            execution_path: Vec::new(),
            data_buffer: Map::new(),
            accumulated_outputs: Map::new(),
            metrics_snapshot: Map::new(),
            is_clean: clean,
            description: String::new(),
            extra: Map::new(),
        }
    }

    #[test]
    fn title_case_matches_python() {
        assert_eq!(title_case("node start"), "Node Start");
        assert_eq!(title_case("loop_iteration"), "Loop_Iteration");
        assert_eq!(title_case("already Title"), "Already Title");
    }

    #[test]
    fn create_generates_id_and_description() {
        let cp = Checkpoint::create(
            "node_start",
            "s",
            None,
            "n1",
            vec![],
            Map::new(),
            None,
            None,
            None,
            true,
            "",
        );
        assert!(cp.checkpoint_id.starts_with("cp_node_start_n1_"));
        assert_eq!(cp.description, "Node Start: n1");
        assert!(cp.created_at.as_str().contains('T'));
    }

    #[test]
    fn index_tracks_latest_and_totals() {
        let mut index = CheckpointIndex::new("s");
        index.add_checkpoint(&checkpoint("cp1", true));
        index.add_checkpoint(&checkpoint("cp2", false));
        assert_eq!(index.total_checkpoints, 2);
        assert_eq!(index.latest_checkpoint_id.as_deref(), Some("cp2"));
        assert_eq!(index.filter_by_type("node_start").len(), 2);
        assert_eq!(index.filter_by_node("n1").len(), 2);
        assert_eq!(index.get_clean_checkpoints().len(), 1);
        assert_eq!(
            index
                .get_latest_clean_checkpoint()
                .map(|s| s.checkpoint_id.as_str()),
            Some("cp1")
        );
        assert!(index.get_checkpoint_summary("cp2").is_some());
    }

    #[test]
    fn defaults_match_python() {
        let payload = json!({
            "checkpoint_id": "cp",
            "checkpoint_type": "node_start",
            "session_id": "s",
            "created_at": "2026-01-01T00:00:00"
        });
        let cp: Checkpoint = serde_json::from_value(payload).unwrap();
        assert!(cp.is_clean);
        assert!(cp.execution_path.is_empty());
        assert!(cp.data_buffer.is_empty());
        assert_eq!(cp.description, "");
    }

    #[test]
    fn unknown_fields_roundtrip_through_extra() {
        let mut cp = checkpoint("cp1", true);
        cp.extra.insert("custom".to_string(), json!({"a": 1}));
        let back: Checkpoint = serde_json::from_str(&serde_json::to_string(&cp).unwrap()).unwrap();
        assert_eq!(back, cp);
    }

    #[test]
    fn checkpoint_and_index_json_shape_matches_upstream() {
        let cp = Checkpoint {
            checkpoint_id: "cp_node_start_n1_20260101_000000".to_string(),
            checkpoint_type: "node_start".to_string(),
            session_id: "s".to_string(),
            run_id: None,
            created_at: Timestamp::new("2026-01-01T00:00:00"),
            current_node: None,
            next_node: None,
            execution_path: Vec::new(),
            data_buffer: Map::new(),
            accumulated_outputs: Map::new(),
            metrics_snapshot: Map::new(),
            is_clean: true,
            description: String::new(),
            extra: Map::new(),
        };
        let expected = "{\n  \"checkpoint_id\": \"cp_node_start_n1_20260101_000000\",\n  \"checkpoint_type\": \"node_start\",\n  \"session_id\": \"s\",\n  \"run_id\": null,\n  \"created_at\": \"2026-01-01T00:00:00\",\n  \"current_node\": null,\n  \"next_node\": null,\n  \"execution_path\": [],\n  \"data_buffer\": {},\n  \"accumulated_outputs\": {},\n  \"metrics_snapshot\": {},\n  \"is_clean\": true,\n  \"description\": \"\"\n}";
        let text = String::from_utf8(crate::jsonfmt::to_pydantic_json(&cp).unwrap()).unwrap();
        assert_eq!(text, expected);

        let mut index = CheckpointIndex::new("s");
        index.add_checkpoint(&cp);
        let expected = "{\n  \"session_id\": \"s\",\n  \"checkpoints\": [\n    {\n      \"checkpoint_id\": \"cp_node_start_n1_20260101_000000\",\n      \"checkpoint_type\": \"node_start\",\n      \"created_at\": \"2026-01-01T00:00:00\",\n      \"current_node\": null,\n      \"next_node\": null,\n      \"is_clean\": true,\n      \"description\": \"\"\n    }\n  ],\n  \"latest_checkpoint_id\": \"cp_node_start_n1_20260101_000000\",\n  \"total_checkpoints\": 1\n}";
        let text = String::from_utf8(crate::jsonfmt::to_pydantic_json(&index).unwrap()).unwrap();
        assert_eq!(text, expected);
    }
}
