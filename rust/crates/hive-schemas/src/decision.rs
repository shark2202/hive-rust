//! Decision schema — the atomic unit of agent behaviour.
//!
//! Trace: DATA-02. Upstream: `framework/schemas/decision.py`; reference:
//! go_hive/go-hive/internal/schemas/decision.go.

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Value};

use crate::error::SchemaError;
use crate::timestamp::Timestamp;
use crate::util::{de_unit_interval, default_one, default_true, value_of};

/// Types of decisions an agent can make.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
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
    /// User-defined decision type.
    #[default]
    Custom,
}

fn default_confidence() -> f64 {
    0.5
}

/// One possible choice the agent could make.
///
/// Named `Option` upstream; `DecisionOption` avoids shadowing [`std::option::Option`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DecisionOption {
    /// Option identifier (required).
    pub id: String,
    /// Human-readable description (required).
    pub description: String,
    /// `tool_call` | `generate` | `delegate` (required).
    pub action_type: String,
    #[serde(default)]
    pub action_params: Map<String, Value>,
    #[serde(default)]
    pub pros: Vec<String>,
    #[serde(default)]
    pub cons: Vec<String>,
    /// Agent's confidence in this option, 0-1 (default 0.5).
    #[serde(default = "default_confidence")]
    pub confidence: f64,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// What actually happened when a decision was executed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Outcome {
    /// Whether the action succeeded (required).
    pub success: bool,
    /// The actual output; defaults to `None` (JSON `null`).
    #[serde(default)]
    pub result: Value,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub state_changes: Map<String, Value>,
    #[serde(default)]
    pub tokens_used: i64,
    #[serde(default)]
    pub latency_ms: i64,
    #[serde(default)]
    pub summary: String,
    #[serde(default = "Timestamp::now")]
    pub timestamp: Timestamp,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// Post-hoc evaluation of whether a decision was good.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DecisionEvaluation {
    #[serde(default = "default_true")]
    pub goal_aligned: bool,
    /// 0-1 inclusive (`ge=0.0, le=1.0`).
    #[serde(default = "default_one", deserialize_with = "de_unit_interval")]
    pub alignment_score: f64,
    #[serde(default)]
    pub better_option_existed: bool,
    #[serde(default)]
    pub better_option_id: Option<String>,
    #[serde(default)]
    pub why_better: Option<String>,
    /// 0-1 inclusive (`ge=0.0, le=1.0`).
    #[serde(default = "default_one", deserialize_with = "de_unit_interval")]
    pub outcome_quality: f64,
    #[serde(default)]
    pub contributed_to_success: Option<bool>,
    #[serde(default)]
    pub explanation: String,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl DecisionEvaluation {
    /// Re-check the `ge`/`le` constraints (also enforced while deserializing).
    pub fn validate(&self) -> Result<(), SchemaError> {
        if !(0.0..=1.0).contains(&self.alignment_score) {
            return Err(SchemaError::OutOfRange {
                field: "alignment_score",
                min: 0.0,
                max: 1.0,
            });
        }
        if !(0.0..=1.0).contains(&self.outcome_quality) {
            return Err(SchemaError::OutOfRange {
                field: "outcome_quality",
                min: 0.0,
                max: 1.0,
            });
        }
        Ok(())
    }
}

/// The atomic unit of agent behaviour.
#[derive(Debug, Clone, PartialEq)]
pub struct Decision {
    pub id: String,
    pub timestamp: Timestamp,
    pub node_id: String,
    /// What the agent was trying to do (required).
    pub intent: String,
    pub decision_type: DecisionType,
    pub options: Vec<DecisionOption>,
    pub chosen_option_id: String,
    pub reasoning: String,
    pub active_constraints: Vec<String>,
    pub input_context: Map<String, Value>,
    pub outcome: Option<Outcome>,
    pub evaluation: Option<DecisionEvaluation>,
    pub extra: Map<String, Value>,
}

impl Decision {
    /// Get the option that was chosen (`chosen_option` computed field).
    #[must_use]
    pub fn chosen_option(&self) -> Option<&DecisionOption> {
        self.options
            .iter()
            .find(|option| option.id == self.chosen_option_id)
    }

    /// Did this decision's execution succeed? (`was_successful`)
    #[must_use]
    pub fn was_successful(&self) -> bool {
        self.outcome.as_ref().is_some_and(|outcome| outcome.success)
    }

    /// Was this evaluated as a good decision? (`was_good_decision`)
    #[must_use]
    pub fn was_good_decision(&self) -> bool {
        match &self.evaluation {
            None => self.was_successful(),
            Some(evaluation) => evaluation.goal_aligned && evaluation.outcome_quality > 0.5,
        }
    }

