//! Declarative agent configuration schema.
//!
//! Trace: DATA-02. Upstream: `framework/schemas/agent_config.py`; reference:
//! go_hive/go-hive/internal/schemas/agent_config.go.

use indexmap::IndexMap;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value, json};

use crate::error::SchemaError;

/// The exact upstream error text for `policy: "all"`.
pub const ERR_POLICY_ALL: &str = "tool policy 'all' is not allowed — list every tool explicitly in 'allowed' instead. This ensures agents only see the tools they need.";

fn default_policy() -> String {
    "explicit".to_string()
}

fn default_node_type() -> String {
    "event_loop".to_string()
}

fn default_max_iterations() -> i64 {
    30
}

fn default_max_node_visits() -> i64 {
    1
}

fn default_edge_condition() -> String {
    "on_success".to_string()
}

fn default_priority() -> i64 {
    1
}

fn default_entry_id() -> String {
    "default".to_string()
}

fn default_entry_name() -> String {
    "Default".to_string()
}

fn default_trigger_type() -> String {
    "manual".to_string()
}

fn default_isolation_level() -> String {
    "shared".to_string()
}

fn default_version() -> String {
    "1.0.0".to_string()
}

fn default_max_tokens() -> i64 {
    4096
}

fn default_conversation_mode() -> String {
    "continuous".to_string()
}

/// `AgentConfig.loop_config` default factory.
#[must_use]
pub fn default_loop_config() -> Map<String, Value> {
    let mut map = Map::new();
    map.insert("max_iterations".to_string(), json!(100));
    map.insert("tool_call_budget".to_string(), json!(30));
    map.insert("max_context_tokens".to_string(), json!(180_000));
    map
}

/// Declarative tool access policy.
///
/// `explicit` (default) grants only `allowed`; `none` grants nothing; `all` is
/// rejected by [`ToolAccessConfig::validate`]. The `allowed` field is
/// serialized under its own name but accepts the upstream alias `tools` on
/// input (`populate_by_name=True`).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ToolAccessConfig {
    /// One of `explicit` / `none`.
    pub policy: String,
    /// Tool names when `policy == "explicit"` (alias: `tools`).
    #[serde(alias = "tools")]
    pub allowed: Vec<String>,
    /// Tool names to deny (applied after `allowed`).
    pub denied: Vec<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl Default for ToolAccessConfig {
    fn default() -> Self {
        Self {
            policy: default_policy(),
            allowed: Vec::new(),
            denied: Vec::new(),
            extra: Map::new(),
        }
    }
}

impl ToolAccessConfig {
    /// Reject `policy: "all"`, mirroring the Pydantic `model_validator`.
    pub fn validate(&self) -> Result<(), SchemaError> {
        if self.policy == "all" {
            return Err(SchemaError::PolicyAll(ERR_POLICY_ALL.to_string()));
        }
        Ok(())
    }
}

impl<'de> Deserialize<'de> for ToolAccessConfig {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Wire {
            #[serde(default = "default_policy")]
            policy: String,
            #[serde(default, alias = "tools")]
            allowed: Vec<String>,
            #[serde(default)]
            denied: Vec<String>,
            #[serde(flatten)]
            extra: Map<String, Value>,
        }
        let wire = Wire::deserialize(deserializer)?;
        let config = Self {
            policy: wire.policy,
            allowed: wire.allowed,
            denied: wire.denied,
            extra: wire.extra,
        };
        config.validate().map_err(serde::de::Error::custom)?;
        Ok(config)
    }
}

/// Declarative node definition.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NodeConfig {
    /// Node identifier (required; no default).
    pub id: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default = "default_node_type")]
    pub node_type: String,
    #[serde(default)]
    pub system_prompt: Option<String>,
    #[serde(default)]
    pub tools: ToolAccessConfig,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub input_keys: Vec<String>,
    #[serde(default)]
    pub output_keys: Vec<String>,
    #[serde(default)]
    pub nullable_output_keys: Vec<String>,
    #[serde(default = "default_max_iterations")]
    pub max_iterations: i64,
    #[serde(default = "default_max_node_visits")]
    pub max_node_visits: i64,
    #[serde(default)]
    pub client_facing: bool,
    #[serde(default)]
    pub success_criteria: Option<String>,
    #[serde(default)]
    pub failure_criteria: Option<String>,
    #[serde(default)]
    pub skip_judge: bool,
    #[serde(default)]
    pub max_retries: Option<i64>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl NodeConfig {
    /// Validate the nested tool policy.
    pub fn validate(&self) -> Result<(), SchemaError> {
        self.tools.validate()
    }
}

