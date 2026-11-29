//! Tool assembly: the explicit replacement for Python's dynamic tool import.
//!
//! Trace: RT-23 (assembly) with RT-07 (`hive-tools` registry/gating). Parity:
//! `framework/loader/tool_registry.py` (registration order, `@tool` functions,
//! session context), `framework/orchestrator/context.py::_resolve_available_tools`
//! (always-available tools + node policy), and `framework/skills/tool_gating.py`
//! (tool-name prefixes pre-activate bundled skills).
//!
//! ADR-006: `importlib.util.spec_from_file_location` / `sys.path` agent module
//! loading is not reproduced. Agent tool modules are registered explicitly as
//! [`hive_tools::ToolModule`] values through [`crate::AgentLoader::register_tool_module`];
//! `discover_from_module_path` in `hive-tools` returns the explicit
//! "register a Module instead" error. The known-tool registry below is the
//! compile-time inventory every dynamic path would have to come from.

use std::collections::{BTreeMap, BTreeSet};

use hive_tools::gating::{AdmissionGate, SessionToolGate, preactivated_skill_dirs_for_tools};
use hive_tools::{Tool, ToolRegistry};
use serde_json::Value;

use crate::model::NodeSpec;

/// Tools always available to every node regardless of policy.
///
/// Parity: `framework/orchestrator/context.py::_ALWAYS_AVAILABLE_TOOLS`.
pub const ALWAYS_AVAILABLE_TOOLS: [&str; 3] = ["list_directory", "set_output", "escalate"];

/// Whether a tool name is in the always-available set.
pub fn is_always_available(name: &str) -> bool {
    ALWAYS_AVAILABLE_TOOLS.contains(&name)
}

/// The complete compile-time inventory of known tool names.
///
/// Includes the framework essentials, the in-process builtins
/// (`hive-tools::builtin::definitions`), the lazy-tier provider (`search_tools`)
/// and every concrete entry in the category table. `@server:<name>` entries are
/// catalog placeholders, not tool names, and are skipped.
///
/// This is the ADR-006 registry: nothing is discovered by importing code.
pub fn known_tool_names() -> BTreeSet<String> {
    let mut names: BTreeSet<String> = ALWAYS_AVAILABLE_TOOLS
        .iter()
        .map(|name| (*name).to_string())
        .collect();
    for tool in hive_tools::builtin::definitions() {
        names.insert(tool.name);
    }
    names.insert("search_tools".to_string());
    for entries in hive_tools::gating::tool_categories().values() {
        for entry in entries {
            if entry.starts_with("@server:") {
                continue;
            }
            names.insert((*entry).to_string());
        }
    }
    names
}

/// One node's effective tool selection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolSelection {
    pub node_id: String,
    pub tool_access_policy: String,
    /// Effective names after always-available merging and gates, in
    /// registration order (always tools first).
    pub tool_names: Vec<String>,
}

fn selected_names(node: &NodeSpec, pool: &[Tool]) -> Vec<String> {
    let always: Vec<String> = pool
        .iter()
        .filter(|tool| is_always_available(&tool.name))
        .map(|tool| tool.name.clone())
        .collect();

    // Parity: `_resolve_available_tools` returns the always set for `none`,
    // for an empty declarative list, and (upstream quirk) for any other policy
    // value with no declared tools. Hosts that need every tool pass an explicit
    // override list, which is outside this pure selection helper.
    if node.tool_access_policy == "none" || node.tools.is_empty() {
        return always;
    }

    let declared: BTreeSet<&str> = node.tools.iter().map(String::as_str).collect();
    let mut names = always;
    for tool in pool {
        if declared.contains(tool.name.as_str()) && !is_always_available(&tool.name) {
            names.push(tool.name.clone());
        }
    }
    names
}

/// Effective tool names for one node, in registration order.
pub fn select_tool_names(node: &NodeSpec, pool: &[Tool]) -> Vec<String> {
    selected_names(node, pool)
}

/// A pool of registered tools plus the gates applied before exposure.
#[derive(Clone, Debug, Default)]
pub struct ToolAssembly {
    pool: Vec<Tool>,
    session_gate: Option<SessionToolGate>,
    admission: Option<AdmissionGate>,
}

impl ToolAssembly {
    /// Build from an explicit tool pool.
    pub fn new(pool: Vec<Tool>) -> Self {
        Self {
            pool,
            session_gate: None,
            admission: None,
        }
    }

    /// Build from a registry's registered definitions (registration order).
    pub fn from_registry(registry: &ToolRegistry) -> Self {
        Self::new(
            registry
                .get_tools()
                .into_iter()
                .map(|(_, tool)| tool)
                .collect(),
        )
    }

    /// Apply a per-session allowlist.
    pub fn with_session_gate(mut self, gate: SessionToolGate) -> Self {
        self.session_gate = Some(gate);
        self
    }

