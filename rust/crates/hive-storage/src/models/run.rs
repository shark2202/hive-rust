//! Run, decision, problem and summary models.
//!
//! Trace: DATA-03. Parity: `framework/schemas/run.py` and
//! `framework/schemas/decision.py`. Pydantic computed fields (`duration_ms`,
//! `success_rate`, `chosen_option`, `was_successful`, `was_good_decision`) are
//! emitted on serialization in declaration order, as `model_dump_json` does.

use serde::de::Error as _;
use serde::ser::Error as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Value};

use crate::timestamp::Timestamp;

/// Status of a run.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum RunStatus {
    /// Currently running.
    #[default]
    Running,
    /// Completed.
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

    /// Pydantic enum validation.
    pub fn is_valid(self) -> bool {
        true
    }
}

/// Type of decision.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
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
    /// Whether to delegate.
    Delegation,
    /// Whether to stop or continue.
    Termination,
    /// User-defined.
    #[default]
    Custom,
}

/// One possible choice the agent considered.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DecisionOption {
    /// Option ID.
    pub id: String,
    /// Human-readable description.
    pub description: String,
    /// `"tool_call"`, `"generate"`, `"delegate"`.
    pub action_type: String,
    /// Action parameters.
    #[serde(default)]
    pub action_params: Map<String, Value>,
    /// Pros.
    #[serde(default)]
    pub pros: Vec<String>,
    /// Cons.
    #[serde(default)]
    pub cons: Vec<String>,
    /// Confidence (0–1).
    #[serde(default = "default_confidence")]
    pub confidence: f64,
    /// Unknown upstream fields.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

fn default_confidence() -> f64 {
    0.5
}

/// What actually happened when a decision was executed.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Outcome {
    /// Whether the action succeeded.
    pub success: bool,
    /// Actual output.
    #[serde(default)]
    pub result: Value,
    /// Error message if failed.
    #[serde(default)]
    pub error: Option<String>,
    /// Side effects.
    #[serde(default)]
    pub state_changes: Map<String, Value>,
    /// Tokens used.
    #[serde(default)]
    pub tokens_used: i64,
    /// Latency in milliseconds.
    #[serde(default)]
    pub latency_ms: i64,
    /// Natural-language summary.
    #[serde(default)]
    pub summary: String,
    /// ISO-8601 timestamp.
    #[serde(default = "Timestamp::now")]
    pub timestamp: Timestamp,
    /// Unknown upstream fields.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// Post-hoc evaluation of whether a decision was good.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DecisionEvaluation {
    /// Did it move toward the goal?
    #[serde(default = "default_true")]
    pub goal_aligned: bool,
    /// Alignment score (0–1).
    #[serde(default = "default_one")]
    pub alignment_score: f64,
    /// Was there a better option?
    #[serde(default)]
    pub better_option_existed: bool,
    /// Better option ID.
    #[serde(default)]
    pub better_option_id: Option<String>,
    /// Why it was better.
    #[serde(default)]
    pub why_better: Option<String>,
    /// Outcome quality (0–1).
    #[serde(default = "default_one")]
    pub outcome_quality: f64,
    /// Did this contribute to final success/failure?
    #[serde(default)]
    pub contributed_to_success: Option<bool>,
    /// Explanation.
    #[serde(default)]
    pub explanation: String,
    /// Unknown upstream fields.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

fn default_true() -> bool {
    true
}

fn default_one() -> f64 {
    1.0
}

const DECISION_KNOWN: &[&str] = &[
    "id",
    "timestamp",
    "node_id",
    "intent",
    "decision_type",
    "options",
    "chosen_option_id",
    "reasoning",
    "active_constraints",
    "input_context",
    "outcome",
    "evaluation",
];

const DECISION_COMPUTED: &[&str] = &["chosen_option", "was_successful", "was_good_decision"];

