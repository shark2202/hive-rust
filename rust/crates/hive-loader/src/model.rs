//! Graph, goal, node and edge models constructed by the loader.
//!
//! Trace: RT-23 (the loader needs them to load definitions) consuming the
//! RT-13 model surface. Parity: `framework/orchestrator/goal.py`,
//! `edge.py::EdgeSpec`/`GraphSpec`, `node.py::NodeSpec`; reference
//! `go_hive/go-hive/internal/schemas` (goal) and `internal/agentloop`
//! (agent spec conversion).
//!
//! These are loader-local value types: `hive-schemas` owns the persisted
//! session/checkpoint shapes, while the orchestrator runtime crate is not a
//! dependency of RT-23 (ADR-007 keeps crates independent). Fields, defaults,
//! and validation messages follow the Python models exactly.
//!
//! R-012: collections that reach an observable boundary are `Vec`s in upstream
//! insertion order or sorted explicitly; no `HashMap` iteration leaks.

use std::collections::BTreeSet;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

fn default_version() -> String {
    "1.0.0".into()
}

fn default_node_type() -> String {
    "event_loop".into()
}

fn default_tool_policy() -> String {
    "explicit".into()
}

fn default_max_iterations() -> i64 {
    30
}

fn default_max_retries() -> i64 {
    3
}

fn default_graph_max_tokens() -> i64 {
    4096
}

fn default_max_steps() -> i64 {
    100
}

fn default_max_retries_per_node() -> i64 {
    3
}

fn default_conversation_mode() -> String {
    "continuous".into()
}

fn default_default_model() -> String {
    "claude-haiku-4-5-20251001".into()
}

fn default_goal_status() -> String {
    "draft".into()
}

fn default_weight() -> f64 {
    1.0
}

fn default_evaluation_type() -> String {
    "success_rate".into()
}

fn default_metric() -> String {
    String::new()
}

fn default_constraint_category() -> String {
    "general".into()
}

fn utc_now() -> DateTime<Utc> {
    Utc::now()
}

/// When an edge should be traversed.
///
/// Parity: `framework/orchestrator/edge.py::EdgeCondition`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EdgeCondition {
    /// Always after source completes.
    Always,
    /// Only if source succeeds (upstream default).
    #[default]
    OnSuccess,
    /// Only if source fails.
    OnFailure,
    /// Based on `condition_expr`.
    Conditional,
    /// Let the LLM decide.
    LlmDecide,
}

impl EdgeCondition {
    /// The upstream `StrEnum` value.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Always => "always",
            Self::OnSuccess => "on_success",
            Self::OnFailure => "on_failure",
            Self::Conditional => "conditional",
            Self::LlmDecide => "llm_decide",
        }
    }

    /// Map a wire string, falling back to `on_success` like upstream's
    /// `condition_map.get(value, ON_SUCCESS)`.
    pub fn from_wire(value: &str) -> Self {
        match value {
            "always" => Self::Always,
            "on_failure" => Self::OnFailure,
            "conditional" => Self::Conditional,
            "llm_decide" => Self::LlmDecide,
            _ => Self::OnSuccess,
        }
    }
}

impl std::fmt::Display for EdgeCondition {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// A node in the agent graph.
///
/// Parity: `framework/orchestrator/node.py::NodeSpec`. `id`, `name` and
/// `description` are required on the wire (the export loader builds
/// `NodeSpec(**node_data)`); all remaining fields carry the Python defaults.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NodeSpec {
    pub id: String,
    pub name: String,
    pub description: String,
    #[serde(default = "default_node_type")]
    pub node_type: String,
    #[serde(default)]
    pub input_keys: Vec<String>,
    #[serde(default)]
    pub output_keys: Vec<String>,
    #[serde(default)]
    pub nullable_output_keys: Vec<String>,
    #[serde(default)]
    pub system_prompt: Option<String>,
    #[serde(default)]
    pub tools: Vec<String>,
    #[serde(default = "default_tool_policy")]
    pub tool_access_policy: String,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub function: Option<String>,
    #[serde(default)]
    pub routes: Map<String, Value>,
    #[serde(default = "default_max_retries")]
    pub max_retries: i64,
    #[serde(default)]
    pub retry_on: Vec<String>,
    #[serde(default)]
    pub max_node_visits: i64,
    #[serde(default)]
    pub client_facing: bool,
    #[serde(default)]
    pub success_criteria: Option<String>,
    #[serde(default)]
    pub failure_criteria: Option<String>,
    #[serde(default)]
    pub skip_judge: bool,
    /// Declarative-config field passed through by `load_agent_config`.
    #[serde(default)]
    pub max_iterations: i64,
}