/// Declarative edge definition.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EdgeConfig {
    /// Source node ID (required).
    pub from_node: String,
    /// Target node ID (required).
    pub to_node: String,
    #[serde(default = "default_edge_condition")]
    pub condition: String,
    #[serde(default)]
    pub condition_expr: Option<String>,
    #[serde(default)]
    pub input_mapping: IndexMap<String, String>,
    #[serde(default = "default_priority")]
    pub priority: i64,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// Simplified goal definition for declarative config.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GoalConfig {
    /// Goal description (required).
    pub description: String,
    #[serde(default)]
    pub success_criteria: Vec<String>,
    #[serde(default)]
    pub constraints: Vec<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// Entry point configuration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EntryPointConfig {
    #[serde(default = "default_entry_id")]
    pub id: String,
    #[serde(default = "default_entry_name")]
    pub name: String,
    #[serde(default)]
    pub entry_node: Option<String>,
    #[serde(default = "default_trigger_type")]
    pub trigger_type: String,
    #[serde(default)]
    pub trigger_config: Map<String, Value>,
    #[serde(default = "default_isolation_level")]
    pub isolation_level: String,
    #[serde(default)]
    pub max_concurrent: Option<i64>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// Reference to an MCP server to connect for this agent.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MCPServerRef {
    /// Server name (required).
    pub name: String,
    #[serde(default)]
    pub config: Option<Map<String, Value>>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// Agent metadata for display / intro messages.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct MetadataConfig {
    #[serde(default)]
    pub intro_message: String,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// Top-level declarative agent configuration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentConfig {
    /// Agent name (required).
    pub name: String,
    #[serde(default = "default_version")]
    pub version: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub metadata: MetadataConfig,
    /// Template variables substituted into prompts via `{{var_name}}`.
    #[serde(default)]
    pub variables: IndexMap<String, String>,
    /// Goal definition (required).
    pub goal: GoalConfig,
    /// Graph nodes (required).
    pub nodes: Vec<NodeConfig>,
    /// Graph edges (required).
    pub edges: Vec<EdgeConfig>,
    /// Entry node ID (required).
    pub entry_node: String,
    #[serde(default)]
    pub terminal_nodes: Vec<String>,
    #[serde(default)]
    pub pause_nodes: Vec<String>,
    #[serde(default)]
    pub entry_points: Vec<EntryPointConfig>,
    #[serde(default)]
    pub tools: ToolAccessConfig,
    #[serde(default)]
    pub mcp_servers: Vec<MCPServerRef>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default = "default_max_tokens")]
    pub max_tokens: i64,
    #[serde(default = "default_conversation_mode")]
    pub conversation_mode: String,
    #[serde(default)]
    pub identity_prompt: String,
    #[serde(default = "default_loop_config")]
    pub loop_config: Map<String, Value>,
    #[serde(default)]
    pub pipeline: Map<String, Value>,
    #[serde(default)]
    pub max_cost_per_run: Option<f64>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl AgentConfig {
    /// Validate the agent-level tool policy and every node's policy.
    pub fn validate(&self) -> Result<(), SchemaError> {
        self.tools.validate()?;
        for node in &self.nodes {
            node.validate()?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Parity: go_hive/internal/schemas/parity_test.go::TestExplicitZeroIsNotNormalised
    #[test]
    fn defaults_apply_only_when_absent() {
        let input = r#"{
            "name":"a","goal":{"description":"d"},
            "nodes":[{"id":"n","max_iterations":0,"max_node_visits":0}],
            "edges":[{"from_node":"n","to_node":"n","priority":0}],
            "entry_node":"n","max_tokens":0
        }"#;
        let config: AgentConfig = serde_json::from_str(input).unwrap();
        assert_eq!(config.max_tokens, 0);
        assert_eq!(config.nodes[0].max_iterations, 0);
        assert_eq!(config.nodes[0].max_node_visits, 0);
        assert_eq!(config.edges[0].priority, 0);

        let encoded = serde_json::to_string(&config).unwrap();
        for expected in [
            r#""max_tokens":0"#,
            r#""max_iterations":0"#,
            r#""max_node_visits":0"#,
            r#""priority":0"#,
        ] {
            assert!(
                encoded.contains(expected),
                "missing {expected} in {encoded}"
            );
        }

        let defaulted: AgentConfig = serde_json::from_str(
            r#"{"name":"a","goal":{"description":"d"},"nodes":[{"id":"n"}],"edges":[{"from_node":"n","to_node":"n"}],"entry_node":"n"}"#,
        )
        .unwrap();
        assert_eq!(defaulted.max_tokens, 4096);
        assert_eq!(defaulted.nodes[0].max_iterations, 30);
        assert_eq!(defaulted.nodes[0].max_node_visits, 1);
        assert_eq!(defaulted.edges[0].priority, 1);
        assert_eq!(defaulted.version, "1.0.0");
        assert_eq!(defaulted.conversation_mode, "continuous");
        assert_eq!(defaulted.loop_config["max_iterations"], json!(100));
        assert_eq!(defaulted.loop_config["tool_call_budget"], json!(30));
        assert_eq!(defaulted.loop_config["max_context_tokens"], json!(180_000));
    }

    // Parity: go_hive/internal/schemas/agent_config.go::ToolAccessConfig (alias
    // `tools` on input, `allowed` on output, `all` rejected).
    #[test]
    fn tool_access_alias_and_policy() {
        let config: ToolAccessConfig =
            serde_json::from_str(r#"{"policy":"explicit","tools":["a","b"]}"#).unwrap();
        assert_eq!(config.allowed, vec!["a".to_string(), "b".to_string()]);
        let encoded = serde_json::to_string(&config).unwrap();
        assert!(encoded.contains(r#""allowed":["a","b"]"#), "{encoded}");
        assert!(!encoded.contains(r#""tools""#), "{encoded}");

        let err = serde_json::from_str::<ToolAccessConfig>(r#"{"policy":"all"}"#).unwrap_err();
        assert!(err.to_string().contains("tool policy 'all' is not allowed"));
    }

    // Parity: go_hive/internal/schemas/parity_test.go::TestRequiredFieldsRejectedLikePydantic
    #[test]
    fn required_fields_rejected() {
        assert!(
            serde_json::from_str::<AgentConfig>(
                r#"{"name":"a","goal":{"description":"d"},"nodes":[],"edges":[]}"#
            )
            .is_err()
        );
        assert!(serde_json::from_str::<NodeConfig>(r#"{"max_iterations":1}"#).is_err());
        assert!(serde_json::from_str::<EdgeConfig>(r#"{"from_node":"a"}"#).is_err());
        assert!(serde_json::from_str::<GoalConfig>("{}").is_err());
        assert!(serde_json::from_str::<MCPServerRef>("{}").is_err());
    }

    // Parity: go_hive/internal/schemas/agent_config.go (unknown fields are
    // preserved: Pydantic extra="allow").
    #[test]
    fn unknown_fields_round_trip() {
        let config: AgentConfig = serde_json::from_str(
            r#"{"name":"a","goal":{"description":"d"},"nodes":[],"edges":[],"entry_node":"n","custom_key":42}"#,
        )
        .unwrap();
        assert_eq!(config.extra["custom_key"], json!(42));
        let encoded = serde_json::to_string(&config).unwrap();
        assert!(encoded.contains(r#""custom_key":42"#), "{encoded}");
    }

    // Parity: framework/schemas/agent_config.py::EntryPointConfig (defaults).
    #[test]
    fn entry_point_defaults() {
        let entry: EntryPointConfig = serde_json::from_str("{}").unwrap();
        assert_eq!(entry.id, "default");
        assert_eq!(entry.name, "Default");
        assert_eq!(entry.trigger_type, "manual");
        assert_eq!(entry.isolation_level, "shared");
        assert!(entry.trigger_config.is_empty());
    }
}
