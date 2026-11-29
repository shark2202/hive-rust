//! Decision ledger: runs, decisions, outcomes and problems.
//!
//! Trace: DATA-05. Parity: `framework/tracker/decision_tracker.py`,
//! `framework/schemas/{decision,run}.py`, and the run persistence in
//! `framework/storage/concurrent.py` (`runs/{run_id}.json` via
//! `model_dump_json(indent=2)`). Structural reference:
//! `go_hive/go-hive/internal/tracker/decision_tracker.go`.
//!
//! The ledger is a faithful port of the upstream API, which no production
//! caller currently drives (the graph host that owns run lifecycles is out of
//! scope). Do not present these runs as a complete audit chain, and do not add
//! synthetic no-op decisions to make it look alive.
//!
//! Async upstream methods (`end_run`) are synchronous here; the file is on disk
//! when the call returns.

use std::fmt::Display;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::Instant;

use serde::ser::SerializeMap;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Value};
use thiserror::Error;

use crate::pyjson;
use crate::timeutil::{Timestamp, duration_ms, random_hex8, random_hex32, run_timestamp};
use crate::trace::{set_trace_context, trace_value};

/// Errors constructing or using the decision ledger.
#[derive(Debug, Error)]
pub enum TrackerStoreError {
    /// An unwired ledger is a construction error (no silent cwd writes).
    #[error("tracker: decision storage path is required")]
    StorageRequired,
    /// A stream cannot record decisions without a shared ledger.
    #[error("tracker: stream decision runtime requires a storage backend")]
    StreamStorageRequired,
    /// A stream could not persist an ended run.
    #[error("{0}")]
    Ledger(String),
    /// Path-traversal-safe key rejection.
    #[error("{0}")]
    InvalidKey(String),
    /// Filesystem failure.
    #[error(transparent)]
    Io(#[from] std::io::Error),
    /// JSON failure.
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}

/// Type of decision an agent can make.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DecisionType {
    /// Which tool to use.
    ToolSelection,
    /// What parameters to pass.
    ParameterChoice,
    /// Which branch to take.
    PathChoice,
    /// How to format output.
    OutputFormat,
    /// How to handle failure.
    RetryStrategy,
    /// Whether to delegate to another node.
    Delegation,
    /// Whether to stop or continue.
    Termination,
    /// User-defined.
    #[default]
    Custom,
}

/// Status of a run.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RunStatus {
    /// In flight.
    #[default]
    Running,
    /// Reached its goal.
    Completed,
    /// Failed.
    Failed,
    /// Making no progress.
    Stuck,
    /// Cancelled.
    Cancelled,
}

impl RunStatus {
    /// Lowercase wire value.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Stuck => "stuck",
            Self::Cancelled => "cancelled",
        }
    }
}

fn default_confidence() -> f64 {
    0.5
}

/// One possible choice the agent could make.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DecisionOption {
    /// Option id.
    pub id: String,
    /// Human-readable description.
    pub description: String,
    /// `"tool_call"`, `"generate"`, `"delegate"`, ...
    pub action_type: String,
    /// Action parameters.
    #[serde(default)]
    pub action_params: Map<String, Value>,
    /// Why this might be good.
    #[serde(default)]
    pub pros: Vec<String>,
    /// Why this might be bad.
    #[serde(default)]
    pub cons: Vec<String>,
    /// Confidence (0–1).
    #[serde(default = "default_confidence")]
    pub confidence: f64,
    /// Unknown upstream fields (`extra = "allow"`).
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl DecisionOption {
    /// An option with upstream's defaults (`action_type = "unknown"`,
    /// `confidence = 0.5`, empty maps/lists).
    pub fn new(id: impl Into<String>, description: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            description: description.into(),
            action_type: "unknown".to_string(),
            action_params: Map::new(),
            pros: Vec::new(),
            cons: Vec::new(),
            confidence: default_confidence(),
            extra: Map::new(),
        }
    }
}

/// What actually happened when a decision was executed.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Outcome {
    /// Whether the action succeeded.
    pub success: bool,
    /// Actual output.
    #[serde(default)]
    pub result: Value,
    /// Error message if it failed.
    #[serde(default)]
    pub error: Option<String>,
    /// Side effects.
    #[serde(default)]
    pub state_changes: Map<String, Value>,
    /// Tokens consumed.
    #[serde(default)]
    pub tokens_used: i64,
    /// Latency in milliseconds.
    #[serde(default)]
    pub latency_ms: i64,
    /// Natural-language summary.
    #[serde(default)]
    pub summary: String,
    /// When the outcome landed.
    #[serde(default = "Timestamp::now")]
    pub timestamp: Timestamp,
    /// Unknown upstream fields.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// Post-hoc evaluation of a decision.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DecisionEvaluation {
    /// Did it move toward the goal?
    pub goal_aligned: bool,
    /// Alignment score (0–1).
    pub alignment_score: f64,
    /// Was there a better option?
    pub better_option_existed: bool,
    /// The better option id, if any.
    pub better_option_id: Option<String>,
    /// Why it was better.
    pub why_better: Option<String>,
    /// Outcome quality (0–1).
    pub outcome_quality: f64,
    /// Contributed to final success?
    pub contributed_to_success: Option<bool>,
    /// Explanation for Builder.
    pub explanation: String,
    /// Unknown upstream fields.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// The atomic unit of agent behavior that Builder analyzes.
#[derive(Clone, Debug, PartialEq)]
pub struct Decision {
    /// Decision id (`dec_N`).
    pub id: String,
    /// When the decision was made.
    pub timestamp: Timestamp,
    /// Node that made it.
    pub node_id: String,
    /// What the agent was trying to do.
    pub intent: String,
    /// Decision type.
    pub decision_type: DecisionType,
    /// Options considered.
    pub options: Vec<DecisionOption>,
    /// Chosen option id.
    pub chosen_option_id: String,
    /// Stated reasoning.
    pub reasoning: String,
    /// Active constraints.
    pub active_constraints: Vec<String>,
    /// Available input context.
    pub input_context: Map<String, Value>,
    /// Filled in after execution.
    pub outcome: Option<Outcome>,
    /// Evaluated later.
    pub evaluation: Option<DecisionEvaluation>,
    /// Unknown upstream fields.
    pub extra: Map<String, Value>,
}

impl Decision {
    /// The option matching `chosen_option_id`, if any (computed field).
    pub fn chosen_option(&self) -> Option<&DecisionOption> {
        self.options
            .iter()
            .find(|option| option.id == self.chosen_option_id)
    }

    /// `outcome is not None and outcome.success` (computed field).
    pub fn was_successful(&self) -> bool {
        self.outcome.as_ref().is_some_and(|outcome| outcome.success)
    }