impl Default for NodeSpec {
    fn default() -> Self {
        Self {
            id: String::new(),
            name: String::new(),
            description: String::new(),
            node_type: default_node_type(),
            input_keys: Vec::new(),
            output_keys: Vec::new(),
            nullable_output_keys: Vec::new(),
            system_prompt: None,
            tools: Vec::new(),
            tool_access_policy: default_tool_policy(),
            model: None,
            function: None,
            routes: Map::new(),
            max_retries: default_max_retries(),
            retry_on: Vec::new(),
            max_node_visits: 0,
            client_facing: false,
            success_criteria: None,
            failure_criteria: None,
            skip_judge: false,
            max_iterations: default_max_iterations(),
        }
    }
}

impl NodeSpec {
    /// Whether this is the queen conversational node (`id == "queen"`).
    pub fn is_queen_node(&self) -> bool {
        self.id == "queen"
    }

    /// The upstream deprecation warning for a non-queen `client_facing` node.
    pub fn deprecated_client_facing_warning(&self) -> Option<String> {
        (self.client_facing && !self.is_queen_node()).then(|| {
            format!(
                "Node '{}' sets deprecated client_facing=True. Non-queen direct human I/O is no longer supported; route worker questions and approvals through queen escalation instead.",
                self.id
            )
        })
    }
}

/// A directed edge between two nodes.
///
/// Parity: `framework/orchestrator/edge.py::EdgeSpec`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EdgeSpec {
    pub id: String,
    pub source: String,
    pub target: String,
    #[serde(default)]
    pub condition: EdgeCondition,
    #[serde(default)]
    pub condition_expr: Option<String>,
    #[serde(default)]
    pub input_mapping: Map<String, Value>,
    #[serde(default)]
    pub priority: i64,
    #[serde(default)]
    pub description: String,
}

impl EdgeSpec {
    /// Build an edge with upstream defaults (`condition=on_success`,
    /// empty mapping, `priority=0`, empty description).
    pub fn new(
        id: impl Into<String>,
        source: impl Into<String>,
        target: impl Into<String>,
        condition: EdgeCondition,
    ) -> Self {
        Self {
            id: id.into(),
            source: source.into(),
            target: target.into(),
            condition,
            condition_expr: None,
            input_mapping: Map::new(),
            priority: 0,
            description: String::new(),
        }
    }
}

/// A measurable success condition.
///
/// Parity: `framework/orchestrator/goal.py::SuccessCriterion`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SuccessCriterion {
    pub id: String,
    #[serde(default)]
    pub description: String,
    #[serde(default = "default_metric")]
    pub metric: String,
    /// Runtime evaluation type (`type` upstream).
    #[serde(rename = "type", default = "default_evaluation_type")]
    pub evaluation_type: String,
    #[serde(default)]
    pub target: Value,
    #[serde(default = "default_weight")]
    pub weight: f64,
    #[serde(default)]
    pub met: bool,
}

impl SuccessCriterion {
    /// Build a criterion with upstream defaults.
    pub fn new(
        id: impl Into<String>,
        description: impl Into<String>,
        metric: impl Into<String>,
    ) -> Self {
        Self {
            id: id.into(),
            description: description.into(),
            metric: metric.into(),
            evaluation_type: default_evaluation_type(),
            target: Value::String(String::new()),
            weight: default_weight(),
            met: false,
        }
    }
}