/// The atomic unit of agent behavior that Builder analyzes.
#[derive(Clone, Debug, PartialEq)]
pub struct Decision {
    /// Decision ID.
    pub id: String,
    /// ISO-8601 timestamp.
    pub timestamp: Timestamp,
    /// Node ID.
    pub node_id: String,
    /// Intent.
    pub intent: String,
    /// Decision type.
    pub decision_type: DecisionType,
    /// Options considered.
    pub options: Vec<DecisionOption>,
    /// Chosen option ID.
    pub chosen_option_id: String,
    /// Reasoning.
    pub reasoning: String,
    /// Active constraints.
    pub active_constraints: Vec<String>,
    /// Input context.
    pub input_context: Map<String, Value>,
    /// Outcome.
    pub outcome: Option<Outcome>,
    /// Evaluation.
    pub evaluation: Option<DecisionEvaluation>,
    /// Unknown upstream fields.
    pub extra: Map<String, Value>,
}

impl Decision {
    /// The chosen option, if present.
    pub fn chosen_option(&self) -> Option<&DecisionOption> {
        self.options
            .iter()
            .find(|option| option.id == self.chosen_option_id)
    }

    /// Whether execution succeeded.
    pub fn was_successful(&self) -> bool {
        self.outcome.as_ref().is_some_and(|outcome| outcome.success)
    }

    /// Whether this was evaluated as a good decision.
    pub fn was_good_decision(&self) -> bool {
        match self.evaluation.as_ref() {
            None => self.was_successful(),
            Some(evaluation) => evaluation.goal_aligned && evaluation.outcome_quality > 0.5,
        }
    }

    /// One-line summary for Builder.
    pub fn summary_for_builder(&self) -> String {
        let status = if self.was_successful() { "✓" } else { "✗" };
        let quality = self
            .evaluation
            .as_ref()
            .map(|evaluation| format!(" [quality: {:.1}]", evaluation.outcome_quality))
            .unwrap_or_default();
        let action = self
            .chosen_option()
            .map(|option| option.description.as_str())
            .unwrap_or("unknown action");
        format!(
            "{status} [{}] {} → {action}{quality}",
            self.node_id, self.intent
        )
    }
}

#[derive(Serialize)]
struct DecisionWire<'a> {
    id: &'a str,
    timestamp: &'a Timestamp,
    node_id: &'a str,
    intent: &'a str,
    decision_type: DecisionType,
    options: &'a [DecisionOption],
    chosen_option_id: &'a str,
    reasoning: &'a str,
    active_constraints: &'a [String],
    input_context: &'a Map<String, Value>,
    outcome: &'a Option<Outcome>,
    evaluation: &'a Option<DecisionEvaluation>,
}

impl Serialize for Decision {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let wire = DecisionWire {
            id: &self.id,
            timestamp: &self.timestamp,
            node_id: &self.node_id,
            intent: &self.intent,
            decision_type: self.decision_type,
            options: &self.options,
            chosen_option_id: &self.chosen_option_id,
            reasoning: &self.reasoning,
            active_constraints: &self.active_constraints,
            input_context: &self.input_context,
            outcome: &self.outcome,
            evaluation: &self.evaluation,
        };
        let mut map = match serde_json::to_value(&wire).map_err(S::Error::custom)? {
            Value::Object(map) => map,
            _ => return Err(S::Error::custom("decision is not an object")),
        };
        for (key, value) in &self.extra {
            if !DECISION_COMPUTED.contains(&key.as_str()) {
                map.insert(key.clone(), value.clone());
            }
        }
        map.insert(
            "chosen_option".to_string(),
            serde_json::to_value(self.chosen_option()).map_err(S::Error::custom)?,
        );
        map.insert(
            "was_successful".to_string(),
            Value::from(self.was_successful()),
        );
        map.insert(
            "was_good_decision".to_string(),
            Value::from(self.was_good_decision()),
        );
        map.serialize(serializer)
    }
}