    /// Evaluation result, falling back to success (computed field).
    pub fn was_good_decision(&self) -> bool {
        match &self.evaluation {
            None => self.was_successful(),
            Some(evaluation) => evaluation.goal_aligned && evaluation.outcome_quality > 0.5,
        }
    }
}

impl Serialize for Decision {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(None)?;
        map.serialize_entry("id", &self.id)?;
        map.serialize_entry("timestamp", &self.timestamp)?;
        map.serialize_entry("node_id", &self.node_id)?;
        map.serialize_entry("intent", &self.intent)?;
        map.serialize_entry("decision_type", &self.decision_type)?;
        map.serialize_entry("options", &self.options)?;
        map.serialize_entry("chosen_option_id", &self.chosen_option_id)?;
        map.serialize_entry("reasoning", &self.reasoning)?;
        map.serialize_entry("active_constraints", &self.active_constraints)?;
        map.serialize_entry("input_context", &self.input_context)?;
        map.serialize_entry("outcome", &self.outcome)?;
        map.serialize_entry("evaluation", &self.evaluation)?;
        for (key, value) in &self.extra {
            map.serialize_entry(key, value)?;
        }
        map.serialize_entry("chosen_option", &self.chosen_option())?;
        map.serialize_entry("was_successful", &self.was_successful())?;
        map.serialize_entry("was_good_decision", &self.was_good_decision())?;
        map.end()
    }
}

#[derive(Deserialize)]
struct DecisionWire {
    id: String,
    #[serde(default = "Timestamp::now")]
    timestamp: Timestamp,
    node_id: String,
    intent: String,
    #[serde(default)]
    decision_type: DecisionType,
    #[serde(default)]
    options: Vec<DecisionOption>,
    #[serde(default)]
    chosen_option_id: String,
    #[serde(default)]
    reasoning: String,
    #[serde(default)]
    active_constraints: Vec<String>,
    #[serde(default)]
    input_context: Map<String, Value>,
    #[serde(default)]
    outcome: Option<Outcome>,
    #[serde(default)]
    evaluation: Option<DecisionEvaluation>,
    #[serde(flatten)]
    extra: Map<String, Value>,
}

impl<'de> Deserialize<'de> for Decision {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let mut value = Value::deserialize(deserializer)?;
        if let Some(object) = value.as_object_mut() {
            object.remove("chosen_option");
            object.remove("was_successful");
            object.remove("was_good_decision");
        }
        let wire: DecisionWire = serde_json::from_value(value).map_err(serde::de::Error::custom)?;
        Ok(Self {
            id: wire.id,
            timestamp: wire.timestamp,
            node_id: wire.node_id,
            intent: wire.intent,
            decision_type: wire.decision_type,
            options: wire.options,
            chosen_option_id: wire.chosen_option_id,
            reasoning: wire.reasoning,
            active_constraints: wire.active_constraints,
            input_context: wire.input_context,
            outcome: wire.outcome,
            evaluation: wire.evaluation,
            extra: wire.extra,
        })
    }
}

/// A problem surfaced during a run.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Problem {
    /// Problem id (`prob_N`).
    pub id: String,
    /// `critical`, `warning` or `minor`.
    pub severity: String,
    /// What went wrong.
    pub description: String,
    /// Why, if known.
    #[serde(default)]
    pub root_cause: Option<String>,
    /// Which decision caused it, if known.
    #[serde(default)]
    pub decision_id: Option<String>,
    /// When it was reported.
    #[serde(default = "Timestamp::now")]
    pub timestamp: Timestamp,
    /// Suggested fix, if known.
    #[serde(default)]
    pub suggested_fix: Option<String>,
    /// Unknown upstream fields.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// Quantitative metrics about a run.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RunMetrics {
    /// Total decisions.
    pub total_decisions: i64,
    /// Successful decisions.
    pub successful_decisions: i64,
    /// Failed decisions.
    pub failed_decisions: i64,
    /// Tokens consumed.
    pub total_tokens: i64,
    /// Latency accumulated.
    pub total_latency_ms: i64,
    /// Nodes executed, first-seen order.
    pub nodes_executed: Vec<String>,
    /// Edges traversed.
    pub edges_traversed: Vec<String>,
    /// Unknown upstream fields.
    pub extra: Map<String, Value>,
}

impl RunMetrics {
    /// `successful / total`, or 0.0 when no decisions were made.
    pub fn success_rate(&self) -> f64 {
        if self.total_decisions == 0 {
            return 0.0;
        }
        self.successful_decisions as f64 / self.total_decisions as f64
    }
}

impl Serialize for RunMetrics {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(None)?;
        map.serialize_entry("total_decisions", &self.total_decisions)?;
        map.serialize_entry("successful_decisions", &self.successful_decisions)?;
        map.serialize_entry("failed_decisions", &self.failed_decisions)?;
        map.serialize_entry("total_tokens", &self.total_tokens)?;
        map.serialize_entry("total_latency_ms", &self.total_latency_ms)?;
        map.serialize_entry("nodes_executed", &self.nodes_executed)?;
        map.serialize_entry("edges_traversed", &self.edges_traversed)?;
        for (key, value) in &self.extra {
            map.serialize_entry(key, value)?;
        }
        map.serialize_entry("success_rate", &self.success_rate())?;
        map.end()
    }
}

#[derive(Deserialize)]
struct RunMetricsWire {
    #[serde(default)]
    total_decisions: i64,
    #[serde(default)]
    successful_decisions: i64,
    #[serde(default)]
    failed_decisions: i64,
    #[serde(default)]
    total_tokens: i64,
    #[serde(default)]
    total_latency_ms: i64,
    #[serde(default)]
    nodes_executed: Vec<String>,
    #[serde(default)]
    edges_traversed: Vec<String>,
    #[serde(flatten)]
    extra: Map<String, Value>,
}

impl<'de> Deserialize<'de> for RunMetrics {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let mut value = Value::deserialize(deserializer)?;
        if let Some(object) = value.as_object_mut() {
            object.remove("success_rate");
        }
        let wire: RunMetricsWire =
            serde_json::from_value(value).map_err(serde::de::Error::custom)?;
        Ok(Self {
            total_decisions: wire.total_decisions,
            successful_decisions: wire.successful_decisions,
            failed_decisions: wire.failed_decisions,
            total_tokens: wire.total_tokens,
            total_latency_ms: wire.total_latency_ms,
            nodes_executed: wire.nodes_executed,
            edges_traversed: wire.edges_traversed,
            extra: wire.extra,
        })
    }
}