    /// Apply the MCP credential admission gate.
    pub fn with_admission(mut self, gate: AdmissionGate) -> Self {
        self.admission = Some(gate);
        self
    }

    /// The tool pool, in registration order.
    pub fn pool(&self) -> &[Tool] {
        &self.pool
    }

    /// Select this node's tools after every gate.
    pub fn select(&self, node: &NodeSpec) -> ToolSelection {
        let available = self.available_tools(node);
        ToolSelection {
            node_id: node.id.clone(),
            tool_access_policy: node.tool_access_policy.clone(),
            tool_names: available.into_iter().map(|tool| tool.name).collect(),
        }
    }

    /// Available tool definitions after gates, always tools first.
    pub fn available_tools(&self, node: &NodeSpec) -> Vec<Tool> {
        let names = selected_names(node, &self.pool);
        let mut tools = Vec::with_capacity(names.len());
        for name in names {
            let Some(tool) = self.pool.iter().find(|tool| tool.name == name) else {
                continue;
            };
            if !is_always_available(&tool.name)
                && let Some(admission) = &self.admission
                && !admission.admit(&tool.name)
            {
                continue;
            }
            if let Some(session) = &self.session_gate
                && !session.allows(&tool.name)
            {
                continue;
            }
            tools.push(tool.clone());
        }
        tools
    }

    /// Model-facing schemas (framework context parameters stripped).
    pub fn model_schemas(&self, node: &NodeSpec) -> Vec<Value> {
        self.available_tools(node)
            .into_iter()
            .map(|tool| tool.model_schema())
            .collect()
    }

    /// Bundled skill directories pre-activated by this node's tools.
    pub fn preactivated_skill_dirs(&self, node: &NodeSpec) -> Vec<&'static str> {
        let names: Vec<String> = self
            .available_tools(node)
            .into_iter()
            .map(|tool| tool.name)
            .collect();
        preactivated_skill_dirs_for_tools(&names)
    }
}

/// Bundled skill directories pre-activated by a tool-name list.
///
/// Parity: `framework/skills/tool_gating.py::_TOOL_GATED_SKILLS`.
pub fn tool_gated_skill_dirs(tool_names: &[String]) -> Vec<&'static str> {
    preactivated_skill_dirs_for_tools(tool_names)
}

