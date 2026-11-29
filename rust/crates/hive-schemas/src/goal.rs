//! Goal schema — declarative definition of what a colony should achieve.
//!
//! Trace: DATA-02. Upstream: `framework/schemas/goal.py`; reference:
//! go_hive/go-hive/internal/schemas/goal.go.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::error::SchemaError;
use crate::timestamp::Timestamp;
use crate::util::{de_unit_interval, default_one, python_display};

/// Lifecycle status of a goal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GoalStatus {
    /// Not yet ready to run.
    #[default]
    Draft,
    /// Ready to run.
    Ready,
    /// Currently running.
    Active,
    /// Finished successfully.
    Completed,
    /// Finished with failure.
    Failed,
    /// Temporarily suspended.
    Suspended,
}

fn default_criterion_type() -> String {
    "success_rate".to_string()
}

/// A measurable success criterion.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SuccessCriterion {
    /// Criterion identifier (required).
    pub id: String,
    /// Human-readable description (required).
    pub description: String,
    /// How to measure: `output_contains`, `output_equals`, `llm_judge`, `custom` (required).
    pub metric: String,
    #[serde(default = "default_criterion_type")]
    pub r#type: String,
    /// The target value or condition (required; JSON `null` is a value).
    pub target: Value,
    /// Relative importance 0-1 (default 1.0; `ge=0.0, le=1.0`).
    #[serde(default = "default_one", deserialize_with = "de_unit_interval")]
    pub weight: f64,
    #[serde(default)]
    pub met: bool,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl SuccessCriterion {
    /// Check the `ge`/`le` weight constraint (also enforced by deserialization).
    pub fn validate(&self) -> Result<(), SchemaError> {
        if !(0.0..=1.0).contains(&self.weight) {
            return Err(SchemaError::OutOfRange {
                field: "weight",
                min: 0.0,
                max: 1.0,
            });
        }
        Ok(())
    }
}

/// A constraint the colony must (or should) respect.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Constraint {
    /// Constraint identifier (required).
    pub id: String,
    /// Human-readable description (required).
    pub description: String,
    /// `hard` (must not violate) or `soft` (prefer not to violate) (required).
    pub constraint_type: String,
    #[serde(default = "default_category")]
    pub category: String,
    #[serde(default)]
    pub check: String,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

fn default_category() -> String {
    "general".to_string()
}

fn default_goal_version() -> String {
    "1.0.0".to_string()
}

