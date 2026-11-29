//! Declarative and export agent definitions.
//!
//! Trace: RT-23. Parity: `framework/loader/agent_loader.py::load_agent_config`
//! and `load_agent_export`, and `framework/schemas/agent_config.py`.
//!
//! `load_agent_config` reads the declarative `agent.json` shape (a top-level
//! `name` key); `load_agent_export` reads the legacy `{graph, goal}` export
//! shape. Both return `(GraphSpec, Goal)` exactly like upstream, including the
//! defaults, generated ids (`sc-0`, `c-0`, `e-<i>-<from>-<to>`), template
//! variable substitution and tool-access inheritance.

use std::collections::BTreeMap;

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::error::{LoaderError, LoaderResult};
use crate::model::{
    Constraint, EdgeCondition, EdgeSpec, Goal, GraphSpec, NodeSpec, SuccessCriterion,
};

/// The upstream rejection text for the removed `policy: "all"`.
pub const ERR_POLICY_ALL: &str = "tool policy 'all' is not allowed — list every tool explicitly in 'allowed' instead. This ensures agents only see the tools they need.";

fn default_policy() -> String {
    "explicit".into()
}

fn default_node_type() -> String {
    "event_loop".into()
}

fn default_edge_condition() -> String {
    "on_success".into()
}

fn default_priority() -> i64 {
    1
}

fn default_max_iterations() -> i64 {
    30
}

fn default_max_node_visits() -> i64 {
    1
}

fn default_entry_id() -> String {
    "default".into()
}

fn default_entry_name() -> String {
    "Default".into()
}

fn default_trigger_type() -> String {
    "manual".into()
}

fn default_isolation_level() -> String {
    "shared".into()
}

fn default_version() -> String {
    "1.0.0".into()
}

fn default_max_tokens() -> i64 {
    4096
}

fn default_conversation_mode() -> String {
    "continuous".into()
}

/// `AgentConfig.loop_config` default factory.
pub fn default_loop_config() -> Map<String, Value> {
    let mut map = Map::new();
    map.insert("max_iterations".to_string(), Value::from(100));
    map.insert("tool_call_budget".to_string(), Value::from(30));
    map.insert("max_context_tokens".to_string(), Value::from(180_000));
    map
}

/// Declarative tool access policy.
///
/// Parity: `agent_config.py::ToolAccessConfig` (alias `tools` for `allowed`,
/// `policy: "all"` rejected by a model validator).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ToolAccessConfig {
    #[serde(default = "default_policy")]
    pub policy: String,
    #[serde(default, alias = "tools")]
    pub allowed: Vec<String>,
    #[serde(default)]
    pub denied: Vec<String>,
}

impl Default for ToolAccessConfig {
    fn default() -> Self {
        Self {
            policy: default_policy(),
            allowed: Vec::new(),
            denied: Vec::new(),
        }
    }
}

impl ToolAccessConfig {
    /// Reject `policy: "all"`.
    pub fn validate(&self) -> LoaderResult<()> {
        if self.policy == "all" {
            return Err(LoaderError::Validation(ERR_POLICY_ALL.to_string()));
        }
        Ok(())
    }
}

/// One declarative node.
///
/// Parity: `agent_config.py::NodeConfig` (note `max_node_visits` defaults to 1
/// here even though `NodeSpec` defaults to 0).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NodeConfig {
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
}

/// One declarative edge.
///
/// Parity: `agent_config.py::EdgeConfig`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EdgeConfig {
    pub from_node: String,
    pub to_node: String,
    #[serde(default = "default_edge_condition")]
    pub condition: String,
    #[serde(default)]
    pub condition_expr: Option<String>,
    #[serde(default)]
    pub input_mapping: Map<String, Value>,
    #[serde(default = "default_priority")]
    pub priority: i64,
}

/// The declarative goal block.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GoalConfig {
    pub description: String,
    #[serde(default)]
    pub success_criteria: Vec<String>,
    #[serde(default)]
    pub constraints: Vec<String>,
}

/// One named entry point.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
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
}

/// Display metadata.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct MetadataConfig {
    #[serde(default)]
    pub intro_message: String,
}

/// One MCP server reference (parsed; connection is RT-08).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct McpServerRef {
    pub name: String,
    #[serde(default)]
    pub config: Option<Value>,
}