/// A registry indexed by provider name (for tool-library/account prompts).
///
/// Parity: `ToolRegistry.build_provider_index`; the caller supplies the
/// credential-spec mapping because the catalog belongs to DATA-09.
pub fn provider_index(mapping: &BTreeMap<String, BTreeSet<String>>) -> ToolRegistry {
    let mut registry = ToolRegistry::new();
    registry.build_provider_index(mapping);
    registry
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn tool(name: &str) -> Tool {
        Tool::new(name, name, json!({"type": "object", "properties": {}}))
    }

    fn pool() -> Vec<Tool> {
        vec![
            tool("list_directory"),
            tool("read_file"),
            tool("terminal_exec"),
            tool("browser_setup"),
            tool("set_output"),
            tool("escalate"),
            tool("chart_render"),
        ]
    }

    fn node(policy: &str, tools: &[&str]) -> NodeSpec {
        NodeSpec {
            id: "n".into(),
            name: "N".into(),
            description: String::new(),
            tool_access_policy: policy.into(),
            tools: tools.iter().map(|name| (*name).to_string()).collect(),
            ..NodeSpec::default()
        }
    }

    #[test]
    fn known_tool_names_cover_framework_builtins_and_catalog() {
        let names = known_tool_names();
        for expected in [
            "list_directory",
            "set_output",
            "escalate",
            "read_file",
            "write_file",
            "terminal_exec",
            "search_tools",
            "browser_setup",
            "web_scrape",
            "send_campaign",
        ] {
            assert!(names.contains(expected), "missing {expected}");
        }
        assert!(!names.iter().any(|name| name.starts_with("@server:")));
    }

    #[test]
    fn explicit_policy_adds_declared_tools_after_always_tools() {
        let selection =
            select_tool_names(&node("explicit", &["terminal_exec", "read_file"]), &pool());
        assert_eq!(
            selection,
            vec![
                "list_directory",
                "set_output",
                "escalate",
                "read_file",
                "terminal_exec"
            ]
        );
    }

    #[test]
    fn none_policy_and_empty_explicit_keep_only_always_tools() {
        let always = vec!["list_directory", "set_output", "escalate"];
        assert_eq!(
            select_tool_names(&node("none", &["read_file"]), &pool()),
            always
        );
        assert_eq!(select_tool_names(&node("explicit", &[]), &pool()), always);
    }

    #[test]
    fn policy_all_is_treated_like_explicit_upstream() {
        // Upstream `_resolve_available_tools` only special-cases `none`; an
        // `all` policy with no declared tools yields the always set.
        assert_eq!(
            select_tool_names(&node("all", &[]), &pool()),
            vec!["list_directory", "set_output", "escalate"]
        );
        assert_eq!(
            select_tool_names(&node("all", &["read_file"]), &pool()),
            vec!["list_directory", "set_output", "escalate", "read_file"]
        );
    }

    #[test]
    fn selection_deduplicates_always_tools_declared_again() {
        let names = select_tool_names(&node("explicit", &["set_output", "read_file"]), &pool());
        assert_eq!(names.iter().filter(|name| *name == "set_output").count(), 1);
    }

    #[test]
    fn session_gate_filters_every_tool_including_essentials() {
        let assembly = ToolAssembly::new(pool()).with_session_gate(SessionToolGate::allow_only([
            "list_directory".to_string(),
            "read_file".to_string(),
        ]));
        let selection = assembly.select(&node("explicit", &["read_file", "terminal_exec"]));
        assert_eq!(selection.tool_names, vec!["list_directory", "read_file"]);
    }

    #[test]
    fn admission_gate_applies_to_non_essential_tools_only() {
        let mut provider_map = BTreeMap::new();
        provider_map.insert("read_file".to_string(), "local".to_string());
        let mut live = BTreeSet::new();
        live.insert("other".to_string());
        let gate = AdmissionGate::new(provider_map, live, None);
        let assembly = ToolAssembly::new(pool()).with_admission(gate);
        let selection = assembly.select(&node("explicit", &["read_file", "terminal_exec"]));
        assert_eq!(
            selection.tool_names,
            vec!["list_directory", "set_output", "escalate", "terminal_exec"]
        );
    }

    #[test]
    fn admission_verified_manifest_hides_unlisted_non_essentials() {
        let gate = AdmissionGate::new(
            BTreeMap::new(),
            BTreeSet::new(),
            Some(["terminal_exec".to_string()].into_iter().collect()),
        );
        let assembly = ToolAssembly::new(pool()).with_admission(gate);
        let selection = assembly.select(&node("explicit", &["read_file", "terminal_exec"]));
        assert_eq!(
            selection.tool_names,
            vec!["list_directory", "set_output", "escalate", "terminal_exec"]
        );
    }

    #[test]
    fn from_registry_preserves_registration_order() {
        let mut registry = ToolRegistry::new();
        for name in ["set_output", "b_tool", "a_tool"] {
            registry.register_sync(name, tool(name), |_| {
                Ok(hive_tools::ToolResult::text("", "ok"))
            });
        }
        registry.register_sync("list_directory", tool("list_directory"), |_| {
            Ok(hive_tools::ToolResult::text("", "ok"))
        });
        registry.register_sync("escalate", tool("escalate"), |_| {
            Ok(hive_tools::ToolResult::text("", "ok"))
        });
        let assembly = ToolAssembly::from_registry(&registry);
        assert_eq!(
            assembly
                .select(&node("explicit", &["b_tool", "a_tool"]))
                .tool_names,
            vec![
                "set_output",
                "list_directory",
                "escalate",
                "b_tool",
                "a_tool"
            ]
        );
    }

    #[test]
    fn model_schemas_strip_framework_context_params() {
        let mut parameters = json!({
            "type": "object",
            "properties": {
                "path": {"type": "string"},
                "agent_id": {"type": "string"},
                "colony_id": {"type": "string"}
            },
            "required": ["path"]
        });
        parameters["properties"]
            .as_object_mut()
            .unwrap()
            .remove("unused");
        let tool = Tool::new("read_file", "read", parameters);
        let assembly = ToolAssembly::new(vec![tool]);
        let schemas = assembly.model_schemas(&node("explicit", &["read_file"]));
        let properties = schemas[0]["input_schema"]["properties"]
            .as_object()
            .unwrap();
        assert!(properties.contains_key("path"));
        assert!(!properties.contains_key("agent_id"));
        assert!(!properties.contains_key("colony_id"));
    }

    #[test]
    fn preactivated_skill_dirs_follow_tool_prefixes() {
        let assembly = ToolAssembly::new(pool());
        let dirs = assembly.preactivated_skill_dirs(&node(
            "explicit",
            &["terminal_exec", "browser_setup", "chart_render"],
        ));
        assert_eq!(
            dirs,
            vec![
                "browser-automation",
                "terminal-tools-foundations",
                "chart-creation-foundations"
            ]
        );
        assert!(tool_gated_skill_dirs(&["read_file".to_string()]).is_empty());
    }

    #[test]
    fn provider_index_indexes_registered_tools() {
        let mut mapping = BTreeMap::new();
        mapping.insert(
            "acme".to_string(),
            ["read_file".to_string()].into_iter().collect(),
        );
        let mut registry = provider_index(&mapping);
        registry.register_sync("read_file", tool("read_file"), |_| {
            Ok(hive_tools::ToolResult::text("", "ok"))
        });
        assert_eq!(
            registry.get_tool_names_by_provider("acme"),
            vec!["read_file"]
        );
    }
}