/// A boundary the agent must respect.
///
/// Parity: `framework/orchestrator/goal.py::Constraint`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Constraint {
    pub id: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub constraint_type: String,
    #[serde(default = "default_constraint_category")]
    pub category: String,
    #[serde(default)]
    pub check: String,
}

impl Constraint {
    /// Build a hard, `general` constraint (the declarative loader's shape).
    pub fn hard(id: impl Into<String>, description: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            description: description.into(),
            constraint_type: "hard".into(),
            category: default_constraint_category(),
            check: String::new(),
        }
    }
}

/// The declarative goal.
///
/// Parity: `framework/orchestrator/goal.py::Goal`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Goal {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default = "default_goal_status")]
    pub status: String,
    #[serde(default)]
    pub success_criteria: Vec<SuccessCriterion>,
    #[serde(default)]
    pub constraints: Vec<Constraint>,
    #[serde(default)]
    pub context: Map<String, Value>,
    #[serde(default)]
    pub required_capabilities: Vec<String>,
    #[serde(default = "default_version")]
    pub version: String,
    #[serde(default)]
    pub parent_version: Option<String>,
    #[serde(default)]
    pub evolution_reason: Option<String>,
    #[serde(default = "utc_now")]
    pub created_at: DateTime<Utc>,
    #[serde(default = "utc_now")]
    pub updated_at: DateTime<Utc>,
}

impl Goal {
    /// Build a goal with upstream defaults.
    pub fn new(
        id: impl Into<String>,
        name: impl Into<String>,
        description: impl Into<String>,
    ) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            description: description.into(),
            status: default_goal_status(),
            success_criteria: Vec::new(),
            constraints: Vec::new(),
            context: Map::new(),
            required_capabilities: Vec::new(),
            version: default_version(),
            parent_version: None,
            evolution_reason: None,
            created_at: utc_now(),
            updated_at: utc_now(),
        }
    }
}

/// The complete agent graph.
///
/// Parity: `framework/orchestrator/edge.py::GraphSpec`. `max_tokens` is the
/// resolved value: the declarative loader passes `AgentConfig.max_tokens`
/// (4096 default), the export loader resolves `get_max_tokens()`.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct GraphSpec {
    pub id: String,
    pub goal_id: String,
    pub version: String,
    pub entry_node: String,
    pub entry_points: std::collections::BTreeMap<String, String>,
    pub terminal_nodes: Vec<String>,
    pub pause_nodes: Vec<String>,
    pub nodes: Vec<NodeSpec>,
    pub edges: Vec<EdgeSpec>,
    pub buffer_keys: Vec<String>,
    pub default_model: String,
    pub max_tokens: i64,
    pub cleanup_llm_model: Option<String>,
    pub max_steps: i64,
    pub max_retries_per_node: i64,
    pub loop_config: Map<String, Value>,
    pub conversation_mode: String,
    pub identity_prompt: Option<String>,
    pub description: String,
    pub created_by: String,
}

impl GraphSpec {
    /// Build a graph with the upstream defaults for optional fields.
    pub fn new(
        id: impl Into<String>,
        goal_id: impl Into<String>,
        entry_node: impl Into<String>,
    ) -> Self {
        Self {
            id: id.into(),
            goal_id: goal_id.into(),
            version: default_version(),
            entry_node: entry_node.into(),
            entry_points: std::collections::BTreeMap::new(),
            terminal_nodes: Vec::new(),
            pause_nodes: Vec::new(),
            nodes: Vec::new(),
            edges: Vec::new(),
            buffer_keys: Vec::new(),
            default_model: default_default_model(),
            max_tokens: default_graph_max_tokens(),
            cleanup_llm_model: None,
            max_steps: default_max_steps(),
            max_retries_per_node: default_max_retries_per_node(),
            loop_config: Map::new(),
            conversation_mode: default_conversation_mode(),
            identity_prompt: None,
            description: String::new(),
            created_by: String::new(),
        }
    }

    /// Get a node by id.
    pub fn get_node(&self, node_id: &str) -> Option<&NodeSpec> {
        self.nodes.iter().find(|node| node.id == node_id)
    }

