//! Run schema — a complete execution of an agent graph.
//!
//! Trace: DATA-02. Upstream: `framework/schemas/run.py`; reference:
//! go_hive/go-hive/internal/schemas/run.go.

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Value, json};

use crate::decision::{Decision, Outcome};
use crate::timestamp::Timestamp;
use crate::util::value_of;

/// Status of a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    /// Currently executing.
    #[default]
    Running,
    /// Finished successfully.
    Completed,
    /// Finished with an error.
    Failed,
    /// Making no progress.
    Stuck,
    /// Cancelled.
    Cancelled,
}

/// A problem that occurred during the run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Problem {
    /// Problem identifier (required).
    pub id: String,
    /// `critical`, `warning`, or `minor` (required; free-form upstream).
    pub severity: String,
    /// Human-readable description (required).
    pub description: String,
    #[serde(default)]
    pub root_cause: Option<String>,
    #[serde(default)]
    pub decision_id: Option<String>,
    #[serde(default = "Timestamp::now")]
    pub timestamp: Timestamp,
    #[serde(default)]
    pub suggested_fix: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// Quantitative metrics about a run.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct RunMetrics {
    pub total_decisions: i64,
    pub successful_decisions: i64,
    pub failed_decisions: i64,
    pub total_tokens: i64,
    pub total_latency_ms: i64,
    pub nodes_executed: Vec<String>,
    pub edges_traversed: Vec<String>,
    pub extra: Map<String, Value>,
}

impl RunMetrics {
    /// Success rate (`successful_decisions / total_decisions`), or 0.
    #[must_use]
    pub fn success_rate(&self) -> f64 {
        if self.total_decisions == 0 {
            0.0
        } else {
            self.successful_decisions as f64 / self.total_decisions as f64
        }
    }
}