/// A complete execution of an agent graph.
#[derive(Clone, Debug, PartialEq)]
pub struct Run {
    /// Run id.
    pub id: String,
    /// Goal id.
    pub goal_id: String,
    /// When it started.
    pub started_at: Timestamp,
    /// Status.
    pub status: RunStatus,
    /// When it completed.
    pub completed_at: Option<Timestamp>,
    /// Decisions made.
    pub decisions: Vec<Decision>,
    /// Problems reported.
    pub problems: Vec<Problem>,
    /// Metrics.
    pub metrics: RunMetrics,
    /// Narrative (generated at end when empty).
    pub narrative: String,
    /// Goal description.
    pub goal_description: String,
    /// Initial input.
    pub input_data: Map<String, Value>,
    /// Final output.
    pub output_data: Map<String, Value>,
    /// Unknown upstream fields.
    pub extra: Map<String, Value>,
}

impl Run {
    /// A running run with the given id.
    pub fn new_with_id(
        id: impl Into<String>,
        goal_id: impl Into<String>,
        goal_description: impl Into<String>,
        input_data: Option<Map<String, Value>>,
    ) -> Self {
        Self {
            id: id.into(),
            goal_id: goal_id.into(),
            started_at: Timestamp::now(),
            status: RunStatus::Running,
            completed_at: None,
            decisions: Vec::new(),
            problems: Vec::new(),
            metrics: RunMetrics::default(),
            narrative: String::new(),
            goal_description: goal_description.into(),
            input_data: input_data.unwrap_or_default(),
            output_data: Map::new(),
            extra: Map::new(),
        }
    }

    /// A running run with a generated id (`run_<ts>_<8 hex>`).
    pub fn new(
        goal_id: impl Into<String>,
        goal_description: impl Into<String>,
        input_data: Option<Map<String, Value>>,
    ) -> Self {
        let id = format!("run_{}_{}", run_timestamp(), random_hex8());
        Self::new_with_id(id, goal_id, goal_description, input_data)
    }

    /// Append a decision and update metrics/nodes.
    pub fn add_decision(&mut self, decision: Decision) {
        if !self.metrics.nodes_executed.contains(&decision.node_id) {
            self.metrics.nodes_executed.push(decision.node_id.clone());
        }
        self.decisions.push(decision);
        self.metrics.total_decisions += 1;
    }

    /// Attach an outcome to the first decision with `decision_id`.
    pub fn record_outcome(&mut self, decision_id: &str, outcome: Outcome) {
        for decision in &mut self.decisions {
            if decision.id != decision_id {
                continue;
            }
            decision.outcome = Some(outcome);
            if decision.was_successful() {
                self.metrics.successful_decisions += 1;
            } else {
                self.metrics.failed_decisions += 1;
            }
            if let Some(recorded) = &decision.outcome {
                self.metrics.total_tokens += recorded.tokens_used;
                self.metrics.total_latency_ms += recorded.latency_ms;
            }
            break;
        }
    }

    /// Append a problem and return its id.
    pub fn add_problem(
        &mut self,
        severity: impl Into<String>,
        description: impl Into<String>,
        decision_id: Option<String>,
        root_cause: Option<String>,
        suggested_fix: Option<String>,
    ) -> String {
        let id = format!("prob_{}", self.problems.len());
        self.problems.push(Problem {
            id: id.clone(),
            severity: severity.into(),
            description: description.into(),
            root_cause,
            decision_id,
            timestamp: Timestamp::now(),
            suggested_fix,
            extra: Map::new(),
        });
        id
    }

    /// Mark the run complete (`complete`), generating a narrative when empty.
    pub fn complete(&mut self, status: RunStatus, narrative: &str) {
        self.status = status;
        self.completed_at = Some(Timestamp::now());
        self.narrative = if narrative.is_empty() {
            self.generate_narrative()
        } else {
            narrative.to_string()
        };
    }

    fn generate_narrative(&self) -> String {
        let mut parts = Vec::new();
        let status_text = if self.status == RunStatus::Completed {
            "completed successfully"
        } else {
            "failed"
        };
        parts.push(format!("Run {status_text}."));
        parts.push(format!(
            "Made {} decisions: {} succeeded, {} failed.",
            self.metrics.total_decisions,
            self.metrics.successful_decisions,
            self.metrics.failed_decisions
        ));
        let critical: Vec<&str> = self
            .problems
            .iter()
            .filter(|problem| problem.severity == "critical")
            .map(|problem| problem.description.as_str())
            .collect();
        if !critical.is_empty() {
            parts.push(format!("Critical issues: {}", critical.join(", ")));
        }
        let warnings: Vec<&str> = self
            .problems
            .iter()
            .filter(|problem| problem.severity == "warning")
            .map(|problem| problem.description.as_str())
            .collect();
        if !warnings.is_empty() {
            parts.push(format!("Warnings: {}", warnings.join(", ")));
        }
        let failed: Vec<&str> = self
            .decisions
            .iter()
            .filter(|decision| !decision.was_successful())
            .take(3)
            .map(|decision| decision.intent.as_str())
            .collect();
        if !failed.is_empty() {
            parts.push(format!("Failed on: {}", failed.join(", ")));
        }
        parts.join(" ")
    }

    /// `(completed_at - started_at)` in milliseconds, truncated.
    pub fn duration_ms(&self) -> i64 {
        duration_ms(
            self.started_at.as_str(),
            self.completed_at.as_ref().map(Timestamp::as_str),
        )
    }
}

impl Serialize for Run {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(None)?;
        map.serialize_entry("id", &self.id)?;
        map.serialize_entry("goal_id", &self.goal_id)?;
        map.serialize_entry("started_at", &self.started_at)?;
        map.serialize_entry("status", &self.status)?;
        map.serialize_entry("completed_at", &self.completed_at)?;
        map.serialize_entry("decisions", &self.decisions)?;
        map.serialize_entry("problems", &self.problems)?;
        map.serialize_entry("metrics", &self.metrics)?;
        map.serialize_entry("narrative", &self.narrative)?;
        map.serialize_entry("goal_description", &self.goal_description)?;
        map.serialize_entry("input_data", &self.input_data)?;
        map.serialize_entry("output_data", &self.output_data)?;
        for (key, value) in &self.extra {
            map.serialize_entry(key, value)?;
        }
        map.serialize_entry("duration_ms", &self.duration_ms())?;
        map.end()
    }
}

#[derive(Deserialize)]
struct RunWire {
    id: String,
    #[serde(default)]
    goal_id: String,
    #[serde(default = "Timestamp::now")]
    started_at: Timestamp,
    #[serde(default)]
    status: RunStatus,
    #[serde(default)]
    completed_at: Option<Timestamp>,
    #[serde(default)]
    decisions: Vec<Decision>,
    #[serde(default)]
    problems: Vec<Problem>,
    #[serde(default)]
    metrics: RunMetrics,
    #[serde(default)]
    narrative: String,
    #[serde(default)]
    goal_description: String,
    #[serde(default)]
    input_data: Map<String, Value>,
    #[serde(default)]
    output_data: Map<String, Value>,
    #[serde(flatten)]
    extra: Map<String, Value>,
}