    /// Outgoing edges, highest priority first (stable for equal priorities).
    ///
    /// Parity: `GraphSpec.get_outgoing_edges` (`sorted(key=lambda e: -e.priority)`).
    pub fn get_outgoing_edges(&self, node_id: &str) -> Vec<&EdgeSpec> {
        let mut edges: Vec<&EdgeSpec> = self
            .edges
            .iter()
            .filter(|edge| edge.source == node_id)
            .collect();
        edges.sort_by_key(|edge| std::cmp::Reverse(edge.priority));
        edges
    }

    /// Incoming edges in declaration order.
    pub fn get_incoming_edges(&self, node_id: &str) -> Vec<&EdgeSpec> {
        self.edges
            .iter()
            .filter(|edge| edge.target == node_id)
            .collect()
    }

    /// Nodes with more than one `on_success` outgoing edge.
    ///
    /// Parity: `GraphSpec.detect_fan_out_nodes` (returns `(source, targets)`
    /// pairs in node declaration order).
    pub fn detect_fan_out_nodes(&self) -> Vec<(String, Vec<String>)> {
        let mut fan_outs = Vec::new();
        for node in &self.nodes {
            let success_targets: Vec<String> = self
                .get_outgoing_edges(&node.id)
                .into_iter()
                .filter(|edge| edge.condition == EdgeCondition::OnSuccess)
                .map(|edge| edge.target.clone())
                .collect();
            if success_targets.len() > 1 {
                fan_outs.push((node.id.clone(), success_targets));
            }
        }
        fan_outs
    }

    /// Nodes reached by more than one incoming edge.
    ///
    /// Parity: `GraphSpec.detect_fan_in_nodes`.
    pub fn detect_fan_in_nodes(&self) -> Vec<(String, Vec<String>)> {
        let mut fan_ins = Vec::new();
        for node in &self.nodes {
            let sources: Vec<String> = self
                .get_incoming_edges(&node.id)
                .into_iter()
                .map(|edge| edge.source.clone())
                .collect();
            if sources.len() > 1 {
                fan_ins.push((node.id.clone(), sources));
            }
        }
        fan_ins
    }

    /// Pick the start node for a session.
    ///
    /// Parity: `GraphSpec.get_entry_point`: a paused pause-node with a
    /// `<node>_resume` entry point resumes there; otherwise `resume_from` may
    /// name an entry point or node; the main entry node is the fallback.
    pub fn entry_point_for(&self, paused_at: Option<&str>, resume_from: Option<&str>) -> String {
        if let Some(paused_at) = paused_at
            && self.pause_nodes.iter().any(|node| node == paused_at)
        {
            let resume_key = format!("{paused_at}_resume");
            if let Some(target) = self.entry_points.get(&resume_key) {
                return target.clone();
            }
        }
        if let Some(resume_from) = resume_from {
            if let Some(target) = self.entry_points.get(resume_from) {
                return target.clone();
            }
            if self.get_node(resume_from).is_some() {
                return resume_from.to_string();
            }
        }
        self.entry_node.clone()
    }