#[derive(Deserialize)]
struct DecisionDe {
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
}

impl<'de> Deserialize<'de> for Decision {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(deserializer)?;
        let Value::Object(mut map) = value else {
            return Err(D::Error::custom("decision must be an object"));
        };
        for key in DECISION_COMPUTED {
            map.remove(*key);
        }
        let mut extra = Map::new();
        for key in map.keys().cloned().collect::<Vec<_>>() {
            if !DECISION_KNOWN.contains(&key.as_str())
                && let Some(value) = map.remove(&key)
            {
                extra.insert(key, value);
            }
        }
        let wire: DecisionDe =
            serde_json::from_value(Value::Object(map)).map_err(D::Error::custom)?;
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
            extra,
        })
    }
}

/// A problem that occurred during the run.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Problem {
    /// Problem ID.
    pub id: String,
    /// `critical`, `warning` or `minor`.
    pub severity: String,
    /// Description.
    pub description: String,
    /// Root cause.
    #[serde(default)]
    pub root_cause: Option<String>,
    /// Related decision.
    #[serde(default)]
    pub decision_id: Option<String>,
    /// ISO-8601 timestamp.
    #[serde(default = "Timestamp::now")]
    pub timestamp: Timestamp,
    /// Suggested fix.
    #[serde(default)]
    pub suggested_fix: Option<String>,
    /// Unknown upstream fields.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

const RUN_METRICS_KNOWN: &[&str] = &[
    "total_decisions",
    "successful_decisions",
    "failed_decisions",
    "total_tokens",
    "total_latency_ms",
    "nodes_executed",
    "edges_traversed",
];

const RUN_METRICS_COMPUTED: &[&str] = &["success_rate"];

/// Quantitative metrics about a run.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct RunMetrics {
    /// Total decisions.
    pub total_decisions: i64,
    /// Successful decisions.
    pub successful_decisions: i64,
    /// Failed decisions.
    pub failed_decisions: i64,
    /// Total tokens.
    pub total_tokens: i64,
    /// Total latency in milliseconds.
    pub total_latency_ms: i64,
    /// Nodes executed.
    pub nodes_executed: Vec<String>,
    /// Edges traversed.
    pub edges_traversed: Vec<String>,
    /// Unknown upstream fields.
    pub extra: Map<String, Value>,
}

impl RunMetrics {
    /// `successful_decisions / total_decisions`, or `0.0`.
    pub fn success_rate(&self) -> f64 {
        if self.total_decisions == 0 {
            0.0
        } else {
            self.successful_decisions as f64 / self.total_decisions as f64
        }
    }
}

#[derive(Serialize)]
struct RunMetricsWire<'a> {
    total_decisions: i64,
    successful_decisions: i64,
    failed_decisions: i64,
    total_tokens: i64,
    total_latency_ms: i64,
    nodes_executed: &'a [String],
    edges_traversed: &'a [String],
}

impl Serialize for RunMetrics {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let wire = RunMetricsWire {
            total_decisions: self.total_decisions,
            successful_decisions: self.successful_decisions,
            failed_decisions: self.failed_decisions,
            total_tokens: self.total_tokens,
            total_latency_ms: self.total_latency_ms,
            nodes_executed: &self.nodes_executed,
            edges_traversed: &self.edges_traversed,
        };
        let mut map = match serde_json::to_value(&wire).map_err(S::Error::custom)? {
            Value::Object(map) => map,
            _ => return Err(S::Error::custom("metrics is not an object")),
        };
        for (key, value) in &self.extra {
            if !RUN_METRICS_COMPUTED.contains(&key.as_str()) {
                map.insert(key.clone(), value.clone());
            }
        }
        map.insert("success_rate".to_string(), Value::from(self.success_rate()));
        map.serialize(serializer)
    }
}

#[derive(Deserialize)]
struct RunMetricsDe {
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
}