/// Top-level declarative agent configuration.
///
/// Parity: `agent_config.py::AgentConfig`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AgentConfig {
    pub name: String,
    #[serde(default = "default_version")]
    pub version: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub metadata: MetadataConfig,
    /// Template variables substituted into prompts via `{{var_name}}`.
    #[serde(default)]
    pub variables: BTreeMap<String, String>,
    pub goal: GoalConfig,
    pub nodes: Vec<NodeConfig>,
    #[serde(default)]
    pub edges: Vec<EdgeConfig>,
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
    pub mcp_servers: Vec<McpServerRef>,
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
}

fn template_regex() -> &'static Regex {
    static RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    // INFALLIBLE: constant pattern exercised by the unit tests.
    RE.get_or_init(|| Regex::new(r"\{\{(.+?)\}\}").expect("constant template regex"))
}

/// Resolve `{{variable_name}}` placeholders in `text`.
///
/// Parity: `_resolve_template_vars` — `None`/no variables returns the input
/// untouched, an unknown key keeps the original `{{...}}` token, and the key
/// is whitespace-trimmed.
pub fn resolve_template_vars(
    text: Option<&str>,
    variables: &BTreeMap<String, String>,
) -> Option<String> {
    let text = text?;
    if variables.is_empty() {
        return Some(text.to_string());
    }
    let regex = template_regex();
    Some(
        regex
            .replace_all(text, |captures: &regex::Captures<'_>| {
                let key = captures[1].trim();
                variables
                    .get(key)
                    .cloned()
                    .unwrap_or_else(|| captures[0].to_string())
            })
            .into_owned(),
    )
}

fn require_str(map: &Map<String, Value>, key: &str, context: &str) -> LoaderResult<String> {
    match map.get(key) {
        Some(Value::String(value)) => Ok(value.clone()),
        Some(_) => Err(LoaderError::Validation(format!(
            "{context}.{key} must be a string"
        ))),
        None => Err(LoaderError::Validation(format!(
            "{context}.{key} is required"
        ))),
    }
}

fn optional_string(
    map: &Map<String, Value>,
    key: &str,
    context: &str,
) -> LoaderResult<Option<String>> {
    match map.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) => Ok(Some(value.clone())),
        Some(_) => Err(LoaderError::Validation(format!(
            "{context}.{key} must be a string"
        ))),
    }
}

fn string_list(value: Option<&Value>, context: &str) -> LoaderResult<Vec<String>> {
    match value {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| {
                item.as_str().map(str::to_string).ok_or_else(|| {
                    LoaderError::Validation(format!("{context} must contain strings"))
                })
            })
            .collect(),
        Some(_) => Err(LoaderError::Validation(format!("{context} must be a list"))),
    }
}

fn string_map(value: Option<&Value>, context: &str) -> LoaderResult<BTreeMap<String, String>> {
    match value {
        None | Some(Value::Null) => Ok(BTreeMap::new()),
        Some(Value::Object(map)) => map
            .iter()
            .map(|(key, value)| {
                value
                    .as_str()
                    .map(|text| (key.clone(), text.to_string()))
                    .ok_or_else(|| {
                        LoaderError::Validation(format!("{context}.{key} must be a string"))
                    })
            })
            .collect(),
        Some(_) => Err(LoaderError::Validation(format!(
            "{context} must be an object"
        ))),
    }
}

fn value_i64(map: &Map<String, Value>, key: &str, fallback: i64) -> i64 {
    map.get(key).and_then(Value::as_i64).unwrap_or(fallback)
}