    /// Structural validation.
    ///
    /// Parity: `GraphSpec.validate`. Returns blocking `errors` and
    /// non-blocking `warnings` in the upstream order.
    pub fn validate(&self) -> GraphValidation {
        let mut errors = Vec::new();
        let mut warnings = Vec::new();

        if self.get_node(&self.entry_node).is_none() {
            errors.push(format!("Entry node '{}' not found", self.entry_node));
        }

        for terminal in &self.terminal_nodes {
            if self.get_node(terminal).is_none() {
                errors.push(format!("Terminal node '{terminal}' not found"));
            }
        }

        if self.terminal_nodes.is_empty() {
            warnings.push(
                "Graph has no terminal nodes defined in 'terminal_nodes'. Consider adding a termination point where execution ends."
                    .to_string(),
            );
        }

        for edge in &self.edges {
            if self.get_node(&edge.source).is_none() {
                errors.push(format!(
                    "Edge '{}' references missing source '{}'",
                    edge.id, edge.source
                ));
            }
            if self.get_node(&edge.target).is_none() {
                errors.push(format!(
                    "Edge '{}' references missing target '{}'",
                    edge.id, edge.target
                ));
            }
        }

        // Reachability from the main entry plus every named entry point.
        let mut reachable: BTreeSet<String> = BTreeSet::new();
        let mut to_visit: Vec<String> = vec![self.entry_node.clone()];
        to_visit.extend(self.entry_points.values().cloned());
        while let Some(current) = to_visit.pop() {
            if !reachable.insert(current.clone()) {
                continue;
            }
            for edge in self.get_outgoing_edges(&current) {
                to_visit.push(edge.target.clone());
            }
        }
        for node in &self.nodes {
            if reachable.contains(&node.id) {
                continue;
            }
            if self.pause_nodes.contains(&node.id)
                || self.entry_points.values().any(|target| target == &node.id)
            {
                continue;
            }
            errors.push(format!("Node '{}' is unreachable from entry", node.id));
        }

        for node in &self.nodes {
            if node.client_facing && node.id != "queen" {
                warnings.push(format!(
                    "Node '{}' sets deprecated client_facing=True. Only the queen talks directly to users now; migrate this node to queen-mediated escalation.",
                    node.id
                ));
            }
        }

        // Parallel event_loop fan-out must not share output keys.
        for (source_id, targets) in self.detect_fan_out_nodes() {
            let event_loop_targets: Vec<&NodeSpec> = targets
                .iter()
                .filter_map(|target| self.get_node(target))
                .filter(|node| node.node_type == "event_loop")
                .collect();
            if event_loop_targets.len() <= 1 {
                continue;
            }
            let mut seen_keys: std::collections::BTreeMap<String, String> =
                std::collections::BTreeMap::new();
            for node in event_loop_targets {
                for key in &node.output_keys {
                    if let Some(previous) = seen_keys.get(key) {
                        errors.push(format!(
                            "Fan-out from '{source_id}': event_loop nodes '{previous}' and '{}' both write to output_key '{key}'. Parallel event_loop nodes must have disjoint output_keys to prevent last-wins data loss.",
                            node.id
                        ));
                    } else {
                        seen_keys.insert(key.clone(), node.id.clone());
                    }
                }
            }
        }

        GraphValidation { errors, warnings }
    }
}

/// `GraphSpec.validate()` result.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct GraphValidation {
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
}

/// Metadata returned by `AgentLoader.info()`.
///
/// Parity: `framework/loader/agent_loader.py::AgentInfo`.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct AgentInfo {
    pub name: String,
    pub description: String,
    pub goal_name: String,
    pub goal_description: String,
    pub node_count: usize,
    pub edge_count: usize,
    pub nodes: Vec<AgentInfoNode>,
    pub edges: Vec<AgentInfoEdge>,
    pub entry_node: String,
    pub terminal_nodes: Vec<String>,
    pub success_criteria: Vec<AgentInfoCriterion>,
    pub constraints: Vec<AgentInfoConstraint>,
    pub required_tools: Vec<String>,
    pub has_tools_module: bool,
}

/// One node entry in [`AgentInfo`].
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct AgentInfoNode {
    pub id: String,
    pub name: String,
    pub description: String,
    #[serde(rename = "type")]
    pub node_type: String,
    pub input_keys: Vec<String>,
    pub output_keys: Vec<String>,
    /// Present only when the node declares tools (upstream adds the key
    /// conditionally).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tools: Option<Vec<String>>,
}

/// One edge entry in [`AgentInfo`].
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct AgentInfoEdge {
    pub id: String,
    pub source: String,
    pub target: String,
    pub condition: String,
}

/// One success criterion entry in [`AgentInfo`].
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct AgentInfoCriterion {
    pub id: String,
    pub description: String,
    pub metric: String,
    pub target: Value,
}

/// One constraint entry in [`AgentInfo`].
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct AgentInfoConstraint {
    pub id: String,
    pub description: String,
    #[serde(rename = "type")]
    pub constraint_type: String,
}