impl<'de> Deserialize<'de> for Run {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let mut value = Value::deserialize(deserializer)?;
        if let Some(object) = value.as_object_mut() {
            object.remove("duration_ms");
        }
        let wire: RunWire = serde_json::from_value(value).map_err(serde::de::Error::custom)?;
        Ok(Self {
            id: wire.id,
            goal_id: wire.goal_id,
            started_at: wire.started_at,
            status: wire.status,
            completed_at: wire.completed_at,
            decisions: wire.decisions,
            problems: wire.problems,
            metrics: wire.metrics,
            narrative: wire.narrative,
            goal_description: wire.goal_description,
            input_data: wire.input_data,
            output_data: wire.output_data,
            extra: wire.extra,
        })
    }
}

/// Persists runs as `{base}/runs/{run_id}.json`.
#[derive(Clone, Debug)]
pub struct RunStore {
    base_path: PathBuf,
}

impl RunStore {
    /// Open (creating when missing) the ledger root. An empty path is a
    /// construction error so runs cannot land in an unrelated working
    /// directory.
    pub fn new(base_path: &Path) -> Result<Self, TrackerStoreError> {
        if base_path.to_string_lossy().trim().is_empty() {
            return Err(TrackerStoreError::StorageRequired);
        }
        fs::create_dir_all(base_path)?;
        Ok(Self {
            base_path: base_path.to_path_buf(),
        })
    }

    /// The ledger root.
    pub fn base_path(&self) -> &Path {
        &self.base_path
    }

    /// `ConcurrentStorage._validate_key`: reject separators, traversal,
    /// absolute paths, NUL and dangerous characters.
    pub fn validate_key(key: &str) -> Result<(), TrackerStoreError> {
        let invalid = |reason: &str| {
            TrackerStoreError::InvalidKey(format!("Invalid key format: {reason} in '{key}'"))
        };
        if key.trim().is_empty() {
            return Err(TrackerStoreError::InvalidKey(
                "Key cannot be empty".to_string(),
            ));
        }
        if key.contains('/') || key.contains('\\') {
            return Err(invalid("path separators not allowed"));
        }
        if key.contains("..") || key.starts_with('.') {
            return Err(invalid("path traversal detected"));
        }
        let bytes = key.as_bytes();
        if key.starts_with('/') || (bytes.len() > 1 && bytes[1] == b':') {
            return Err(invalid("absolute paths not allowed"));
        }
        if key.contains('\0') {
            return Err(TrackerStoreError::InvalidKey(
                "Invalid key format: null bytes not allowed".to_string(),
            ));
        }
        if key
            .chars()
            .any(|ch| matches!(ch, '<' | '>' | '|' | '&' | '$' | '`' | '\'' | '"'))
        {
            return Err(invalid("contains dangerous characters"));
        }
        Ok(())
    }

    /// Persist a run atomically as pretty JSON (`model_dump_json(indent=2)`).
    pub fn save_run_sync(&self, run: &Run) -> Result<(), TrackerStoreError> {
        Self::validate_key(&run.id)?;
        let runs_dir = self.base_path.join("runs");
        fs::create_dir_all(&runs_dir)?;
        let path = runs_dir.join(format!("{}.json", run.id));
        let content = serde_json::to_string_pretty(run)?;
        atomic_write(&path, &content)?;
        Ok(())
    }

    /// Load a run, or `None` when the file does not exist.
    pub fn load_run_sync(&self, run_id: &str) -> Result<Option<Run>, TrackerStoreError> {
        Self::validate_key(run_id)?;
        let path = self.base_path.join("runs").join(format!("{run_id}.json"));
        if !path.exists() {
            return Ok(None);
        }
        let text = fs::read_to_string(path)?;
        Ok(Some(serde_json::from_str(&text)?))
    }
}

fn atomic_write(path: &Path, content: &str) -> std::io::Result<()> {
    let file_name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let temp = path.with_file_name(format!(".{file_name}.{}.tmp", random_hex8()));
    fs::write(&temp, content)?;
    match fs::rename(&temp, path) {
        Ok(()) => Ok(()),
        Err(error) => {
            let _ = fs::remove_file(&temp);
            Err(error)
        }
    }
}

/// Option input for [`DecisionTracker::decide`]. The explicit `Option<f64>`
/// confidence distinguishes "unset" (0.5) from an explicit 0.
#[derive(Clone, Debug, Default)]
pub struct DecisionOptionInput {
    /// Option id.
    pub id: String,
    /// Description.
    pub description: String,
    /// Action type; empty becomes `"unknown"`.
    pub action_type: String,
    /// Action parameters.
    pub action_params: Map<String, Value>,
    /// Pros.
    pub pros: Vec<String>,
    /// Cons.
    pub cons: Vec<String>,
    /// Confidence override.
    pub confidence: Option<f64>,
}

impl DecisionOptionInput {
    /// Minimal option (`action_type` defaults to `"unknown"`).
    pub fn new(id: impl Into<String>, description: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            description: description.into(),
            ..Self::default()
        }
    }

    fn into_model(self) -> DecisionOption {
        DecisionOption {
            id: self.id,
            description: self.description,
            action_type: if self.action_type.is_empty() {
                "unknown".to_string()
            } else {
                self.action_type
            },
            action_params: self.action_params,
            pros: self.pros,
            cons: self.cons,
            confidence: self.confidence.unwrap_or_else(default_confidence),
            extra: Map::new(),
        }
    }
}

/// Optional arguments for `decide`.
#[derive(Clone, Debug, Default)]
pub struct DecisionParams {
    /// Node override.
    pub node_id: Option<String>,
    /// Decision type (default `custom`).
    pub decision_type: DecisionType,
    /// Active constraints.
    pub constraints: Vec<String>,
    /// Input context.
    pub context: Map<String, Value>,
}

/// Arguments for `record_outcome`.
#[derive(Clone, Debug, Default)]
pub struct OutcomeRecord {
    /// Target decision id.
    pub decision_id: String,
    /// Whether the action succeeded.
    pub success: bool,
    /// Actual result.
    pub result: Value,
    /// Error message if failed.
    pub error: Option<String>,
    /// Summary.
    pub summary: String,
    /// State changes.
    pub state_changes: Map<String, Value>,
    /// Tokens consumed.
    pub tokens_used: i64,
    /// Latency.
    pub latency_ms: i64,
}