/// Build `(GraphSpec, Goal)` from a declarative agent config value.
///
/// Parity: `load_agent_config`.
pub fn load_agent_config(data: &Value) -> LoaderResult<(GraphSpec, Goal)> {
    let config: AgentConfig = serde_json::from_value(data.clone())
        .map_err(|error| LoaderError::Validation(error.to_string()))?;
    config.tools.validate()?;
    for node in &config.nodes {
        node.tools.validate()?;
    }

    let variables = config.variables.clone();

    let success_criteria = config
        .goal
        .success_criteria
        .iter()
        .enumerate()
        .map(|(index, description)| SuccessCriterion {
            id: format!("sc-{index}"),
            description: description.clone(),
            metric: "llm_judge".into(),
            evaluation_type: "success_rate".into(),
            target: Value::String(String::new()),
            weight: 1.0,
            met: false,
        })
        .collect();
    let constraints = config
        .goal
        .constraints
        .iter()
        .enumerate()
        .map(|(index, description)| Constraint::hard(format!("c-{index}"), description.clone()))
        .collect();
    let goal = Goal {
        id: format!("{}-goal", config.name),
        name: config.name.clone(),
        description: config.goal.description.clone(),
        success_criteria,
        constraints,
        ..Goal::new(
            format!("{}-goal", config.name),
            config.name.clone(),
            config.goal.description.clone(),
        )
    };

    let agent_tools_explicit =
        config.tools.policy == "explicit" && !config.tools.allowed.is_empty();

    let mut nodes = Vec::with_capacity(config.nodes.len());
    for node in &config.nodes {
        let (tools, tool_policy) =
            if node.tools.policy == "explicit" && !node.tools.allowed.is_empty() {
                (node.tools.allowed.clone(), "explicit".to_string())
            } else if node.tools.policy == "none" {
                (Vec::new(), "none".to_string())
            } else if agent_tools_explicit {
                (config.tools.allowed.clone(), config.tools.policy.clone())
            } else {
                (Vec::new(), config.tools.policy.clone())
            };

        nodes.push(NodeSpec {
            id: node.id.clone(),
            name: node
                .name
                .clone()
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| node.id.clone()),
            description: node.description.clone().unwrap_or_default(),
            node_type: node.node_type.clone(),
            input_keys: node.input_keys.clone(),
            output_keys: node.output_keys.clone(),
            nullable_output_keys: node.nullable_output_keys.clone(),
            system_prompt: resolve_template_vars(node.system_prompt.as_deref(), &variables),
            tools,
            tool_access_policy: tool_policy,
            model: node.model.clone(),
            function: None,
            routes: Map::new(),
            max_retries: node.max_retries.unwrap_or(3),
            retry_on: Vec::new(),
            max_node_visits: if node.max_node_visits != 1 {
                node.max_node_visits
            } else {
                0
            },
            client_facing: node.client_facing,
            success_criteria: node.success_criteria.clone(),
            failure_criteria: node.failure_criteria.clone(),
            skip_judge: node.skip_judge,
            max_iterations: node.max_iterations,
        });
    }

    let edges = config
        .edges
        .iter()
        .enumerate()
        .map(|(index, edge)| EdgeSpec {
            id: format!("e-{index}-{}-{}", edge.from_node, edge.to_node),
            source: edge.from_node.clone(),
            target: edge.to_node.clone(),
            condition: EdgeCondition::from_wire(&edge.condition),
            condition_expr: edge.condition_expr.clone(),
            input_mapping: edge.input_mapping.clone(),
            priority: edge.priority,
            description: String::new(),
        })
        .collect();

    let entry_points: BTreeMap<String, String> = if config.entry_points.is_empty() {
        [("default".to_string(), config.entry_node.clone())]
            .into_iter()
            .collect()
    } else {
        config
            .entry_points
            .iter()
            .map(|entry| {
                (
                    entry.id.clone(),
                    entry
                        .entry_node
                        .clone()
                        .filter(|node| !node.is_empty())
                        .unwrap_or_else(|| config.entry_node.clone()),
                )
            })
            .collect()
    };

    let graph = GraphSpec {
        id: format!("{}-graph", config.name),
        goal_id: goal.id.clone(),
        version: config.version.clone(),
        entry_node: config.entry_node.clone(),
        entry_points,
        terminal_nodes: config.terminal_nodes.clone(),
        pause_nodes: config.pause_nodes.clone(),
        nodes,
        edges,
        max_tokens: config.max_tokens,
        loop_config: config.loop_config.clone(),
        conversation_mode: config.conversation_mode.clone(),
        identity_prompt: resolve_template_vars(Some(&config.identity_prompt), &variables),
        ..GraphSpec::new(
            format!("{}-graph", config.name),
            goal.id.clone(),
            config.entry_node.clone(),
        )
    };

    Ok((graph, goal))
}

/// Build `(GraphSpec, Goal)` from an export-format value, resolving
/// `max_tokens` from the global configuration (upstream `get_max_tokens()`).
///
/// Parity: `load_agent_export`.
pub fn load_agent_export(data: &Value) -> LoaderResult<(GraphSpec, Goal)> {
    let max_tokens = hive_home::resolve()
        .map(|home| hive_conf::max_tokens(&home))
        .unwrap_or(hive_conf::DEFAULT_MAX_TOKENS);
    load_agent_export_with_max_tokens(data, max_tokens)
}