/// Result of `AgentLoader.validate()`.
///
/// Parity: `framework/loader/agent_loader.py::ValidationResult`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct ValidationResult {
    pub valid: bool,
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
    pub missing_tools: Vec<String>,
    pub missing_credentials: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn node(id: &str) -> NodeSpec {
        NodeSpec {
            id: id.into(),
            name: id.into(),
            description: String::new(),
            ..NodeSpec::default()
        }
    }

    fn graph(nodes: Vec<NodeSpec>, edges: Vec<EdgeSpec>) -> GraphSpec {
        GraphSpec {
            id: "g".into(),
            goal_id: "goal".into(),
            entry_node: nodes
                .first()
                .map(|node| node.id.clone())
                .unwrap_or_default(),
            nodes,
            edges,
            ..GraphSpec::new("g", "goal", "")
        }
    }

    #[test]
    fn edge_condition_wire_values_round_trip() {
        for (wire, condition) in [
            ("always", EdgeCondition::Always),
            ("on_success", EdgeCondition::OnSuccess),
            ("on_failure", EdgeCondition::OnFailure),
            ("conditional", EdgeCondition::Conditional),
            ("llm_decide", EdgeCondition::LlmDecide),
        ] {
            assert_eq!(EdgeCondition::from_wire(wire), condition);
            assert_eq!(condition.as_str(), wire);
        }
        assert_eq!(
            EdgeCondition::from_wire("nonsense"),
            EdgeCondition::OnSuccess
        );
    }

    #[test]
    fn validate_reports_missing_entry_terminal_and_edge_refs() {
        let graph = GraphSpec {
            entry_node: "nope".into(),
            terminal_nodes: vec!["gone".into()],
            edges: vec![EdgeSpec::new("e", "a", "b", EdgeCondition::OnSuccess)],
            ..graph(vec![node("a")], Vec::new())
        };
        let result = graph.validate();
        assert!(
            result
                .errors
                .contains(&"Entry node 'nope' not found".into())
        );
        assert!(
            result
                .errors
                .contains(&"Terminal node 'gone' not found".into())
        );
        assert!(
            result
                .errors
                .contains(&"Edge 'e' references missing target 'b'".into())
        );
    }

    #[test]
    fn validate_reports_unreachable_node_but_skips_pause_nodes() {
        let mut pause = node("pause");
        pause.client_facing = false;
        let graph = GraphSpec {
            entry_node: "a".into(),
            terminal_nodes: vec!["a".into()],
            pause_nodes: vec!["pause".into()],
            nodes: vec![node("a"), node("orphan"), pause],
            edges: Vec::new(),
            ..GraphSpec::new("g", "goal", "a")
        };
        let result = graph.validate();
        assert!(
            result
                .errors
                .contains(&"Node 'orphan' is unreachable from entry".into())
        );
        assert!(!result.errors.iter().any(|error| error.contains("'pause'")));
    }

    #[test]
    fn validate_warns_no_terminal_and_deprecated_client_facing() {
        let mut face = node("worker");
        face.client_facing = true;
        let graph = GraphSpec {
            entry_node: "worker".into(),
            nodes: vec![face],
            ..GraphSpec::new("g", "goal", "worker")
        };
        let result = graph.validate();
        assert!(
            result
                .warnings
                .iter()
                .any(|warning| warning.contains("no terminal nodes"))
        );
        assert!(
            result
                .warnings
                .iter()
                .any(|warning| warning.contains("deprecated client_facing"))
        );
    }

    #[test]
    fn validate_reports_parallel_event_loop_output_key_overlap() {
        let mut left = node("left");
        left.output_keys = vec!["shared".into()];
        let mut right = node("right");
        right.output_keys = vec!["shared".into()];
        let graph = GraphSpec {
            entry_node: "start".into(),
            nodes: vec![node("start"), left, right],
            edges: vec![
                EdgeSpec::new("e1", "start", "left", EdgeCondition::OnSuccess),
                EdgeSpec::new("e2", "start", "right", EdgeCondition::OnSuccess),
            ],
            ..GraphSpec::new("g", "goal", "start")
        };
        let result = graph.validate();
        assert!(result.errors.iter().any(|error| {
            error.contains("event_loop nodes 'left' and 'right' both write to output_key 'shared'")
        }));
    }

    #[test]
    fn fan_out_in_and_outgoing_priority_order() {
        let mut low = EdgeSpec::new("low", "a", "c", EdgeCondition::OnSuccess);
        low.priority = 1;
        let mut high = EdgeSpec::new("high", "a", "b", EdgeCondition::OnSuccess);
        high.priority = 9;
        let graph = graph(
            vec![node("a"), node("b"), node("c")],
            vec![
                low,
                high,
                EdgeSpec::new("in", "b", "c", EdgeCondition::Always),
            ],
        );
        let outgoing: Vec<&str> = graph
            .get_outgoing_edges("a")
            .iter()
            .map(|edge| edge.id.as_str())
            .collect();
        assert_eq!(outgoing, vec!["high", "low"]);
        assert_eq!(
            graph.detect_fan_out_nodes(),
            vec![("a".to_string(), vec!["b".to_string(), "c".to_string()])]
        );
        assert_eq!(
            graph.detect_fan_in_nodes(),
            vec![("c".to_string(), vec!["a".to_string(), "b".to_string()])]
        );
    }

    #[test]
    fn entry_point_handles_pause_and_resume() {
        let graph = GraphSpec {
            entry_node: "start".into(),
            pause_nodes: vec!["approve".into()],
            entry_points: [
                ("default".to_string(), "start".to_string()),
                ("approve_resume".to_string(), "after".to_string()),
                ("named".to_string(), "other".to_string()),
            ]
            .into_iter()
            .collect(),
            nodes: vec![node("start"), node("approve"), node("after"), node("other")],
            ..GraphSpec::new("g", "goal", "start")
        };
        assert_eq!(graph.entry_point_for(None, None), "start");
        assert_eq!(graph.entry_point_for(Some("approve"), None), "after");
        assert_eq!(graph.entry_point_for(None, Some("named")), "other");
        assert_eq!(graph.entry_point_for(None, Some("other")), "other");
        assert_eq!(graph.entry_point_for(None, Some("missing")), "start");
    }

    #[test]
    fn success_criterion_and_constraint_defaults_match_python() {
        let criterion = SuccessCriterion::new("sc-0", "works", "llm_judge");
        assert_eq!(criterion.evaluation_type, "success_rate");
        assert_eq!(criterion.weight, 1.0);
        assert_eq!(criterion.target, Value::String(String::new()));

        let constraint = Constraint::hard("c-0", "safe");
        assert_eq!(constraint.constraint_type, "hard");
        assert_eq!(constraint.category, "general");
        assert_eq!(constraint.check, "");
    }

    #[test]
    fn goal_serde_preserves_the_type_key_for_criteria() {
        let mut goal = Goal::new("g", "G", "d");
        goal.success_criteria
            .push(SuccessCriterion::new("sc-0", "c", "llm_judge"));
        let value = serde_json::to_value(&goal).unwrap();
        assert_eq!(value["success_criteria"][0]["type"], json!("success_rate"));
    }

    #[test]
    fn node_spec_deserializes_export_shape_with_defaults() {
        let value = json!({
            "id": "calc",
            "name": "Calc",
            "description": "does math",
            "tools": ["add"],
            "system_prompt": "be exact"
        });
        let node: NodeSpec = serde_json::from_value(value).unwrap();
        assert_eq!(node.node_type, "event_loop");
        assert_eq!(node.tool_access_policy, "explicit");
        assert_eq!(node.max_retries, 3);
        assert_eq!(node.input_keys, Vec::<String>::new());
    }

    #[test]
    fn non_ascii_node_ids_and_tools_survive_serde() {
        let node = NodeSpec {
            id: "计算".into(),
            name: "计算节点".into(),
            description: "处理 🧮 输入".into(),
            tools: vec!["工具_甲".into()],
            ..NodeSpec::default()
        };
        let value = serde_json::to_value(&node).unwrap();
        let round_trip: NodeSpec = serde_json::from_value(value).unwrap();
        assert_eq!(round_trip, node);
    }
}