/// Arguments for `report_problem`.
#[derive(Clone, Debug, Default)]
pub struct ProblemReport {
    /// `critical`, `warning` or `minor`.
    pub severity: String,
    /// What went wrong.
    pub description: String,
    /// Linked decision.
    pub decision_id: Option<String>,
    /// Root cause.
    pub root_cause: Option<String>,
    /// Suggested fix.
    pub suggested_fix: Option<String>,
}

pub(crate) fn build_decision(
    run: &Run,
    intent: &str,
    options: Vec<DecisionOptionInput>,
    chosen: &str,
    reasoning: &str,
    node_id: &str,
    params: DecisionParams,
) -> Decision {
    Decision {
        id: format!("dec_{}", run.decisions.len()),
        timestamp: Timestamp::now(),
        node_id: node_id.to_string(),
        intent: intent.to_string(),
        decision_type: params.decision_type,
        options: options
            .into_iter()
            .map(DecisionOptionInput::into_model)
            .collect(),
        chosen_option_id: chosen.to_string(),
        reasoning: reasoning.to_string(),
        active_constraints: params.constraints,
        input_context: params.context,
        outcome: None,
        evaluation: None,
        extra: Map::new(),
    }
}

pub(crate) fn build_outcome(record: OutcomeRecord) -> Outcome {
    Outcome {
        success: record.success,
        result: record.result,
        error: record.error,
        state_changes: record.state_changes,
        tokens_used: record.tokens_used,
        latency_ms: record.latency_ms,
        summary: record.summary,
        timestamp: Timestamp::now(),
        extra: Map::new(),
    }
}

fn lock_state(inner: &Mutex<TrackerState>) -> MutexGuard<'_, TrackerState> {
    inner
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[derive(Debug)]
struct TrackerState {
    storage: RunStore,
    current: Option<Run>,
    node: String,
}
/// The single-run decision ledger an agent records through.
#[derive(Debug)]
pub struct DecisionTracker {
    inner: Mutex<TrackerState>,
}

impl DecisionTracker {
    /// Open the ledger at `storage_path`, creating the directory if missing.
    pub fn new(storage_path: &Path) -> Result<Self, TrackerStoreError> {
        Ok(Self::new_with_store(RunStore::new(storage_path)?))
    }

    /// Bind a tracker to an existing ledger backend.
    pub fn new_with_store(storage: RunStore) -> Self {
        Self {
            inner: Mutex::new(TrackerState {
                storage,
                current: None,
                node: "unknown".to_string(),
            }),
        }
    }

    /// The ledger backend.
    pub fn storage(&self) -> RunStore {
        lock_state(&self.inner).storage.clone()
    }

    /// Upstream's empty execution id: a single-run tracker is not bound to a
    /// stream.
    pub fn execution_id(&self) -> &'static str {
        ""
    }

    /// Open a new run and return its id.
    pub fn start_run(
        &self,
        goal_id: &str,
        goal_description: &str,
        input_data: Option<Map<String, Value>>,
    ) -> String {
        let run = Run::new(goal_id, goal_description, input_data);
        let trace_id = random_hex32();
        let execution_id = random_hex32();
        set_trace_context(&[
            ("trace_id", trace_id.as_str()),
            ("execution_id", execution_id.as_str()),
            ("goal_id", goal_id),
        ]);
        let id = run.id.clone();
        lock_state(&self.inner).current = Some(run);
        id
    }

    /// Complete the current run, persist it, and clear the slot.
    ///
    /// A save failure keeps the run current so a caller can retry (upstream
    /// clears the field only after `save_run_sync` returns).
    pub fn end_run(
        &self,
        success: bool,
        narrative: &str,
        output_data: Option<Map<String, Value>>,
    ) -> Result<(), TrackerStoreError> {
        let mut state = lock_state(&self.inner);
        let Some(mut run) = state.current.take() else {
            return Ok(());
        };
        let status = if success {
            RunStatus::Completed
        } else {
            RunStatus::Failed
        };
        run.output_data = output_data.unwrap_or_default();
        run.complete(status, narrative);
        match state.storage.save_run_sync(&run) {
            Ok(()) => Ok(()),
            Err(error) => {
                state.current = Some(run);
                Err(error)
            }
        }
    }

    /// Set the node context subsequent decisions inherit.
    pub fn set_node(&self, node_id: &str) {
        lock_state(&self.inner).node = node_id.to_string();
    }

    /// The in-flight run, if any.
    pub fn current_run(&self) -> Option<Run> {
        lock_state(&self.inner).current.clone()
    }

    /// Record a decision and return its id (empty when no run is open).
    pub fn decide(
        &self,
        intent: &str,
        options: Vec<DecisionOptionInput>,
        chosen: &str,
        reasoning: &str,
        params: DecisionParams,
    ) -> String {
        let mut state = lock_state(&self.inner);
        let state_node = state.node.clone();
        let Some(run) = state.current.as_mut() else {
            return String::new();
        };
        let node_id = params
            .node_id
            .clone()
            .filter(|node| !node.is_empty())
            .unwrap_or(state_node);
        let node_id = if node_id.is_empty() {
            "unknown".to_string()
        } else {
            node_id
        };
        let decision = build_decision(run, intent, options, chosen, reasoning, &node_id, params);
        let id = decision.id.clone();
        run.add_decision(decision);
        id
    }

    /// Attach the outcome of a decision (no-op for an unknown id or ended run).
    pub fn record_outcome(&self, record: OutcomeRecord) {
        let mut state = lock_state(&self.inner);
        let Some(run) = state.current.as_mut() else {
            return;
        };
        let decision_id = record.decision_id.clone();
        run.record_outcome(&decision_id, build_outcome(record));
    }

    /// Append a problem and return its id (empty when no run is open).
    pub fn report_problem(&self, report: ProblemReport) -> String {
        let mut state = lock_state(&self.inner);
        let Some(run) = state.current.as_mut() else {
            return String::new();
        };
        run.add_problem(
            report.severity,
            report.description,
            report.decision_id,
            report.root_cause,
            report.suggested_fix,
        )
    }

    /// Record a decision, run it, and record its outcome.
    pub fn decide_and_execute<E: Display>(
        &self,
        intent: &str,
        options: Vec<DecisionOptionInput>,
        chosen: &str,
        reasoning: &str,
        params: DecisionParams,
        executor: impl FnOnce() -> Result<Value, E>,
    ) -> (String, Result<Value, E>) {
        let decision_id = self.decide(intent, options, chosen, reasoning, params);
        let start = Instant::now();
        let result = executor();
        let latency_ms = start.elapsed().as_millis() as i64;
        match result {
            Ok(value) => {
                self.record_outcome(OutcomeRecord {
                    decision_id: decision_id.clone(),
                    success: true,
                    result: value.clone(),
                    latency_ms,
                    ..OutcomeRecord::default()
                });
                (decision_id, Ok(value))
            }
            Err(error) => {
                self.record_outcome(OutcomeRecord {
                    decision_id: decision_id.clone(),
                    success: false,
                    error: Some(error.to_string()),
                    latency_ms,
                    ..OutcomeRecord::default()
                });
                (decision_id, Err(error))
            }
        }
    }

    /// Record a single-action decision.
    pub fn quick_decision(
        &self,
        intent: &str,
        action: &str,
        reasoning: &str,
        node_id: Option<&str>,
    ) -> String {
        let mut option = DecisionOptionInput::new("action", action);
        option.action_type = "execute".to_string();
        self.decide(
            intent,
            vec![option],
            "action",
            reasoning,
            DecisionParams {
                node_id: node_id.map(str::to_string),
                ..DecisionParams::default()
            },
        )
    }
}