impl<'de> Deserialize<'de> for RunMetrics {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(deserializer)?;
        let Value::Object(mut map) = value else {
            return Err(D::Error::custom("metrics must be an object"));
        };
        for key in RUN_METRICS_COMPUTED {
            map.remove(*key);
        }
        let mut extra = Map::new();
        for key in map.keys().cloned().collect::<Vec<_>>() {
            if !RUN_METRICS_KNOWN.contains(&key.as_str())
                && let Some(value) = map.remove(&key)
            {
                extra.insert(key, value);
            }
        }
        let wire: RunMetricsDe =
            serde_json::from_value(Value::Object(map)).map_err(D::Error::custom)?;
        Ok(Self {
            total_decisions: wire.total_decisions,
            successful_decisions: wire.successful_decisions,
            failed_decisions: wire.failed_decisions,
            total_tokens: wire.total_tokens,
            total_latency_ms: wire.total_latency_ms,
            nodes_executed: wire.nodes_executed,
            edges_traversed: wire.edges_traversed,
            extra,
        })
    }
}

const RUN_KNOWN: &[&str] = &[
    "id",
    "goal_id",
    "started_at",
    "status",
    "completed_at",
    "decisions",
    "problems",
    "metrics",
    "narrative",
    "goal_description",
    "input_data",
    "output_data",
];

const RUN_COMPUTED: &[&str] = &["duration_ms"];

/// A complete execution of an agent graph.
#[derive(Clone, Debug, PartialEq)]
pub struct Run {
    /// Run ID.
    pub id: String,
    /// Goal ID.
    pub goal_id: String,
    /// ISO-8601 start time.
    pub started_at: Timestamp,
    /// Status.
    pub status: RunStatus,
    /// ISO-8601 completion time.
    pub completed_at: Option<Timestamp>,
    /// Decisions made.
    pub decisions: Vec<Decision>,
    /// Problems recorded.
    pub problems: Vec<Problem>,
    /// Metrics.
    pub metrics: RunMetrics,
    /// Narrative.
    pub narrative: String,
    /// Goal description.
    pub goal_description: String,
    /// Input data.
    pub input_data: Map<String, Value>,
    /// Output data.
    pub output_data: Map<String, Value>,
    /// Unknown upstream fields.
    pub extra: Map<String, Value>,
}

impl Run {
    /// Create a run with upstream defaults.
    pub fn new(id: impl Into<String>, goal_id: impl Into<String>) -> Self {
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
            goal_description: String::new(),
            input_data: Map::new(),
            output_data: Map::new(),
            extra: Map::new(),
        }
    }

    /// Duration in milliseconds.
    pub fn duration_ms(&self) -> i64 {
        let Some(completed) = self.completed_at.as_ref() else {
            return 0;
        };
        let (Some(started), Some(completed)) =
            (self.started_at.to_naive_local(), completed.to_naive_local())
        else {
            return 0;
        };
        completed.signed_duration_since(started).num_milliseconds()
    }

    /// Add a decision and track its node.
    pub fn add_decision(&mut self, decision: Decision) {
        self.decisions.push(decision);
        self.metrics.total_decisions += 1;
        if let Some(decision) = self.decisions.last()
            && !self
                .metrics
                .nodes_executed
                .iter()
                .any(|node| node == &decision.node_id)
        {
            self.metrics.nodes_executed.push(decision.node_id.clone());
        }
    }

    /// Record the outcome of a decision.
    pub fn record_outcome(&mut self, decision_id: &str, outcome: Outcome) {
        let Some(decision) = self
            .decisions
            .iter_mut()
            .find(|decision| decision.id == decision_id)
        else {
            return;
        };
        let success = outcome.success;
        let tokens = outcome.tokens_used;
        let latency = outcome.latency_ms;
        decision.outcome = Some(outcome);
        if success {
            self.metrics.successful_decisions += 1;
        } else {
            self.metrics.failed_decisions += 1;
        }
        self.metrics.total_tokens += tokens;
        self.metrics.total_latency_ms += latency;
    }

    /// Add a problem and return its ID.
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
            decision_id,
            root_cause,
            timestamp: Timestamp::now(),
            suggested_fix,
            extra: Map::new(),
        });
        id
    }

    /// Mark the run complete.
    pub fn complete(&mut self, status: RunStatus, narrative: &str) {
        self.status = status;
        self.completed_at = Some(Timestamp::now());
        self.narrative = if narrative.is_empty() {
            self.generate_narrative()
        } else {
            narrative.to_string()
        };
    }

    /// Default narrative derived from the run data.
    pub fn generate_narrative(&self) -> String {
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
        let warnings: Vec<&str> = self
            .problems
            .iter()
            .filter(|problem| problem.severity == "warning")
            .map(|problem| problem.description.as_str())
            .collect();
        if !critical.is_empty() {
            parts.push(format!("Critical issues: {}", critical.join(", ")));
        }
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
}