/// Declarative definition of colony success.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Goal {
    /// Goal identifier (required).
    pub id: String,
    /// Goal name (required).
    pub name: String,
    /// Goal description (required).
    pub description: String,
    #[serde(default)]
    pub status: GoalStatus,
    #[serde(default)]
    pub success_criteria: Vec<SuccessCriterion>,
    #[serde(default)]
    pub constraints: Vec<Constraint>,
    /// Additional context: domain knowledge, user preferences, etc.
    ///
    /// Insertion order is preserved by `serde_json::Map` (the crate enables
    /// `preserve_order`) so `to_prompt_context` renders keys in JSON order.
    #[serde(default)]
    pub context: Map<String, Value>,
    #[serde(default)]
    pub required_capabilities: Vec<String>,
    #[serde(default = "default_goal_version")]
    pub version: String,
    #[serde(default)]
    pub parent_version: Option<String>,
    #[serde(default)]
    pub evolution_reason: Option<String>,
    #[serde(default = "Timestamp::now")]
    pub created_at: Timestamp,
    #[serde(default = "Timestamp::now")]
    pub updated_at: Timestamp,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl Goal {
    /// A goal is successful when met weight reaches 90% of total weight.
    #[must_use]
    pub fn is_success(&self) -> bool {
        if self.success_criteria.is_empty() {
            return false;
        }
        let total_weight: f64 = self.success_criteria.iter().map(|c| c.weight).sum();
        let met_weight: f64 = self
            .success_criteria
            .iter()
            .filter(|c| c.met)
            .map(|c| c.weight)
            .sum();
        met_weight >= total_weight * 0.9
    }

    /// Render the goal as a prompt context block.
    #[must_use]
    pub fn to_prompt_context(&self) -> String {
        if self.success_criteria.is_empty()
            && self.constraints.is_empty()
            && self.context.is_empty()
        {
            return String::new();
        }
        let mut lines = vec![
            format!("# Goal: {}", self.name),
            self.description.clone(),
            String::new(),
            "## Success Criteria:".to_string(),
        ];
        for criterion in &self.success_criteria {
            lines.push(format!("- {}", criterion.description));
        }
        if !self.constraints.is_empty() {
            lines.push(String::new());
            lines.push("## Constraints:".to_string());
            for constraint in &self.constraints {
                let severity = if constraint.constraint_type == "hard" {
                    "MUST"
                } else {
                    "SHOULD"
                };
                lines.push(format!("- [{severity}] {}", constraint.description));
            }
        }
        if !self.context.is_empty() {
            lines.push(String::new());
            lines.push("## Context:".to_string());
            for (key, value) in &self.context {
                lines.push(format!("- {key}: {}", python_display(value)));
            }
        }
        lines.join("\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // Parity: go_hive/internal/schemas/goal_test.go::TestSuccessCriterionWeightKeepsExplicitZero
    #[test]
    fn criterion_weight_default_and_explicit_zero() {
        let cases = [
            (
                r#"{"id":"sc-0","description":"d","metric":"llm_judge","target":""}"#,
                1.0,
                "\"weight\":1.0",
            ),
            (
                r#"{"id":"sc-0","description":"d","metric":"llm_judge","target":"","weight":0}"#,
                0.0,
                "\"weight\":0.0",
            ),
            (
                r#"{"id":"sc-0","description":"d","metric":"llm_judge","target":"","weight":0.5}"#,
                0.5,
                "\"weight\":0.5",
            ),
        ];
        for (input, weight, raw) in cases {
            let criterion: SuccessCriterion = serde_json::from_str(input).unwrap();
            assert_eq!(criterion.weight, weight);
            let encoded = serde_json::to_string(&criterion).unwrap();
            assert!(encoded.contains(raw), "{encoded}");
            let decoded: Value = serde_json::from_str(&encoded).unwrap();
            assert_eq!(decoded["weight"], json!(weight));
        }
    }

    // Parity: framework/schemas/goal.py::SuccessCriterion (weight range validator)
    #[test]
    fn criterion_weight_range() {
        assert!(
            serde_json::from_str::<SuccessCriterion>(
                r#"{"id":"c","description":"d","metric":"m","target":"","weight":1.5}"#
            )
            .is_err()
        );
        let mut invalid: SuccessCriterion =
            serde_json::from_str(r#"{"id":"c","description":"d","metric":"m","target":""}"#)
                .unwrap();
        invalid.weight = -1.0;
        assert!(matches!(
            invalid.validate(),
            Err(SchemaError::OutOfRange {
                field: "weight",
                ..
            })
        ));
    }

    // Parity: go_hive/internal/schemas/goal_test.go::TestGoalIDsAreRequiredOnRead
    #[test]
    fn required_fields_rejected() {
        assert!(serde_json::from_str::<Goal>(r#"{"name":"g","description":"d"}"#).is_err());
        assert!(
            serde_json::from_str::<Goal>(r#"{"id":null,"name":"g","description":"d"}"#).is_err()
        );
        assert!(
            serde_json::from_str::<SuccessCriterion>(
                r#"{"description":"d","metric":"m","target":""}"#
            )
            .is_err()
        );
        assert!(
            serde_json::from_str::<SuccessCriterion>(r#"{"id":"c","description":"d","target":""}"#)
                .is_err()
        );
        assert!(
            serde_json::from_str::<SuccessCriterion>(
                r#"{"id":"c","description":"d","metric":"m"}"#
            )
            .is_err()
        );
        assert!(
            serde_json::from_str::<Constraint>(r#"{"description":"c","constraint_type":"hard"}"#)
                .is_err()
        );
    }

    // Parity: framework/schemas/goal.py::Goal.to_prompt_context
    #[test]
    fn prompt_context_preserves_order() {
        let input = r#"{
            "id": "ctx-goal",
            "name": "Context goal",
            "description": "Ship the report",
            "context": {"zone": "us-east", "audience": "CFO", "deadline": "Friday"}
        }"#;
        let goal: Goal = serde_json::from_str(input).unwrap();
        let keys: Vec<&String> = goal.context.keys().collect();
        assert_eq!(keys, vec!["zone", "audience", "deadline"]);
        let want = "# Goal: Context goal\nShip the report\n\n## Success Criteria:\n\n## Context:\n- zone: us-east\n- audience: CFO\n- deadline: Friday";
        assert_eq!(goal.to_prompt_context(), want);
        let encoded = serde_json::to_string(&goal).unwrap();
        assert!(
            encoded
                .contains(r#""context":{"zone":"us-east","audience":"CFO","deadline":"Friday"}"#),
            "{encoded}"
        );
    }

    // Parity: framework/schemas/goal.py::Goal.to_prompt_context (constraints severity)
    #[test]
    fn prompt_context_with_criteria_and_constraints() {
        let goal: Goal = serde_json::from_str(
            r#"{
                "id":"g","name":"N","description":"D",
                "success_criteria":[{"id":"c","description":"All enriched","metric":"llm_judge","target":""}],
                "constraints":[{"id":"k1","description":"Browser only","constraint_type":"hard"},{"id":"k2","description":"Keep cost low","constraint_type":"soft"}]
            }"#,
        )
        .unwrap();
        let want = "# Goal: N\nD\n\n## Success Criteria:\n- All enriched\n\n## Constraints:\n- [MUST] Browser only\n- [SHOULD] Keep cost low";
        assert_eq!(goal.to_prompt_context(), want);
        // Empty goal renders nothing.
        let empty: Goal =
            serde_json::from_str(r#"{"id":"g","name":"N","description":"D"}"#).unwrap();
        assert_eq!(empty.to_prompt_context(), "");
    }

    // Parity: framework/schemas/goal.py::Goal.is_success
    #[test]
    fn success_weight_threshold() {
        let mut goal: Goal =
            serde_json::from_str(r#"{"id":"g","name":"N","description":"D"}"#).unwrap();
        assert!(!goal.is_success(), "no criteria is never success");
        goal.success_criteria = vec![
            SuccessCriterion {
                id: "a".to_string(),
                description: "a".to_string(),
                metric: "m".to_string(),
                r#type: "success_rate".to_string(),
                target: Value::Null,
                weight: 1.0,
                met: true,
                extra: Map::new(),
            },
            SuccessCriterion {
                id: "b".to_string(),
                description: "b".to_string(),
                metric: "m".to_string(),
                r#type: "success_rate".to_string(),
                target: Value::Null,
                weight: 1.0,
                met: false,
                extra: Map::new(),
            },
        ];
        // 1.0 of 2.0 is only 50%.
        assert!(!goal.is_success());
        goal.success_criteria[1].met = true;
        assert!(goal.is_success());
    }

    // Parity: framework/schemas/goal.py::GoalStatus
    #[test]
    fn goal_status_values() {
        for (variant, text) in [
            (GoalStatus::Draft, "\"draft\""),
            (GoalStatus::Ready, "\"ready\""),
            (GoalStatus::Active, "\"active\""),
            (GoalStatus::Completed, "\"completed\""),
            (GoalStatus::Failed, "\"failed\""),
            (GoalStatus::Suspended, "\"suspended\""),
        ] {
            assert_eq!(serde_json::to_string(&variant).unwrap(), text);
            assert_eq!(serde_json::from_str::<GoalStatus>(text).unwrap(), variant);
        }
        assert!(serde_json::from_str::<GoalStatus>("\"archived\"").is_err());
        assert_eq!(GoalStatus::default(), GoalStatus::Draft);
    }

    // Parity: go_hive/internal/schemas/goal_test.go (extra allowed)
    #[test]
    fn extra_fields_round_trip() {
        let goal: Goal = serde_json::from_str(
            r#"{"id":"g","name":"N","description":"D","x":1,"nested":{"k":"v"}}"#,
        )
        .unwrap();
        assert_eq!(goal.extra["x"], json!(1));
        let encoded = serde_json::to_string(&goal).unwrap();
        assert!(encoded.contains(r#""x":1"#), "{encoded}");
        assert!(encoded.contains(r#""version":"1.0.0""#), "{encoded}");
        assert!(encoded.contains(r#""status":"draft""#), "{encoded}");
    }
}