/// The current trace id (`""` when unset) — exported for stream/runtime logs.
pub fn current_trace_id() -> String {
    trace_value("trace_id")
}

/// The current execution id (`""` when unset).
pub fn current_execution_id() -> String {
    trace_value("execution_id")
}

/// Pretty ledger JSON for a run (used in tests and callers that need bytes).
pub fn run_json(run: &Run) -> String {
    pyjson::pretty(&serde_json::to_value(run).unwrap_or(Value::Null))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tempfile::TempDir;

    fn tracker() -> (TempDir, DecisionTracker) {
        let temp = TempDir::new().unwrap_or_else(|error| panic!("temp: {error}"));
        let tracker =
            DecisionTracker::new(temp.path()).unwrap_or_else(|error| panic!("tracker: {error}"));
        (temp, tracker)
    }

    fn two_options() -> Vec<DecisionOptionInput> {
        vec![
            DecisionOptionInput::new("hello", "Say hello"),
            DecisionOptionInput::new("hi", "Say hi"),
        ]
    }

    // Parity: core/tests/test_runtime.py::TestRuntimeBasics.test_start_and_end_run
    #[test]
    fn start_and_end_run_persists_status() {
        let (temp, tracker) = tracker();
        let run_id = tracker.start_run("test_goal", "Test goal description", Some(Map::new()));
        assert!(run_id.starts_with("run_"));
        let run = tracker.current_run().unwrap_or_else(|| panic!("run"));
        assert_eq!(run.goal_id, "test_goal");
        assert_eq!(run.goal_description, "Test goal description");
        assert_eq!(run.status, RunStatus::Running);
        assert!(run.completed_at.is_none());

        tracker
            .end_run(true, "Test completed", None)
            .unwrap_or_else(|error| panic!("end: {error}"));
        assert!(tracker.current_run().is_none());
        let loaded = RunStore::new(temp.path())
            .unwrap_or_else(|error| panic!("store: {error}"))
            .load_run_sync(&run_id)
            .unwrap_or_else(|error| panic!("load: {error}"))
            .unwrap_or_else(|| panic!("missing run file"));
        assert_eq!(loaded.status, RunStatus::Completed);
        assert_eq!(loaded.narrative, "Test completed");
    }

    // Parity: core/tests/test_runtime.py::TestRuntimeBasics.test_end_without_start_is_graceful
    #[test]
    fn end_without_start_is_graceful() {
        let (_temp, tracker) = tracker();
        assert!(tracker.end_run(true, "", None).is_ok());
        assert!(tracker.current_run().is_none());
    }

    // Parity-exempt: Go constructor guard (upstream would mkdir "").
    #[test]
    fn empty_storage_path_is_rejected() {
        for path in ["", "   "] {
            assert!(matches!(
                DecisionTracker::new(Path::new(path)),
                Err(TrackerStoreError::StorageRequired)
            ));
        }
    }

    // Parity: core/tests/test_runtime.py::TestDecisionRecording.test_basic_decision
    #[test]
    fn basic_decision_defaults_and_numbering() {
        let (_temp, tracker) = tracker();
        tracker.start_run("test_goal", "Test", None);
        let decision_id = tracker.decide(
            "Choose a greeting",
            two_options(),
            "hello",
            "More formal",
            DecisionParams::default(),
        );
        assert_eq!(decision_id, "dec_0");
        let run = tracker.current_run().unwrap_or_else(|| panic!("run"));
        assert_eq!(run.decisions.len(), 1);
        let decision = &run.decisions[0];
        assert_eq!(decision.intent, "Choose a greeting");
        assert_eq!(decision.chosen_option_id, "hello");
        assert_eq!(decision.options[0].action_type, "unknown");
        assert!((decision.options[0].confidence - 0.5).abs() < f64::EPSILON);
        assert_eq!(decision.node_id, "unknown");
        assert_eq!(run.metrics.total_decisions, 1);
        assert_eq!(run.metrics.nodes_executed, vec!["unknown"]);

        let next = tracker.decide("second", Vec::new(), "", "", DecisionParams::default());
        assert_eq!(next, "dec_1");
    }

    // Parity-exempt: pins the explicit-zero confidence edge.
    #[test]
    fn explicit_zero_confidence_is_kept() {
        let (_temp, tracker) = tracker();
        tracker.start_run("test_goal", "Test", None);
        let mut option = DecisionOptionInput::new("a", "A");
        option.confidence = Some(0.0);
        tracker.decide("zero", vec![option], "a", "test", DecisionParams::default());
        let confidence = tracker
            .current_run()
            .unwrap_or_else(|| panic!("run"))
            .decisions[0]
            .options[0]
            .confidence;
        assert!(confidence.abs() < f64::EPSILON);
    }

    // Parity: core/tests/test_runtime.py::TestDecisionRecording.test_decision_without_run_is_graceful
    #[test]
    fn decision_without_run_returns_empty() {
        let (_temp, tracker) = tracker();
        assert_eq!(
            tracker.decide(
                "Test",
                two_options(),
                "a",
                "test",
                DecisionParams::default()
            ),
            ""
        );
    }

    // Parity: core/tests/test_runtime.py::TestDecisionRecording.test_decision_with_node_context
    #[test]
    fn decision_node_context_and_override() {
        let (_temp, tracker) = tracker();
        tracker.start_run("test_goal", "Test", None);
        tracker.set_node("search-node");
        tracker.decide(
            "Search query",
            vec![DecisionOptionInput::new("web", "Web search")],
            "web",
            "Need web results",
            DecisionParams::default(),
        );
        let run = tracker.current_run().unwrap_or_else(|| panic!("run"));
        assert_eq!(run.decisions[0].node_id, "search-node");
        tracker.decide(
            "Explicit",
            vec![DecisionOptionInput::new("x", "X")],
            "x",
            "override",
            DecisionParams {
                node_id: Some("explicit-node".to_string()),
                ..DecisionParams::default()
            },
        );
        assert_eq!(
            tracker
                .current_run()
                .unwrap_or_else(|| panic!("run"))
                .decisions[1]
                .node_id,
            "explicit-node"
        );
    }

    // Parity: core/tests/test_runtime.py::TestDecisionRecording.test_decision_type
    #[test]
    fn decision_type_constraints_and_context() {
        let (_temp, tracker) = tracker();
        tracker.start_run("test_goal", "Test", None);
        let mut context = Map::new();
        context.insert("query".to_string(), json!("fresh"));
        tracker.decide(
            "Which tool to use",
            vec![
                DecisionOptionInput::new("search", "Use search API"),
                DecisionOptionInput::new("cache", "Use cached data"),
            ],
            "search",
            "Need fresh data",
            DecisionParams {
                decision_type: DecisionType::ToolSelection,
                constraints: vec!["must cite".to_string()],
                context,
                ..DecisionParams::default()
            },
        );
        let decision = &tracker
            .current_run()
            .unwrap_or_else(|| panic!("run"))
            .decisions[0];
        assert_eq!(decision.decision_type, DecisionType::ToolSelection);
        assert_eq!(decision.active_constraints, vec!["must cite"]);
        assert_eq!(decision.input_context["query"], "fresh");
    }

    // Parity: core/tests/test_runtime.py::TestOutcomeRecording.test_record_successful_outcome
    #[test]
    fn successful_outcome_updates_metrics() {
        let (_temp, tracker) = tracker();
        tracker.start_run("test_goal", "Test", None);
        let decision_id = tracker.decide(
            "Test action",
            vec![DecisionOptionInput::new("a", "Action A")],
            "a",
            "Test",
            DecisionParams::default(),
        );
        tracker.record_outcome(OutcomeRecord {
            decision_id: decision_id.clone(),
            success: true,
            result: json!({"data": "success"}),
            summary: "Action completed successfully".to_string(),
            tokens_used: 100,
            latency_ms: 50,
            ..OutcomeRecord::default()
        });
        let run = tracker.current_run().unwrap_or_else(|| panic!("run"));
        let decision = &run.decisions[0];
        assert!(decision.was_successful());
        assert_eq!(
            decision
                .outcome
                .as_ref()
                .and_then(|outcome| outcome.result.get("data")),
            Some(&json!("success"))
        );
        assert_eq!(run.metrics.successful_decisions, 1);
        assert_eq!(run.metrics.total_tokens, 100);
        assert_eq!(run.metrics.total_latency_ms, 50);
    }

    // Parity: core/tests/test_runtime.py::TestOutcomeRecording.test_record_failed_outcome
    #[test]
    fn failed_outcome_records_error() {
        let (_temp, tracker) = tracker();
        tracker.start_run("test_goal", "Test", None);
        let decision_id = tracker.decide(
            "Test action",
            vec![DecisionOptionInput::new("a", "Action A")],
            "a",
            "Test",
            DecisionParams::default(),
        );
        tracker.record_outcome(OutcomeRecord {
            decision_id,
            success: false,
            error: Some("API rate limited".to_string()),
            ..OutcomeRecord::default()
        });
        let run = tracker.current_run().unwrap_or_else(|| panic!("run"));
        let decision = &run.decisions[0];
        assert!(!decision.was_successful());
        assert_eq!(
            decision
                .outcome
                .as_ref()
                .and_then(|outcome| outcome.error.as_deref()),
            Some("API rate limited")
        );
        assert_eq!(run.metrics.failed_decisions, 1);
    }

    // Parity: core/tests/test_runtime.py::TestOutcomeRecording.test_metrics_updated_on_outcome
    #[test]
    fn metrics_and_success_rate() {
        let (_temp, tracker) = tracker();
        tracker.start_run("test_goal", "Test", None);
        let first = tracker.decide(
            "Action 1",
            vec![DecisionOptionInput::new("a", "A")],
            "a",
            "Test",
            DecisionParams::default(),
        );
        tracker.record_outcome(OutcomeRecord {
            decision_id: first,
            success: true,
            tokens_used: 100,
            ..OutcomeRecord::default()
        });
        let second = tracker.decide(
            "Action 2",
            vec![DecisionOptionInput::new("b", "B")],
            "b",
            "Test",
            DecisionParams::default(),
        );
        tracker.record_outcome(OutcomeRecord {
            decision_id: second,
            success: false,
            ..OutcomeRecord::default()
        });
        let metrics = tracker
            .current_run()
            .unwrap_or_else(|| panic!("run"))
            .metrics;
        assert_eq!(metrics.total_decisions, 2);
        assert_eq!(metrics.successful_decisions, 1);
        assert_eq!(metrics.failed_decisions, 1);
        assert!((metrics.success_rate() - 0.5).abs() < f64::EPSILON);
    }

    // Parity: core/tests/test_runtime.py::TestProblemReporting.test_report_problem
    #[test]
    fn problems_get_sequential_ids_and_optional_fields() {
        let (_temp, tracker) = tracker();
        tracker.start_run("test_goal", "Test", None);
        let problem_id = tracker.report_problem(ProblemReport {
            severity: "critical".to_string(),
            description: "API is unavailable".to_string(),
            root_cause: Some("Service outage".to_string()),
            suggested_fix: Some("Implement fallback".to_string()),
            ..ProblemReport::default()
        });
        assert_eq!(problem_id, "prob_0");
        let run = tracker.current_run().unwrap_or_else(|| panic!("run"));
        assert_eq!(run.problems[0].severity, "critical");
        assert_eq!(
            run.problems[0].root_cause.as_deref(),
            Some("Service outage")
        );
        assert_eq!(
            tracker.report_problem(ProblemReport {
                severity: "warning".to_string(),
                description: "second".to_string(),
                ..ProblemReport::default()
            }),
            "prob_1"
        );
    }

    // Parity: core/tests/test_runtime.py::TestConvenienceMethods.test_quick_decision
    #[test]
    fn quick_decision_uses_action_option() {
        let (_temp, tracker) = tracker();
        tracker.start_run("test_goal", "Test", None);
        tracker.quick_decision("Log message", "Write to stdout", "Standard logging", None);
        let decision = &tracker
            .current_run()
            .unwrap_or_else(|| panic!("run"))
            .decisions[0];
        assert_eq!(decision.options[0].id, "action");
        assert_eq!(decision.options[0].description, "Write to stdout");
        assert_eq!(decision.options[0].action_type, "execute");
    }

    // Parity: core/tests/test_runtime.py::TestConvenienceMethods.test_decide_and_execute_success
    #[test]
    fn decide_and_execute_records_success_and_failure() {
        let (_temp, tracker) = tracker();
        tracker.start_run("test_goal", "Test", None);
        let (decision_id, result) = tracker.decide_and_execute(
            "Compute value",
            vec![DecisionOptionInput::new("compute", "Run computation")],
            "compute",
            "Need the value",
            DecisionParams::default(),
            || Ok::<_, String>(json!({"computed": 42})),
        );
        assert_eq!(decision_id, "dec_0");
        assert_eq!(result.unwrap_or(Value::Null)["computed"], 42);
        assert!(
            tracker
                .current_run()
                .unwrap_or_else(|| panic!("run"))
                .decisions[0]
                .was_successful()
        );

        let (_, failed) = tracker.decide_and_execute(
            "Failing action",
            vec![DecisionOptionInput::new("fail", "Will fail")],
            "fail",
            "Test failure",
            DecisionParams::default(),
            || Err::<Value, _>("Something went wrong".to_string()),
        );
        assert_eq!(failed.err().as_deref(), Some("Something went wrong"));
        let decision = &tracker
            .current_run()
            .unwrap_or_else(|| panic!("run"))
            .decisions[1];
        assert!(!decision.was_successful());
    }

    // Parity: core/tests/test_runtime.py::TestRuntimeBasics.test_run_saved_on_end
    #[test]
    fn ledger_file_shape_includes_computed_fields() {
        let (temp, tracker) = tracker();
        let run_id = tracker.start_run("ledger_goal", "Ledger", None);
        let first = tracker.decide(
            "Action 1",
            vec![DecisionOptionInput::new("a", "A")],
            "a",
            "first",
            DecisionParams::default(),
        );
        tracker.record_outcome(OutcomeRecord {
            decision_id: first,
            success: true,
            tokens_used: 100,
            ..OutcomeRecord::default()
        });
        let second = tracker.decide(
            "Action 2",
            vec![DecisionOptionInput::new("b", "B")],
            "b",
            "second",
            DecisionParams::default(),
        );
        tracker.record_outcome(OutcomeRecord {
            decision_id: second,
            success: false,
            error: Some("boom".to_string()),
            ..OutcomeRecord::default()
        });
        tracker.report_problem(ProblemReport {
            severity: "critical".to_string(),
            description: "ledger problem".to_string(),
            ..ProblemReport::default()
        });
        tracker
            .end_run(
                true,
                "Ledger narrative",
                Some(Map::from_iter([("done".to_string(), json!(true))])),
            )
            .unwrap_or_else(|error| panic!("end: {error}"));

        let path = temp.path().join("runs").join(format!("{run_id}.json"));
        let raw = fs::read_to_string(path).unwrap_or_else(|error| panic!("read: {error}"));
        let payload: Value =
            serde_json::from_str(&raw).unwrap_or_else(|error| panic!("parse: {error}"));
        assert_eq!(payload["status"], "completed");
        assert_eq!(payload["narrative"], "Ledger narrative");
        assert!(payload.get("duration_ms").is_some());
        assert_eq!(payload["decisions"][0]["was_successful"], true);
        assert!(payload["decisions"][0].get("chosen_option").is_some());
        assert_eq!(payload["metrics"]["total_decisions"], 2);
        assert_eq!(payload["metrics"]["success_rate"], 0.5);
        assert_eq!(payload["problems"][0]["severity"], "critical");
        assert!(payload["output_data"]["done"].as_bool().unwrap_or(false));
    }

    // Parity: core/tests/test_runtime.py::TestRuntimeBasics.test_run_saved_on_end
    #[test]
    fn ledger_round_trips_through_deserialization() {
        let (_temp, tracker) = tracker();
        let run_id = tracker.start_run("goal", "desc", None);
        tracker.quick_decision("intent", "action", "because", None);
        tracker
            .end_run(false, "", None)
            .unwrap_or_else(|error| panic!("end: {error}"));
        let store = tracker.storage();
        let loaded = store
            .load_run_sync(&run_id)
            .unwrap_or_else(|error| panic!("load: {error}"))
            .unwrap_or_else(|| panic!("run"));
        assert_eq!(loaded.status, RunStatus::Failed);
        assert!(loaded.narrative.contains("Run failed."));
        assert_eq!(loaded.decisions[0].id, "dec_0");
        assert!(loaded.decisions[0].chosen_option().is_some());
    }

    // Parity: framework/storage/concurrent.py::_validate_key
    #[test]
    fn invalid_keys_are_rejected() {
        for key in [
            "", " ", "a/b", "a\\b", "..", ".hidden", "/abs", "a<b", "a\0b",
        ] {
            assert!(RunStore::validate_key(key).is_err(), "accepted {key:?}");
        }
        assert!(RunStore::validate_key("run_20250101_000000_abcdef12").is_ok());
    }

    // Parity-exempt: pins upstream's post-end graceful paths.
    #[test]
    fn post_end_writes_are_graceful() {
        let (_temp, tracker) = tracker();
        tracker.start_run("goal", "Test", None);
        let decision_id = tracker.decide(
            "action",
            vec![DecisionOptionInput::new("a", "A")],
            "a",
            "test",
            DecisionParams::default(),
        );
        tracker
            .end_run(false, "cancelled", None)
            .unwrap_or_else(|error| panic!("end: {error}"));
        assert_eq!(
            tracker.decide("late", Vec::new(), "", "", DecisionParams::default()),
            ""
        );
        tracker.record_outcome(OutcomeRecord {
            decision_id,
            success: false,
            ..OutcomeRecord::default()
        });
        assert_eq!(tracker.report_problem(ProblemReport::default()), "");
        assert!(tracker.end_run(true, "", None).is_ok());
        assert!(tracker.current_run().is_none());
    }

    // Parity-exempt: Go concurrency pin for serialized decide calls.
    #[test]
    fn concurrent_decisions_get_unique_ids() {
        use std::sync::Arc;
        let (_temp, tracker) = tracker();
        tracker.start_run("goal", "Test", None);
        let tracker = Arc::new(tracker);
        let mut handles = Vec::new();
        for _ in 0..16 {
            let clone = Arc::clone(&tracker);
            handles.push(std::thread::spawn(move || {
                clone.decide(
                    "concurrent",
                    vec![DecisionOptionInput::new("a", "A")],
                    "a",
                    "test",
                    DecisionParams::default(),
                )
            }));
        }
        let mut ids: Vec<String> = handles
            .into_iter()
            .map(|handle| handle.join().unwrap_or_default())
            .collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), 16);
        let run = tracker.current_run().unwrap_or_else(|| panic!("run"));
        assert_eq!(run.decisions.len(), 16);
        assert_eq!(run.metrics.total_decisions, 16);
    }
}