#[derive(Serialize)]
struct RunWire<'a> {
    id: &'a str,
    goal_id: &'a str,
    started_at: &'a Timestamp,
    status: RunStatus,
    completed_at: &'a Option<Timestamp>,
    decisions: &'a [Decision],
    problems: &'a [Problem],
    metrics: &'a RunMetrics,
    narrative: &'a str,
    goal_description: &'a str,
    input_data: &'a Map<String, Value>,
    output_data: &'a Map<String, Value>,
}

impl Serialize for Run {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let wire = RunWire {
            id: &self.id,
            goal_id: &self.goal_id,
            started_at: &self.started_at,
            status: self.status,
            completed_at: &self.completed_at,
            decisions: &self.decisions,
            problems: &self.problems,
            metrics: &self.metrics,
            narrative: &self.narrative,
            goal_description: &self.goal_description,
            input_data: &self.input_data,
            output_data: &self.output_data,
        };
        let mut map = match serde_json::to_value(&wire).map_err(S::Error::custom)? {
            Value::Object(map) => map,
            _ => return Err(S::Error::custom("run is not an object")),
        };
        for (key, value) in &self.extra {
            if !RUN_COMPUTED.contains(&key.as_str()) {
                map.insert(key.clone(), value.clone());
            }
        }
        map.insert("duration_ms".to_string(), Value::from(self.duration_ms()));
        map.serialize(serializer)
    }
}

#[derive(Deserialize)]
struct RunDe {
    id: String,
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
}

impl<'de> Deserialize<'de> for Run {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(deserializer)?;
        let Value::Object(mut map) = value else {
            return Err(D::Error::custom("run must be an object"));
        };
        for key in RUN_COMPUTED {
            map.remove(*key);
        }
        let mut extra = Map::new();
        for key in map.keys().cloned().collect::<Vec<_>>() {
            if !RUN_KNOWN.contains(&key.as_str())
                && let Some(value) = map.remove(&key)
            {
                extra.insert(key, value);
            }
        }
        let wire: RunDe = serde_json::from_value(Value::Object(map)).map_err(D::Error::custom)?;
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
            extra,
        })
    }
}