impl Serialize for RunMetrics {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = Map::new();
        map.insert("total_decisions".to_string(), json!(self.total_decisions));
        map.insert(
            "successful_decisions".to_string(),
            json!(self.successful_decisions),
        );
        map.insert("failed_decisions".to_string(), json!(self.failed_decisions));
        map.insert("total_tokens".to_string(), json!(self.total_tokens));
        map.insert("total_latency_ms".to_string(), json!(self.total_latency_ms));
        map.insert(
            "nodes_executed".to_string(),
            value_of(&self.nodes_executed)?,
        );
        map.insert(
            "edges_traversed".to_string(),
            value_of(&self.edges_traversed)?,
        );
        map.insert("success_rate".to_string(), json!(self.success_rate()));
        for (key, value) in &self.extra {
            map.entry(key.clone()).or_insert_with(|| value.clone());
        }
        map.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for RunMetrics {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[allow(dead_code)]
        struct Wire {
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
            #[serde(default)]
            success_rate: Value,
            #[serde(flatten)]
            extra: Map<String, Value>,
        }
        let wire = Wire::deserialize(deserializer)?;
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
#[derive(Debug, Clone, PartialEq)]
pub struct Run {
    pub id: String,
    pub goal_id: String,
    pub started_at: Timestamp,
    pub status: RunStatus,
    pub completed_at: Option<Timestamp>,
    pub decisions: Vec<Decision>,
    pub problems: Vec<Problem>,
    pub metrics: RunMetrics,
    pub narrative: String,
    pub goal_description: String,
    pub input_data: Map<String, Value>,
    pub output_data: Map<String, Value>,
    pub extra: Map<String, Value>,
}

impl Run {
    /// Duration of the run in milliseconds (computed field).
    #[must_use]
    pub fn duration_ms(&self) -> i64 {
        self.completed_at
            .as_ref()
            .map_or(0, |completed| completed.duration_ms_since(&self.started_at))
    }

    /// Add a decision to this run.
    pub fn add_decision(&mut self, decision: Decision) {
        if !self.metrics.nodes_executed.contains(&decision.node_id) {
            self.metrics.nodes_executed.push(decision.node_id.clone());
        }
        self.metrics.total_decisions += 1;
        self.decisions.push(decision);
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
        if outcome.success {
            self.metrics.successful_decisions += 1;
        } else {
            self.metrics.failed_decisions += 1;
        }
        self.metrics.total_tokens += outcome.tokens_used;
        self.metrics.total_latency_ms += outcome.latency_ms;
        decision.outcome = Some(outcome);
    }

    /// Add a problem to this run and return its generated id.
    pub fn add_problem(
        &mut self,
        severity: &str,
        description: &str,
        decision_id: Option<String>,
        root_cause: Option<String>,
        suggested_fix: Option<String>,
    ) -> String {
        let problem_id = format!("prob_{}", self.problems.len());
        self.problems.push(Problem {
            id: problem_id.clone(),
            severity: severity.to_string(),
            description: description.to_string(),
            root_cause,
            decision_id,
            timestamp: Timestamp::now(),
            suggested_fix,
            extra: Map::new(),
        });
        problem_id
    }

    /// Mark the run as complete, generating a default narrative when empty.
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
        let status_text = if self.status == RunStatus::Completed {
            "completed successfully"
        } else {
            "failed"
        };
        let mut parts = vec![
            format!("Run {status_text}."),
            format!(
                "Made {} decisions: {} succeeded, {} failed.",
                self.metrics.total_decisions,
                self.metrics.successful_decisions,
                self.metrics.failed_decisions
            ),
        ];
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
            .map(|decision| decision.intent.as_str())
            .take(3)
            .collect();
        if !failed.is_empty() {
            parts.push(format!("Failed on: {}", failed.join(", ")));
        }
        parts.join(" ")
    }
}

impl Serialize for Run {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = Map::new();
        map.insert("id".to_string(), Value::String(self.id.clone()));
        map.insert("goal_id".to_string(), Value::String(self.goal_id.clone()));
        map.insert("started_at".to_string(), value_of(&self.started_at)?);
        map.insert("status".to_string(), value_of(&self.status)?);
        map.insert("completed_at".to_string(), value_of(&self.completed_at)?);
        map.insert("decisions".to_string(), value_of(&self.decisions)?);
        map.insert("problems".to_string(), value_of(&self.problems)?);
        map.insert("metrics".to_string(), value_of(&self.metrics)?);
        map.insert(
            "narrative".to_string(),
            Value::String(self.narrative.clone()),
        );
        map.insert(
            "goal_description".to_string(),
            Value::String(self.goal_description.clone()),
        );
        map.insert(
            "input_data".to_string(),
            Value::Object(self.input_data.clone()),
        );
        map.insert(
            "output_data".to_string(),
            Value::Object(self.output_data.clone()),
        );
        map.insert("duration_ms".to_string(), json!(self.duration_ms()));
        for (key, value) in &self.extra {
            map.entry(key.clone()).or_insert_with(|| value.clone());
        }
        map.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for Run {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[allow(dead_code)]
        struct Wire {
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
            #[serde(default)]
            duration_ms: Value,
            #[serde(flatten)]
            extra: Map<String, Value>,
        }
        let wire = Wire::deserialize(deserializer)?;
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

/// A condensed view of a run for Builder to scan.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunSummary {
    pub run_id: String,
    pub goal_id: String,
    pub status: RunStatus,
    pub duration_ms: i64,
    pub decision_count: i64,
    pub success_rate: f64,
    pub problem_count: i64,
    pub narrative: String,
    #[serde(default)]
    pub key_decisions: Vec<String>,
    #[serde(default)]
    pub critical_problems: Vec<String>,
    #[serde(default)]
    pub warnings: Vec<String>,
    #[serde(default)]
    pub successes: Vec<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl RunSummary {
    /// Create a summary from a full run.
    #[must_use]
    pub fn from_run(run: &Run) -> Self {
        let mut key_decisions: Vec<String> = Vec::new();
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

        let critical_problems: Vec<String> = run
            .problems
            .iter()
            .filter(|problem| problem.severity == "critical")
            .map(|problem| problem.description.clone())
            .collect();
        let warnings: Vec<String> = run
            .problems
            .iter()
            .filter(|problem| problem.severity == "warning")
            .map(|problem| problem.description.clone())
            .collect();

        let mut successes: Vec<String> = Vec::new();
        for decision in &run.decisions {
            if decision.was_successful()
                && let Some(outcome) = &decision.outcome
                && !outcome.summary.is_empty()
            {
                successes.push(outcome.summary.clone());
                if successes.len() == 3 {
                    break;
                }
            }
        }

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
    use super::*;
    use crate::decision::{DecisionOption, DecisionType};
    use crate::timestamp::Timestamp;

    fn sample_decision(id: &str, node: &str, chosen: &str, description: &str) -> Decision {
        Decision {
            id: id.to_string(),
            timestamp: Timestamp::now(),
            node_id: node.to_string(),
            intent: "intent".to_string(),
            decision_type: DecisionType::ToolSelection,
            options: vec![DecisionOption {
                id: chosen.to_string(),
                description: description.to_string(),
                action_type: "generate".to_string(),
                action_params: Map::new(),
                pros: Vec::new(),
                cons: Vec::new(),
                confidence: 0.5,
                extra: Map::new(),
            }],
            chosen_option_id: chosen.to_string(),
            reasoning: String::new(),
            active_constraints: Vec::new(),
            input_context: Map::new(),
            outcome: None,
            evaluation: None,
            extra: Map::new(),
        }
    }

    // Parity: tests/test_run.py::TestRuntimeMetrics::test_success_rate
    #[test]
    fn metrics_success_rate() {
        let metrics = RunMetrics {
            total_decisions: 10,
            successful_decisions: 8,
            failed_decisions: 2,
            ..Default::default()
        };
        assert_eq!(metrics.success_rate(), 0.8);
        let zero = RunMetrics::default();
        assert_eq!(zero.success_rate(), 0.0);
        let encoded = serde_json::to_string(&zero).unwrap();
        assert!(encoded.contains(r#""success_rate":0.0"#), "{encoded}");
    }

    // Parity: tests/test_run.py::TestRun::test_duration_ms
    #[test]
    fn run_duration_ms() {
        let started = Timestamp::now();
        let completed = Timestamp::now();
        let run = Run {
            id: "test_run".to_string(),
            goal_id: "test_goal".to_string(),
            started_at: started,
            status: RunStatus::Running,
            completed_at: Some(completed),
            decisions: Vec::new(),
            problems: Vec::new(),
            metrics: RunMetrics::default(),
            narrative: String::new(),
            goal_description: String::new(),
            input_data: Map::new(),
            output_data: Map::new(),
            extra: Map::new(),
        };
        assert_eq!(run.duration_ms(), completed.duration_ms_since(&started));
    }

    // Parity: tests/test_run.py::TestRun::test_add_decision
    #[test]
    fn add_decision() {
        let mut run = Run {
            id: "r".to_string(),
            goal_id: "g".to_string(),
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
        };
        run.add_decision(sample_decision("d", "test_node", "hello", "Say hello"));
        assert_eq!(run.metrics.total_decisions, 1);
        assert_eq!(run.metrics.nodes_executed, vec!["test_node".to_string()]);
        // A second decision on the same node does not duplicate it.
        run.add_decision(sample_decision("d2", "test_node", "hi", "Say hi"));
        assert_eq!(run.metrics.nodes_executed, vec!["test_node".to_string()]);
        assert_eq!(run.metrics.total_decisions, 2);
    }

    // Parity: tests/test_run.py::TestRun::test_record_outcome
    #[test]
    fn record_outcome() {
        let mut run = Run {
            id: "r".to_string(),
            goal_id: "g".to_string(),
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
        };
        run.add_decision(sample_decision("d", "n", "hello", "Say hello"));
        run.record_outcome(
            "d",
            Outcome {
                success: true,
                result: Value::Null,
                error: None,
                state_changes: Map::new(),
                tokens_used: 10,
                latency_ms: 100,
                summary: String::new(),
                timestamp: Timestamp::now(),
                extra: Map::new(),
            },
        );
        assert!(run.decisions[0].outcome.is_some());
        assert_eq!(run.metrics.successful_decisions, 1);
        assert_eq!(run.metrics.failed_decisions, 0);
        assert_eq!(run.metrics.total_tokens, 10);
        assert_eq!(run.metrics.total_latency_ms, 100);
        // Unknown decision id is a no-op.
        run.record_outcome(
            "missing",
            Outcome {
                success: false,
                result: Value::Null,
                error: None,
                state_changes: Map::new(),
                tokens_used: 1,
                latency_ms: 1,
                summary: String::new(),
                timestamp: Timestamp::now(),
                extra: Map::new(),
            },
        );
        assert_eq!(run.metrics.failed_decisions, 0);
    }

    // Parity: tests/test_run.py::TestRun::test_add_problem
    #[test]
    fn add_problem() {
        let mut run = Run {
            id: "r".to_string(),
            goal_id: "g".to_string(),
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
        };
        let problem_id = run.add_problem(
            "Test problem",
            "Test problem description",
            Some("test_decision".to_string()),
            Some("Test root cause".to_string()),
            Some("Test suggested fix".to_string()),
        );
        assert_eq!(problem_id, "prob_0");
        let problem = &run.problems[0];
        assert_eq!(problem.id, "prob_0");
        assert_eq!(problem.severity, "Test problem");
        assert_eq!(problem.description, "Test problem description");
        assert_eq!(problem.decision_id.as_deref(), Some("test_decision"));
        assert_eq!(problem.root_cause.as_deref(), Some("Test root cause"));
        assert_eq!(problem.suggested_fix.as_deref(), Some("Test suggested fix"));
    }

    // Parity: tests/test_run.py::TestRun::test_complete
    #[test]
    fn complete_keeps_explicit_narrative() {
        let mut run = Run {
            id: "r".to_string(),
            goal_id: "g".to_string(),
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
        };
        run.complete(RunStatus::Completed, "Test narrative");
        assert_eq!(run.status, RunStatus::Completed);
        assert_eq!(run.narrative, "Test narrative");
        assert!(run.completed_at.is_some());

        let mut generated = run.clone();
        generated.complete(RunStatus::Failed, "");
        assert!(generated.narrative.starts_with("Run failed."));
    }

    // Parity: tests/test_run.py::TestRunSummary::test_from_run_basic
    #[test]
    fn summary_from_run_basic() {
        let mut run = Run {
            id: "test_run".to_string(),
            goal_id: "test_goal".to_string(),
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
        };
        run.complete(RunStatus::Completed, "Test narrative");
        let summary = RunSummary::from_run(&run);
        assert_eq!(summary.run_id, "test_run");
        assert_eq!(summary.goal_id, "test_goal");
        assert_eq!(summary.status, RunStatus::Completed);
        assert_eq!(summary.decision_count, 0);
        assert_eq!(summary.success_rate, 0.0);
        assert_eq!(summary.problem_count, 0);
        assert_eq!(summary.narrative, "Test narrative");
    }

    // Parity: tests/test_run.py::TestRunSummary::test_from_run_with_decisions
    #[test]
    fn summary_from_run_with_decisions() {
        let mut run = Run {
            id: "test_run".to_string(),
            goal_id: "test_goal".to_string(),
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
        };
        run.add_decision(sample_decision(
            "decision_1",
            "node_1",
            "opt_1",
            "Say hello",
        ));
        run.record_outcome(
            "decision_1",
            Outcome {
                success: true,
                result: Value::Null,
                error: None,
                state_changes: Map::new(),
                tokens_used: 10,
                latency_ms: 100,
                summary: "Successfully greeted user".to_string(),
                timestamp: Timestamp::now(),
                extra: Map::new(),
            },
        );
        run.add_decision(sample_decision(
            "decision_2",
            "node_2",
            "opt_2",
            "Parse JSON",
        ));
        run.record_outcome(
            "decision_2",
            Outcome {
                success: false,
                result: Value::Null,
                error: Some("Invalid JSON format".to_string()),
                state_changes: Map::new(),
                tokens_used: 5,
                latency_ms: 50,
                summary: String::new(),
                timestamp: Timestamp::now(),
                extra: Map::new(),
            },
        );
        run.complete(RunStatus::Completed, "Test narrative");
        let summary = RunSummary::from_run(&run);
        assert_eq!(summary.decision_count, 2);
        assert_eq!(summary.success_rate, 0.5);
        assert_eq!(summary.key_decisions.len(), 1);
        assert_eq!(
            summary.successes,
            vec!["Successfully greeted user".to_string()]
        );
    }

    // Parity: tests/test_run.py::TestRunSummary::test_from_run_with_problems
    #[test]
    fn summary_from_run_with_problems() {
        let mut run = Run {
            id: "test_run".to_string(),
            goal_id: "test_goal".to_string(),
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
        };
        run.add_problem(
            "critical",
            "API timeout",
            Some("decision_1".to_string()),
            Some("Network issue".to_string()),
            Some("Add retry logic".to_string()),
        );
        run.add_problem(
            "warning",
            "High latency",
            Some("decision_2".to_string()),
            Some("Large payload".to_string()),
            Some("Optimize data size".to_string()),
        );
        run.complete(RunStatus::Completed, "Test narrative");
        let summary = RunSummary::from_run(&run);
        assert_eq!(summary.problem_count, 2);
        assert_eq!(summary.critical_problems, vec!["API timeout".to_string()]);
        assert_eq!(summary.warnings, vec!["High latency".to_string()]);
    }

    // Parity: go_hive/internal/schemas/parity_test.go::TestRunStartedAtDefaultsToNow
    #[test]
    fn started_at_defaults_to_now() {
        let run: Run = serde_json::from_str(r#"{"id":"r","goal_id":"g"}"#).unwrap();
        let encoded = serde_json::to_string(&run).unwrap();
        assert!(!encoded.contains(r#""started_at":null"#), "{encoded}");
        assert!(encoded.contains(r#""duration_ms":0"#), "{encoded}");
        assert!(encoded.contains(r#""status":"running""#), "{encoded}");
        // Computed duration_ms is not an extra.
        assert!(!run.extra.contains_key("duration_ms"));
    }

    // Parity: framework/schemas/run.py::RunStatus (enum variants).
    #[test]
    fn run_status_values() {
        for (variant, text) in [
            (RunStatus::Running, "\"running\""),
            (RunStatus::Completed, "\"completed\""),
            (RunStatus::Failed, "\"failed\""),
            (RunStatus::Stuck, "\"stuck\""),
            (RunStatus::Cancelled, "\"cancelled\""),
        ] {
            assert_eq!(serde_json::to_string(&variant).unwrap(), text);
            assert_eq!(serde_json::from_str::<RunStatus>(text).unwrap(), variant);
        }
        assert!(serde_json::from_str::<RunStatus>("\"paused\"").is_err());
    }

    // Parity: go_hive/internal/schemas/parity_test.go::TestRequiredFieldsRejectedLikePydantic
    #[test]
    fn required_fields_rejected() {
        assert!(serde_json::from_str::<Run>(r#"{"id":"r"}"#).is_err());
        assert!(serde_json::from_str::<Problem>(r#"{"id":"p","description":"d"}"#).is_err());
        assert!(
            serde_json::from_str::<RunSummary>(
                r#"{"run_id":"r","goal_id":"g","status":"running","duration_ms":0,"decision_count":0,"success_rate":0,"problem_count":0}"#
            )
            .is_err()
        );
    }

    // Parity: framework/schemas/run.py::RunSummary (extra="allow").
    #[test]
    fn summary_json_round_trip() {
        let summary: RunSummary = serde_json::from_str(
            r#"{"run_id":"r","goal_id":"g","status":"completed","duration_ms":5,"decision_count":1,"success_rate":1.0,"problem_count":0,"narrative":"ok","custom":true}"#,
        )
        .unwrap();
        assert_eq!(summary.extra["custom"], json!(true));
        let encoded = serde_json::to_string(&summary).unwrap();
        assert!(encoded.contains(r#""custom":true"#), "{encoded}");
        assert!(encoded.contains(r#""key_decisions":[]"#), "{encoded}");
    }
}