/// `load_agent_export` with an explicit `max_tokens` (test/host seam).
pub fn load_agent_export_with_max_tokens(
    data: &Value,
    max_tokens: i64,
) -> LoaderResult<(GraphSpec, Goal)> {
    let root = data
        .as_object()
        .ok_or_else(|| LoaderError::Validation("agent export must be an object".into()))?;
    let graph_data = root
        .get("graph")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let goal_data = root
        .get("goal")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();

    let mut nodes = Vec::new();
    if let Some(items) = graph_data.get("nodes") {
        let items = items
            .as_array()
            .ok_or_else(|| LoaderError::Validation("graph.nodes must be a list".into()))?;
        for item in items {
            let node: NodeSpec = serde_json::from_value(item.clone())
                .map_err(|error| LoaderError::Validation(error.to_string()))?;
            nodes.push(node);
        }
    }

    let mut edges = Vec::new();
    if let Some(items) = graph_data.get("edges") {
        let items = items
            .as_array()
            .ok_or_else(|| LoaderError::Validation("graph.edges must be a list".into()))?;
        for (index, item) in items.iter().enumerate() {
            let map = item.as_object().ok_or_else(|| {
                LoaderError::Validation(format!("graph.edges[{index}] must be an object"))
            })?;
            let context = format!("graph.edges[{index}]");
            let condition = optional_string(map, "condition", &context)?
                .map(|condition| EdgeCondition::from_wire(&condition))
                .unwrap_or_default();
            edges.push(EdgeSpec {
                id: require_str(map, "id", &context)?,
                source: require_str(map, "source", &context)?,
                target: require_str(map, "target", &context)?,
                condition,
                condition_expr: optional_string(map, "condition_expr", &context)?,
                input_mapping: match map.get("input_mapping") {
                    Some(value) => value.as_object().cloned().ok_or_else(|| {
                        LoaderError::Validation(format!(
                            "{context}.input_mapping must be an object"
                        ))
                    })?,
                    None => Map::new(),
                },
                priority: value_i64(map, "priority", 0),
                description: optional_string(map, "description", &context)?.unwrap_or_default(),
            });
        }
    }

    let mut entry_points = BTreeMap::new();
    if let Some(value) = graph_data.get("entry_points") {
        entry_points = string_map(Some(value), "graph.entry_points")?;
    }

    let graph = GraphSpec {
        id: optional_string(&graph_data, "id", "graph")?.unwrap_or_else(|| "agent-graph".into()),
        goal_id: optional_string(&graph_data, "goal_id", "graph")?.unwrap_or_default(),
        version: optional_string(&graph_data, "version", "graph")?
            .unwrap_or_else(|| "1.0.0".into()),
        entry_node: optional_string(&graph_data, "entry_node", "graph")?.unwrap_or_default(),
        entry_points,
        terminal_nodes: string_list(graph_data.get("terminal_nodes"), "graph.terminal_nodes")?,
        pause_nodes: string_list(graph_data.get("pause_nodes"), "graph.pause_nodes")?,
        nodes,
        edges,
        max_steps: value_i64(&graph_data, "max_steps", 100),
        max_retries_per_node: value_i64(&graph_data, "max_retries_per_node", 3),
        description: optional_string(&graph_data, "description", "graph")?.unwrap_or_default(),
        max_tokens,
        ..GraphSpec::new("agent-graph", "", "")
    };

    let mut success_criteria = Vec::new();
    if let Some(items) = goal_data.get("success_criteria") {
        let items = items.as_array().ok_or_else(|| {
            LoaderError::Validation("goal.success_criteria must be a list".into())
        })?;
        for (index, item) in items.iter().enumerate() {
            let map = item.as_object().ok_or_else(|| {
                LoaderError::Validation(format!("goal.success_criteria[{index}] must be an object"))
            })?;
            let context = format!("goal.success_criteria[{index}]");
            success_criteria.push(SuccessCriterion {
                id: require_str(map, "id", &context)?,
                description: require_str(map, "description", &context)?,
                metric: optional_string(map, "metric", &context)?.unwrap_or_default(),
                evaluation_type: optional_string(map, "type", &context)?
                    .unwrap_or_else(|| "success_rate".into()),
                target: map
                    .get("target")
                    .cloned()
                    .unwrap_or_else(|| Value::String(String::new())),
                weight: map.get("weight").and_then(Value::as_f64).unwrap_or(1.0),
                met: map.get("met").and_then(Value::as_bool).unwrap_or(false),
            });
        }
    }

    let mut constraints = Vec::new();
    if let Some(items) = goal_data.get("constraints") {
        let items = items
            .as_array()
            .ok_or_else(|| LoaderError::Validation("goal.constraints must be a list".into()))?;
        for (index, item) in items.iter().enumerate() {
            let map = item.as_object().ok_or_else(|| {
                LoaderError::Validation(format!("goal.constraints[{index}] must be an object"))
            })?;
            let context = format!("goal.constraints[{index}]");
            constraints.push(Constraint {
                id: require_str(map, "id", &context)?,
                description: require_str(map, "description", &context)?,
                constraint_type: optional_string(map, "constraint_type", &context)?
                    .unwrap_or_else(|| "hard".into()),
                category: optional_string(map, "category", &context)?
                    .unwrap_or_else(|| "safety".into()),
                check: optional_string(map, "check", &context)?.unwrap_or_default(),
            });
        }
    }

    let goal = Goal {
        id: optional_string(&goal_data, "id", "goal")?.unwrap_or_default(),
        name: optional_string(&goal_data, "name", "goal")?.unwrap_or_default(),
        description: optional_string(&goal_data, "description", "goal")?.unwrap_or_default(),
        success_criteria,
        constraints,
        ..Goal::new("", "", "")
    };

    Ok((graph, goal))
}