/// Condensed view of a run for Builder.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RunSummary {
    /// Run ID.
    pub run_id: String,
    /// Goal ID.
    pub goal_id: String,
    /// Status.
    pub status: RunStatus,
    /// Duration in milliseconds.
    pub duration_ms: i64,
    /// Decision count.
    pub decision_count: i64,
    /// Success rate.
    pub success_rate: f64,
    /// Problem count.
    pub problem_count: i64,
    /// Narrative.
    pub narrative: String,
    /// Key decisions.
    #[serde(default)]
    pub key_decisions: Vec<String>,
    /// Critical problems.
    #[serde(default)]
    pub critical_problems: Vec<String>,
    /// Warnings.
    #[serde(default)]
    pub warnings: Vec<String>,
    /// Successes.
    #[serde(default)]
    pub successes: Vec<String>,
    /// Unknown upstream fields.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl RunSummary {
    /// Project a full run into its summary.
    pub fn from_run(run: &Run) -> Self {
        let mut key_decisions = Vec::new();
        for decision in &run.decisions {
            let high_quality = decision
                .evaluation
                .as_ref()
                .is_some_and(|evaluation| evaluation.outcome_quality > 0.8);
            if !decision.was_successful() || high_quality {
                key_decisions.push(decision.summary_for_builder());
            }
        }
        key_decisions.truncate(5);

        let critical_problems = run
            .problems
            .iter()
            .filter(|problem| problem.severity == "critical")
            .map(|problem| problem.description.clone())
            .collect();
        let warnings = run
            .problems
            .iter()
            .filter(|problem| problem.severity == "warning")
            .map(|problem| problem.description.clone())
            .collect();
        let successes = run
            .decisions
            .iter()
            .filter(|decision| decision.was_successful())
            .filter_map(|decision| {
                decision
                    .outcome
                    .as_ref()
                    .map(|outcome| outcome.summary.clone())
                    .filter(|summary| !summary.is_empty())
            })
            .take(3)
            .collect();

        Self {
            run_id: run.id.clone(),
            goal_id: run.goal_id.clone(),
            status: run.status,
            duration_ms: run.duration_ms(),
            decision_count: run.metrics.total_decisions,
            success_rate: run.metrics.success_rate(),
            problem_count: run.problems.len() as i64,
            narrative: run.narrative.clone(),
            key_decisions,
            critical_problems,
            warnings,
            successes,
            extra: Map::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    // Parity: framework/schemas/run.py, framework/schemas/decision.py
    use super::*;
    use serde_json::json;

    fn sample_decision() -> Decision {
        Decision {
            id: "d1".to_string(),
            timestamp: Timestamp::new("2026-01-01T00:00:00"),
            node_id: "n1".to_string(),
            intent: "do".to_string(),
            decision_type: DecisionType::Custom,
            options: vec![DecisionOption {
                id: "o1".to_string(),
                description: "call".to_string(),
                action_type: "tool_call".to_string(),
                action_params: Map::new(),
                pros: Vec::new(),
                cons: Vec::new(),
                confidence: 0.5,
                extra: Map::new(),
            }],
            chosen_option_id: "o1".to_string(),
            reasoning: String::new(),
            active_constraints: Vec::new(),
            input_context: Map::new(),
            outcome: Some(Outcome {
                success: true,
                result: Value::Null,
                error: None,
                state_changes: Map::new(),
                tokens_used: 3,
                latency_ms: 10,
                summary: "ok".to_string(),
                timestamp: Timestamp::new("2026-01-01T00:00:00"),
                extra: Map::new(),
            }),
            evaluation: Some(DecisionEvaluation {
                goal_aligned: true,
                alignment_score: 1.0,
                better_option_existed: false,
                better_option_id: None,
                why_better: None,
                outcome_quality: 0.9,
                contributed_to_success: None,
                explanation: String::new(),
                extra: Map::new(),
            }),
            extra: Map::new(),
        }
    }

    #[test]
    fn decision_computed_fields_serialize() {
        let decision = sample_decision();
        let value = serde_json::to_value(&decision).unwrap();
        assert_eq!(value["was_successful"], json!(true));
        assert_eq!(value["was_good_decision"], json!(true));
        assert_eq!(value["chosen_option"]["description"], json!("call"));
        assert_eq!(
            decision.summary_for_builder(),
            "✓ [n1] do → call [quality: 0.9]"
        );
    }

    #[test]
    fn decision_computed_fields_are_stripped_from_extra() {
        let payload = json!({
            "id": "d",
            "node_id": "n",
            "intent": "i",
            "was_successful": true,
            "chosen_option": null,
            "custom": 1
        });
        let decision: Decision = serde_json::from_value(payload).unwrap();
        assert_eq!(decision.extra.get("custom"), Some(&json!(1)));
        assert!(!decision.extra.contains_key("was_successful"));
    }

    #[test]
    fn run_metrics_success_rate_is_computed() {
        let metrics = RunMetrics {
            total_decisions: 4,
            successful_decisions: 1,
            ..RunMetrics::default()
        };
        let value = serde_json::to_value(&metrics).unwrap();
        assert_eq!(value["success_rate"], json!(0.25));
        let back: RunMetrics = serde_json::from_value(value).unwrap();
        assert_eq!(back, metrics);
    }

    #[test]
    fn run_serialization_matches_python_shape() {
        let run = Run::new("r1", "g");
        let text = String::from_utf8(crate::jsonfmt::to_pydantic_json(&run).unwrap()).unwrap();
        assert!(text.contains("\"duration_ms\": 0"));
        assert!(text.contains("\"success_rate\": 0.0"));
        assert!(text.contains("\"decisions\": []"));
    }

    #[test]
    fn run_mutators_track_metrics() {
        let mut run = Run::new("r1", "g");
        run.add_decision(sample_decision());
        assert_eq!(run.metrics.total_decisions, 1);
        assert_eq!(run.metrics.nodes_executed, vec!["n1".to_string()]);
        run.record_outcome(
            "d1",
            Outcome {
                success: false,
                result: Value::Null,
                error: Some("boom".to_string()),
                state_changes: Map::new(),
                tokens_used: 2,
                latency_ms: 5,
                summary: String::new(),
                timestamp: Timestamp::new("2026-01-01T00:00:01"),
                extra: Map::new(),
            },
        );
        assert_eq!(run.metrics.failed_decisions, 1);
        assert_eq!(run.metrics.total_tokens, 2);
        let id = run.add_problem("critical", "boom", None, None, None);
        assert_eq!(id, "prob_0");
        assert!(run.generate_narrative().contains("Critical issues: boom"));
        run.complete(RunStatus::Completed, "");
        assert_eq!(run.status, RunStatus::Completed);
        assert!(run.narrative.starts_with("Run completed successfully."));
    }

    #[test]
    fn run_summary_projection_matches_python() {
        let mut run = Run::new("r1", "g");
        run.add_decision(sample_decision());
        run.add_problem("warning", "careful", None, None, None);
        let summary = RunSummary::from_run(&run);
        assert_eq!(summary.decision_count, 1);
        assert_eq!(summary.problem_count, 1);
        assert_eq!(summary.warnings, vec!["careful".to_string()]);
        assert_eq!(summary.successes, vec!["ok".to_string()]);
        assert_eq!(summary.key_decisions.len(), 1);
    }

    #[test]
    fn run_roundtrip_preserves_extra() {
        let mut run = Run::new("r1", "g");
        run.extra.insert("custom".to_string(), json!({"x": 1}));
        let back: Run = serde_json::from_str(&serde_json::to_string(&run).unwrap()).unwrap();
        assert_eq!(back, run);
    }

    #[test]
    fn run_and_summary_json_shape_matches_upstream() {
        let mut run = Run::new("r1", "g");
        run.started_at = Timestamp::new("2026-01-01T00:00:00");
        run.completed_at = Some(Timestamp::new("2026-01-01T00:00:02"));
        run.decisions = vec![sample_decision()];
        run.problems = vec![Problem {
            id: "prob_0".to_string(),
            severity: "critical".to_string(),
            description: "boom".to_string(),
            root_cause: None,
            decision_id: None,
            timestamp: Timestamp::new("2026-01-01T00:00:00"),
            suggested_fix: None,
            extra: Map::new(),
        }];
        run.metrics = RunMetrics {
            total_decisions: 1,
            successful_decisions: 1,
            nodes_executed: vec!["n1".to_string()],
            ..RunMetrics::default()
        };

        let expected = "{\n  \"id\": \"r1\",\n  \"goal_id\": \"g\",\n  \"started_at\": \"2026-01-01T00:00:00\",\n  \"status\": \"running\",\n  \"completed_at\": \"2026-01-01T00:00:02\",\n  \"decisions\": [\n    {\n      \"id\": \"d1\",\n      \"timestamp\": \"2026-01-01T00:00:00\",\n      \"node_id\": \"n1\",\n      \"intent\": \"do\",\n      \"decision_type\": \"custom\",\n      \"options\": [\n        {\n          \"id\": \"o1\",\n          \"description\": \"call\",\n          \"action_type\": \"tool_call\",\n          \"action_params\": {},\n          \"pros\": [],\n          \"cons\": [],\n          \"confidence\": 0.5\n        }\n      ],\n      \"chosen_option_id\": \"o1\",\n      \"reasoning\": \"\",\n      \"active_constraints\": [],\n      \"input_context\": {},\n      \"outcome\": {\n        \"success\": true,\n        \"result\": null,\n        \"error\": null,\n        \"state_changes\": {},\n        \"tokens_used\": 3,\n        \"latency_ms\": 10,\n        \"summary\": \"ok\",\n        \"timestamp\": \"2026-01-01T00:00:00\"\n      },\n      \"evaluation\": {\n        \"goal_aligned\": true,\n        \"alignment_score\": 1.0,\n        \"better_option_existed\": false,\n        \"better_option_id\": null,\n        \"why_better\": null,\n        \"outcome_quality\": 0.9,\n        \"contributed_to_success\": null,\n        \"explanation\": \"\"\n      },\n      \"chosen_option\": {\n        \"id\": \"o1\",\n        \"description\": \"call\",\n        \"action_type\": \"tool_call\",\n        \"action_params\": {},\n        \"pros\": [],\n        \"cons\": [],\n        \"confidence\": 0.5\n      },\n      \"was_successful\": true,\n      \"was_good_decision\": true\n    }\n  ],\n  \"problems\": [\n    {\n      \"id\": \"prob_0\",\n      \"severity\": \"critical\",\n      \"description\": \"boom\",\n      \"root_cause\": null,\n      \"decision_id\": null,\n      \"timestamp\": \"2026-01-01T00:00:00\",\n      \"suggested_fix\": null\n    }\n  ],\n  \"metrics\": {\n    \"total_decisions\": 1,\n    \"successful_decisions\": 1,\n    \"failed_decisions\": 0,\n    \"total_tokens\": 0,\n    \"total_latency_ms\": 0,\n    \"nodes_executed\": [\n      \"n1\"\n    ],\n    \"edges_traversed\": [],\n    \"success_rate\": 1.0\n  },\n  \"narrative\": \"\",\n  \"goal_description\": \"\",\n  \"input_data\": {},\n  \"output_data\": {},\n  \"duration_ms\": 2000\n}";
        let text = String::from_utf8(crate::jsonfmt::to_pydantic_json(&run).unwrap()).unwrap();
        assert_eq!(text, expected);

        let summary = RunSummary::from_run(&run);
        let expected = "{\n  \"run_id\": \"r1\",\n  \"goal_id\": \"g\",\n  \"status\": \"running\",\n  \"duration_ms\": 2000,\n  \"decision_count\": 1,\n  \"success_rate\": 1.0,\n  \"problem_count\": 1,\n  \"narrative\": \"\",\n  \"key_decisions\": [\n    \"✓ [n1] do → call [quality: 0.9]\"\n  ],\n  \"critical_problems\": [\n    \"boom\"\n  ],\n  \"warnings\": [],\n  \"successes\": [\n    \"ok\"\n  ]\n}";
        let text = String::from_utf8(crate::jsonfmt::to_pydantic_json(&summary).unwrap()).unwrap();
        assert_eq!(text, expected);
    }
}