    /// One-line summary for Builder.
    #[must_use]
    pub fn summary_for_builder(&self) -> String {
        let status = if self.was_successful() { "✓" } else { "✗" };
        let quality = self
            .evaluation
            .as_ref()
            .map(|evaluation| format!(" [quality: {:.1}]", evaluation.outcome_quality))
            .unwrap_or_default();
        let action = self
            .chosen_option()
            .map_or("unknown action", |option| option.description.as_str());
        format!(
            "{status} [{}] {} → {action}{quality}",
            self.node_id, self.intent
        )
    }
}

impl Serialize for Decision {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = Map::new();
        map.insert("id".to_string(), Value::String(self.id.clone()));
        map.insert("timestamp".to_string(), value_of(&self.timestamp)?);
        map.insert("node_id".to_string(), Value::String(self.node_id.clone()));
        map.insert("intent".to_string(), Value::String(self.intent.clone()));
        map.insert("decision_type".to_string(), value_of(&self.decision_type)?);
        map.insert("options".to_string(), value_of(&self.options)?);
        map.insert(
            "chosen_option_id".to_string(),
            Value::String(self.chosen_option_id.clone()),
        );
        map.insert(
            "reasoning".to_string(),
            Value::String(self.reasoning.clone()),
        );
        map.insert(
            "active_constraints".to_string(),
            value_of(&self.active_constraints)?,
        );
        map.insert(
            "input_context".to_string(),
            Value::Object(self.input_context.clone()),
        );
        map.insert("outcome".to_string(), value_of(&self.outcome)?);
        map.insert("evaluation".to_string(), value_of(&self.evaluation)?);
        map.insert(
            "chosen_option".to_string(),
            match self.chosen_option() {
                Some(option) => value_of(option)?,
                None => Value::Null,
            },
        );
        map.insert(
            "was_successful".to_string(),
            Value::Bool(self.was_successful()),
        );
        map.insert(
            "was_good_decision".to_string(),
            Value::Bool(self.was_good_decision()),
        );
        for (key, value) in &self.extra {
            map.entry(key.clone()).or_insert_with(|| value.clone());
        }
        map.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for Decision {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        // The computed fields are accepted and recomputed rather than kept as
        // extras, matching the reference port.
        #[derive(Deserialize)]
        #[allow(dead_code)]
        struct Wire {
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
            #[serde(rename = "chosen_option", default)]
            chosen_option: Value,
            #[serde(rename = "was_successful", default)]
            was_successful: Value,
            #[serde(rename = "was_good_decision", default)]
            was_good_decision: Value,
            #[serde(flatten)]
            extra: Map<String, Value>,
        }
        let wire = Wire::deserialize(deserializer)?;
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sample_decision() -> Decision {
        Decision {
            id: "d1".to_string(),
            timestamp: Timestamp::now(),
            node_id: "node_1".to_string(),
            intent: "Pick a greeting".to_string(),
            decision_type: DecisionType::ToolSelection,
            options: vec![DecisionOption {
                id: "hello".to_string(),
                description: "Say hello".to_string(),
                action_type: "generate".to_string(),
                action_params: Map::new(),
                pros: Vec::new(),
                cons: Vec::new(),
                confidence: 0.5,
                extra: Map::new(),
            }],
            chosen_option_id: "hello".to_string(),
            reasoning: "warm".to_string(),
            active_constraints: Vec::new(),
            input_context: Map::new(),
            outcome: None,
            evaluation: None,
            extra: Map::new(),
        }
    }

    // Parity: framework/schemas/decision.py::DecisionType (enum variants)
    #[test]
    fn decision_type_values() {
        for (variant, text) in [
            (DecisionType::ToolSelection, "\"tool_selection\""),
            (DecisionType::ParameterChoice, "\"parameter_choice\""),
            (DecisionType::PathChoice, "\"path_choice\""),
            (DecisionType::OutputFormat, "\"output_format\""),
            (DecisionType::RetryStrategy, "\"retry_strategy\""),
            (DecisionType::Delegation, "\"delegation\""),
            (DecisionType::Termination, "\"termination\""),
            (DecisionType::Custom, "\"custom\""),
        ] {
            assert_eq!(serde_json::to_string(&variant).unwrap(), text);
            let decoded: DecisionType = serde_json::from_str(text).unwrap();
            assert_eq!(decoded, variant);
        }
        assert!(serde_json::from_str::<DecisionType>("\"bogus\"").is_err());
        assert_eq!(DecisionType::default(), DecisionType::Custom);
    }

    // Parity: go_hive/internal/schemas/parity_test.go::TestExplicitZeroIsNotNormalised
    #[test]
    fn confidence_default_and_explicit_zero() {
        let defaulted: DecisionOption =
            serde_json::from_str(r#"{"id":"o","description":"d","action_type":"generate"}"#)
                .unwrap();
        assert_eq!(defaulted.confidence, 0.5);
        let zero: DecisionOption = serde_json::from_str(
            r#"{"id":"o","description":"d","action_type":"generate","confidence":0}"#,
        )
        .unwrap();
        assert_eq!(zero.confidence, 0.0);
        let encoded = serde_json::to_string(&zero).unwrap();
        assert!(encoded.contains(r#""confidence":0.0"#), "{encoded}");
    }

    // Parity: go_hive/internal/schemas/parity_test.go::TestRequiredFieldsRejectedLikePydantic
    #[test]
    fn required_fields_rejected() {
        assert!(serde_json::from_str::<DecisionOption>(r#"{"id":"o","description":"d"}"#).is_err());
        assert!(serde_json::from_str::<Outcome>(r#"{"result":1}"#).is_err());
        assert!(serde_json::from_str::<Decision>(r#"{"id":"d","intent":"i"}"#).is_err());
    }

    // Parity: framework/schemas/decision.py::DecisionEvaluation (ge/le validators)
    #[test]
    fn evaluation_range_is_enforced() {
        let ok: DecisionEvaluation = serde_json::from_str("{}").unwrap();
        assert!(ok.goal_aligned);
        assert_eq!(ok.alignment_score, 1.0);
        assert_eq!(ok.outcome_quality, 1.0);
        assert!(ok.validate().is_ok());

        assert!(serde_json::from_str::<DecisionEvaluation>(r#"{"alignment_score":1.5}"#).is_err());
        assert!(serde_json::from_str::<DecisionEvaluation>(r#"{"outcome_quality":-0.1}"#).is_err());

        let mut invalid = ok.clone();
        invalid.alignment_score = 2.0;
        assert!(matches!(
            invalid.validate(),
            Err(SchemaError::OutOfRange {
                field: "alignment_score",
                ..
            })
        ));
    }

    // Parity: framework/schemas/decision.py::Decision computed fields
    #[test]
    fn computed_fields_serialize() {
        let mut decision = sample_decision();
        assert!(!decision.was_successful());
        assert!(!decision.was_good_decision());
        assert_eq!(
            decision.summary_for_builder(),
            "✗ [node_1] Pick a greeting → Say hello"
        );
        decision.outcome = Some(Outcome {
            success: true,
            result: Value::Null,
            error: None,
            state_changes: Map::new(),
            tokens_used: 10,
            latency_ms: 100,
            summary: "done".to_string(),
            timestamp: Timestamp::now(),
            extra: Map::new(),
        });
        assert!(decision.was_successful());
        assert!(decision.was_good_decision());

        let encoded = serde_json::to_string(&decision).unwrap();
        assert!(
            encoded.contains(r#""chosen_option":{"id":"hello""#),
            "{encoded}"
        );
        assert!(encoded.contains(r#""was_successful":true"#), "{encoded}");
        assert!(encoded.contains(r#""was_good_decision":true"#), "{encoded}");
        let decoded: Decision = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded.chosen_option_id, "hello");
        assert!(decoded.was_successful());
        // Computed keys do not leak into extras.
        assert!(!decoded.extra.contains_key("chosen_option"));
        assert!(!decoded.extra.contains_key("was_successful"));
    }

    // Parity: go_hive/internal/schemas/decision.go (extra allow)
    #[test]
    fn unknown_fields_round_trip() {
        let decision: Decision = serde_json::from_str(
            r#"{"id":"d","node_id":"n","intent":"i","decision_type":"custom","note":{"a":1}}"#,
        )
        .unwrap();
        assert_eq!(decision.extra["note"], json!({"a": 1}));
        assert_eq!(decision.decision_type, DecisionType::Custom);
        let encoded = serde_json::to_string(&decision).unwrap();
        assert!(encoded.contains(r#""note":{"a":1}"#), "{encoded}");
        assert!(encoded.contains(r#""decision_type":"custom""#), "{encoded}");
        assert!(encoded.contains(r#""chosen_option":null"#), "{encoded}");
    }

    // Parity: framework/schemas/decision.py::Outcome (result: Any = None).
    #[test]
    fn outcome_result_defaults_to_null() {
        let outcome: Outcome = serde_json::from_str(r#"{"success":false}"#).unwrap();
        assert_eq!(outcome.result, Value::Null);
        assert_eq!(outcome.tokens_used, 0);
        let encoded = serde_json::to_string(&outcome).unwrap();
        assert!(encoded.contains(r#""result":null"#), "{encoded}");
    }
}