/// Whether `data` is the declarative shape (a top-level `name` key).
///
/// Parity: the runner's format auto-detection described in
/// `AgentLoader.load`'s docstring.
pub fn is_declarative(data: &Value) -> bool {
    data.as_object().is_some_and(|map| map.contains_key("name"))
}

/// Load either definition shape, auto-detecting it like the upstream runner.
pub fn load_agent_definition(data: &Value) -> LoaderResult<(GraphSpec, Goal)> {
    if is_declarative(data) {
        load_agent_config(data)
    } else {
        load_agent_export(data)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn declarative() -> Value {
        json!({
            "name": "lead-enrichment",
            "version": "2.0.0",
            "variables": {
                "spreadsheet_id": "1ZVx",
                "sheet_name": "contacts"
            },
            "goal": {
                "description": "Enrich leads",
                "success_criteria": ["All leads enriched"],
                "constraints": ["Browser-only research"]
            },
            "identity_prompt": "You are the lead agent for {{sheet_name}}.",
            "tools": {"policy": "explicit", "allowed": ["shared_tool"]},
            "nodes": [
                {
                    "id": "start",
                    "tools": {"policy": "explicit", "allowed": ["sheets_get"]},
                    "system_prompt": "Sheet {{spreadsheet_id}} / {{sheet_name}} / {{missing}}"
                },
                {
                    "id": "finish",
                    "node_type": "event_loop",
                    "max_node_visits": 2,
                    "client_facing": true,
                    "failure_criteria": "bad",
                    "max_retries": 5
                },
                {
                    "id": "no_tools",
                    "tools": {"policy": "none"}
                }
            ],
            "edges": [
                {"from_node": "start", "to_node": "finish"},
                {"from_node": "finish", "to_node": "no_tools", "condition": "on_failure", "priority": 4}
            ],
            "entry_node": "start",
            "terminal_nodes": ["finish"]
        })
    }

    #[test]
    fn declarative_config_builds_goal_and_defaults() {
        let (graph, goal) = load_agent_config(&declarative()).unwrap();
        assert_eq!(goal.id, "lead-enrichment-goal");
        assert_eq!(goal.name, "lead-enrichment");
        assert_eq!(goal.success_criteria[0].id, "sc-0");
        assert_eq!(goal.success_criteria[0].metric, "llm_judge");
        assert_eq!(goal.constraints[0].id, "c-0");
        assert_eq!(goal.constraints[0].constraint_type, "hard");

        assert_eq!(graph.id, "lead-enrichment-graph");
        assert_eq!(graph.version, "2.0.0");
        assert_eq!(graph.max_tokens, 4096);
        assert_eq!(graph.conversation_mode, "continuous");
        assert_eq!(graph.loop_config["max_iterations"], json!(100));
        assert_eq!(graph.entry_points.len(), 1);
        assert_eq!(graph.entry_points["default"], "start");
        assert_eq!(
            graph.identity_prompt.as_deref(),
            Some("You are the lead agent for contacts.")
        );
    }

    #[test]
    fn declarative_node_tools_inherit_agent_level_and_respect_none() {
        let (graph, _) = load_agent_config(&declarative()).unwrap();
        let start = graph.get_node("start").unwrap();
        assert_eq!(start.tools, vec!["sheets_get"]);
        assert_eq!(start.tool_access_policy, "explicit");
        assert_eq!(start.name, "start");

        let finish = graph.get_node("finish").unwrap();
        assert_eq!(finish.tools, vec!["shared_tool"]);
        assert_eq!(finish.tool_access_policy, "explicit");
        assert_eq!(finish.max_node_visits, 2);
        assert!(finish.client_facing);
        assert_eq!(finish.max_retries, 5);
        assert_eq!(finish.failure_criteria.as_deref(), Some("bad"));

        let no_tools = graph.get_node("no_tools").unwrap();
        assert!(no_tools.tools.is_empty());
        assert_eq!(no_tools.tool_access_policy, "none");
    }

    #[test]
    fn declarative_template_vars_keep_unknown_tokens() {
        let (graph, _) = load_agent_config(&declarative()).unwrap();
        let start = graph.get_node("start").unwrap();
        assert_eq!(
            start.system_prompt.as_deref(),
            Some("Sheet 1ZVx / contacts / {{missing}}")
        );
    }

    #[test]
    fn declarative_edges_get_generated_ids_and_defaults() {
        let (graph, _) = load_agent_config(&declarative()).unwrap();
        assert_eq!(graph.edges[0].id, "e-0-start-finish");
        assert_eq!(graph.edges[0].condition, EdgeCondition::OnSuccess);
        assert_eq!(graph.edges[0].priority, 1);
        assert_eq!(graph.edges[1].condition, EdgeCondition::OnFailure);
        assert_eq!(graph.edges[1].priority, 4);
    }

    #[test]
    fn declarative_entry_points_override_and_fall_back() {
        let mut value = declarative();
        value["entry_points"] = json!([
            {"id": "default", "entry_node": "start"},
            {"id": "resume", "entry_node": "finish"},
            {"id": "implicit"}
        ]);
        let (graph, _) = load_agent_config(&value).unwrap();
        assert_eq!(graph.entry_points["resume"], "finish");
        assert_eq!(graph.entry_points["implicit"], "start");
    }

    #[test]
    fn declarative_rejects_policy_all_with_upstream_text() {
        let mut value = declarative();
        value["nodes"][0]["tools"] = json!({"policy": "all", "allowed": ["x"]});
        let error = load_agent_config(&value).unwrap_err();
        assert_eq!(error.to_string(), ERR_POLICY_ALL);
    }

    #[test]
    fn declarative_requires_name_goal_nodes_and_entry_node() {
        for key in ["name", "goal", "nodes", "entry_node"] {
            let mut value = declarative();
            value.as_object_mut().unwrap().remove(key);
            assert!(
                load_agent_config(&value).is_err(),
                "missing {key} must fail"
            );
        }
    }

    fn export() -> Value {
        json!({
            "graph": {
                "id": "calc-graph",
                "goal_id": "calc-goal",
                "version": "1.2.3",
                "entry_node": "calc",
                "terminal_nodes": ["calc"],
                "nodes": [
                    {
                        "id": "calc",
                        "name": "Calculator",
                        "description": "does math",
                        "tools": ["add"],
                        "system_prompt": "be exact",
                        "extra_field": "ignored"
                    }
                ],
                "edges": []
            },
            "goal": {
                "id": "calc-goal",
                "name": "Calc",
                "description": "calculate",
                "success_criteria": [
                    {"id": "acc", "description": "correct", "metric": "output_equals", "target": "42"}
                ],
                "constraints": [
                    {"id": "safe", "description": "no crash"}
                ]
            }
        })
    }

    #[test]
    fn export_loader_builds_nodes_edges_and_goal_defaults() {
        let (graph, goal) = load_agent_export_with_max_tokens(&export(), 9000).unwrap();
        assert_eq!(graph.id, "calc-graph");
        assert_eq!(graph.version, "1.2.3");
        assert_eq!(graph.max_tokens, 9000);
        assert_eq!(graph.max_steps, 100);
        assert_eq!(graph.max_retries_per_node, 3);
        assert_eq!(graph.nodes[0].node_type, "event_loop");
        assert_eq!(graph.nodes[0].tool_access_policy, "explicit");
        assert_eq!(goal.success_criteria[0].weight, 1.0);
        assert_eq!(goal.success_criteria[0].target, json!("42"));
        assert_eq!(goal.constraints[0].constraint_type, "hard");
        assert_eq!(goal.constraints[0].category, "safety");
    }

    #[test]
    fn export_loader_defaults_graph_metadata() {
        let (graph, goal) =
            load_agent_export_with_max_tokens(&json!({"graph": {}, "goal": {}}), 4096).unwrap();
        assert_eq!(graph.id, "agent-graph");
        assert_eq!(graph.version, "1.0.0");
        assert_eq!(graph.entry_node, "");
        assert!(graph.nodes.is_empty());
        assert_eq!(goal.id, "");
        assert!(goal.success_criteria.is_empty());
    }

    #[test]
    fn export_loader_maps_unknown_edge_condition_to_on_success() {
        let value = json!({
            "graph": {
                "entry_node": "a",
                "nodes": [
                    {"id": "a", "name": "A", "description": ""},
                    {"id": "b", "name": "B", "description": ""}
                ],
                "edges": [{"id": "e", "source": "a", "target": "b", "condition": "weird"}]
            },
            "goal": {}
        });
        let (graph, _) = load_agent_export_with_max_tokens(&value, 1).unwrap();
        assert_eq!(graph.edges[0].condition, EdgeCondition::OnSuccess);
        assert_eq!(graph.edges[0].priority, 0);
    }

    #[test]
    fn export_loader_rejects_nodes_missing_required_fields() {
        let value = json!({"graph": {"nodes": [{"id": "a"}]}, "goal": {}});
        assert!(load_agent_export_with_max_tokens(&value, 1).is_err());
    }

    #[test]
    fn definition_auto_detection_uses_top_level_name() {
        assert!(is_declarative(&declarative()));
        assert!(!is_declarative(&export()));
        let (graph, _) = load_agent_definition(&export()).unwrap();
        assert_eq!(graph.id, "calc-graph");
        let (graph, _) = load_agent_definition(&declarative()).unwrap();
        assert_eq!(graph.id, "lead-enrichment-graph");
    }

    #[test]
    fn template_resolution_handles_none_empty_and_non_ascii() {
        let vars: BTreeMap<String, String> = [("名字".to_string(), "蜜蜂".to_string())]
            .into_iter()
            .collect();
        assert_eq!(resolve_template_vars(None, &vars), None);
        assert_eq!(
            resolve_template_vars(Some("你好 {{ 名字 }}!"), &vars).as_deref(),
            Some("你好 蜜蜂!")
        );
        assert_eq!(
            resolve_template_vars(Some("{{unknown}}"), &vars).as_deref(),
            Some("{{unknown}}")
        );
        assert_eq!(
            resolve_template_vars(Some("no vars"), &BTreeMap::new()).as_deref(),
            Some("no vars")
        );
    }

    #[test]
    fn declarative_accepts_tools_alias_for_allowed() {
        let value: ToolAccessConfig =
            serde_json::from_value(json!({"policy": "explicit", "tools": ["a"]})).unwrap();
        assert_eq!(value.allowed, vec!["a"]);
    }

    #[test]
    fn declarative_handles_non_ascii_names_and_edges() {
        let mut value = declarative();
        value["name"] = json!("殖民");
        value["nodes"][0]["id"] = json!("开始");
        value["edges"] = json!([{"from_node": "开始", "to_node": "完成"}]);
        value["entry_node"] = json!("开始");
        value["terminal_nodes"] = json!(["完成"]);
        value["nodes"][1]["id"] = json!("完成");
        let (graph, goal) = load_agent_config(&value).unwrap();
        assert_eq!(goal.id, "殖民-goal");
        assert_eq!(graph.edges[0].id, "e-0-开始-完成");
    }
}
