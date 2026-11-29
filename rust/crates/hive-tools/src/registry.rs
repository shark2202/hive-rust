//! Tool registry: registration, overriding, dispatch and live catalog views.
//!
//! Trace: RT-07. Parity: `framework/loader/tool_registry.py::ToolRegistry`
//! and `go_hive/go-hive/internal/tools/registry.go`.
//!
//! Discovery order (Python docstring): built-in tools, then tools.py, then MCP
//! servers, then manually registered tools. Registration is keyed by name:
//! re-registering replaces the executor and keeps the original position, the
//! same as a Python `dict` assignment.
//!
//! MCP transport, credential resync and bare-name aliases belong to RT-08;
//! this crate keeps the bookkeeping those layers read (`server_tools`,
//! `full_catalog`, `harness_groups`) so `record_builtin_tools` works.

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use serde_json::{Map, Value, json};

use crate::coerce::coerce_tool_input;
use crate::context::current_execution_context;
use crate::difflib::get_close_matches;
use crate::error::ToolError;
use crate::schema::{invalid_arguments_content, validate_arguments};
use crate::tool::{Tool, ToolResult, ToolUse, is_context_param};

/// A boxed asynchronous executor.
pub type ToolFuture = Pin<Box<dyn Future<Output = Result<ToolResult, ToolError>> + Send>>;
/// The executor stored for one registered tool.
pub type ToolExecutor = Arc<dyn Fn(Map<String, Value>) -> ToolFuture + Send + Sync>;
/// Synchronous module executor (Python's `tool_executor(ToolUse) -> ToolResult`).
pub type ModuleExecutor = Arc<dyn Fn(ToolUse) -> Result<ToolResult, ToolError> + Send + Sync>;
/// A synchronous executor, used by `@tool`-decorated functions.
pub type SyncToolExecutor =
    Arc<dyn Fn(Map<String, Value>) -> Result<ToolResult, ToolError> + Send + Sync>;

/// A registered tool plus its executor.
#[derive(Clone)]
pub struct RegisteredTool {
    /// Definition exposed to the model.
    pub tool: Tool,
    /// Call implementation.
    pub executor: ToolExecutor,
}

impl std::fmt::Debug for RegisteredTool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RegisteredTool")
            .field("tool", &self.tool)
            .finish_non_exhaustive()
    }
}

/// One positional argument declared by a `@tool`-decorated function.
///
/// Parity: `tool_registry.register_function` derives `type` from the annotation
/// (`int`→integer, `float`→number, `bool`→boolean, `dict`→object,
/// `list`→array, everything else string) and marks arguments without a default
/// required.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FuncParam {
    /// Argument name.
    pub name: String,
    /// Python annotation name (`str`, `int`, `float`, `bool`, `dict`, `list`).
    pub python_type: String,
    /// Whether the parameter has a default value.
    pub has_default: bool,
}

impl FuncParam {
    /// Construct a parameter.
    pub fn new(name: impl Into<String>, python_type: impl Into<String>, has_default: bool) -> Self {
        Self {
            name: name.into(),
            python_type: python_type.into(),
            has_default,
        }
    }
}

fn json_schema_type(python_type: &str) -> &'static str {
    match python_type {
        "int" | "integer" => "integer",
        "float" | "number" => "number",
        "bool" | "boolean" => "boolean",
        "dict" | "object" => "object",
        "list" | "array" => "array",
        _ => "string",
    }
}

/// A discovered module (Python's `tools.py` surface, made explicit per
/// ADR-006).
#[derive(Default)]
pub struct ToolModule {
    /// `TOOLS` dict: definitions keyed by name.
    pub tools: BTreeMap<String, Tool>,
    /// Unified `tool_executor(ToolUse) -> ToolResult`.
    pub tool_executor: Option<ModuleExecutor>,
    /// `@tool`-decorated functions.
    pub decorated: Vec<DecoratedFunction>,
}

/// One `@tool`-decorated function ready to register.
pub struct DecoratedFunction {
    /// Tool name.
    pub name: String,
    /// Tool description.
    pub description: String,
    /// Declared parameters.
    pub params: Vec<FuncParam>,
    /// Executor.
    pub executor: SyncToolExecutor,
}

/// An in-process harness tool: its definition plus executor.
#[derive(Clone)]
pub struct HarnessTool {
    /// Definition exposed to the model.
    pub tool: Tool,
    /// Call implementation.
    pub executor: ToolExecutor,
}

/// Registry of tool definitions and executors.
#[derive(Default)]
pub struct ToolRegistry {
    tools: BTreeMap<String, RegisteredTool>,
    order: Vec<String>,
    session_context: BTreeMap<String, Value>,
    extra_env: BTreeMap<String, String>,
    provider_index: BTreeMap<String, BTreeSet<String>>,
    server_tools: BTreeMap<String, BTreeSet<String>>,
    server_order: Vec<String>,
    full_catalog: BTreeMap<String, Vec<Value>>,
    harness_groups: BTreeMap<String, (BTreeSet<String>, Vec<Value>)>,
    mcp_tool_names: BTreeSet<String>,
}

impl std::fmt::Debug for ToolRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ToolRegistry")
            .field("tools", &self.order)
            .field("server_tools", &self.server_tools)
            .finish_non_exhaustive()
    }
}

impl ToolRegistry {
    /// An empty registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// Register or replace a tool. A replacement keeps the original position.
    pub fn register(&mut self, name: impl Into<String>, tool: Tool, executor: ToolExecutor) {
        let name = name.into();
        if !self.tools.contains_key(&name) {
            self.order.push(name.clone());
        }
        self.tools.insert(name, RegisteredTool { tool, executor });
    }

    /// Register a synchronous executor.
    pub fn register_sync<F>(&mut self, name: impl Into<String>, tool: Tool, executor: F)
    where
        F: Fn(Map<String, Value>) -> Result<ToolResult, ToolError> + Send + Sync + 'static,
    {
        let executor = Arc::new(executor);
        self.register(
            name,
            tool,
            Arc::new(move |inputs| {
                let executor = Arc::clone(&executor);
                Box::pin(async move { executor(inputs) })
            }),
        );
    }

    /// Register an asynchronous executor.
    pub fn register_async<F>(&mut self, name: impl Into<String>, tool: Tool, executor: F)
    where
        F: Fn(Map<String, Value>) -> ToolFuture + Send + Sync + 'static,
    {
        self.register(name, tool, Arc::new(executor));
    }

    /// Remove a tool, preserving the relative order of the rest.
    pub fn unregister(&mut self, name: &str) {
        if self.tools.remove(name).is_none() {
            return;
        }
        self.order.retain(|existing| existing != name);
    }

    /// Definitions in registration order.
    pub fn get_tools(&self) -> Vec<(String, Tool)> {
        self.order
            .iter()
            .filter_map(|name| {
                self.tools
                    .get(name)
                    .map(|registered| (name.clone(), registered.tool.clone()))
            })
            .collect()
    }

    /// One tool definition.
    pub fn get_tool(&self, name: &str) -> Option<&Tool> {
        self.tools.get(name).map(|registered| &registered.tool)
    }

    /// Whether a tool is registered.
    pub fn has_tool(&self, name: &str) -> bool {
        self.tools.contains_key(name)
    }

    /// Registered names in insertion order.
    pub fn registered_names(&self) -> Vec<String> {
        self.order.clone()
    }

    /// Merge session context (overwrites individual keys).
    pub fn set_session_context(&mut self, values: BTreeMap<String, Value>) {
        self.session_context.extend(values);
    }

    /// Read the session context.
    pub fn session_context(&self) -> &BTreeMap<String, Value> {
        &self.session_context
    }

    /// Static per-agent env merged into terminal tool calls.
    pub fn set_extra_env(&mut self, env: BTreeMap<String, String>) {
        self.extra_env = env;
    }

    /// The current static extra env.
    pub fn extra_env(&self) -> &BTreeMap<String, String> {
        &self.extra_env
    }

    /// Register a function as a tool, generating its object schema.
    ///
    /// Parity: `ToolRegistry.register_function`.
    pub fn register_function<F>(
        &mut self,
        name: &str,
        description: &str,
        params: &[FuncParam],
        executor: F,
    ) where
        F: Fn(Map<String, Value>) -> Result<ToolResult, ToolError> + Send + Sync + 'static,
    {
        let mut properties = Map::new();
        let mut required: Vec<Value> = Vec::new();
        for param in params {
            properties.insert(
                param.name.clone(),
                json!({"type": json_schema_type(&param.python_type)}),
            );
            if !param.has_default {
                required.push(Value::String(param.name.clone()));
            }
        }
        let description = if description.is_empty() {
            format!("Execute {name}")
        } else {
            description.to_string()
        };
        let mut schema = Map::new();
        schema.insert("type".into(), Value::String("object".into()));
        schema.insert("properties".into(), Value::Object(properties));
        schema.insert("required".into(), Value::Array(required));
        self.register_sync(
            name,
            Tool::new(name, description, Value::Object(schema)),
            executor,
        );
    }

    /// Register the contents of an explicit module.
    ///
    /// Parity: `ToolRegistry.discover_from_module` (invalid JSON from a unified
    /// executor becomes `{"error": ..., "raw_content": ...}`; no executor means
    /// the mock executor).
    pub fn discover_from_module(&mut self, module: &ToolModule) -> usize {
        let mut count = 0;
        for (name, tool) in &module.tools {
            let tool_name = name.clone();
            match &module.tool_executor {
                Some(unified) => {
                    let unified = Arc::clone(unified);
                    self.register_sync(name.clone(), tool.clone(), move |inputs| {
                        let result = unified(ToolUse::new(
                            format!("call_{tool_name}"),
                            tool_name.clone(),
                            inputs,
                        ))?;
                        module_result_to_value(&tool_name, &result)
                    });
                }
                None => {
                    self.register_sync(name.clone(), tool.clone(), |inputs| {
                        Ok(ToolResult::text(
                            "",
                            json!({"mock": true, "inputs": inputs}).to_string(),
                        ))
                    });
                }
            }
            count += 1;
        }

        let mut decorated: Vec<&DecoratedFunction> = module.decorated.iter().collect();
        decorated.sort_by(|left, right| left.name.cmp(&right.name));
        for entry in decorated {
            let executor = Arc::clone(&entry.executor);
            self.register_function(
                &entry.name,
                &entry.description,
                &entry.params,
                move |inputs| executor(inputs),
            );
            count += 1;
        }
        count
    }

    /// Dynamic Python module import is replaced by [`ToolModule`] (ADR-006).
    ///
    /// Parity-exempt: ADR-006 replacement; the Python-side file existence check
    /// (return 0 for a missing path) is preserved.
    pub fn discover_from_module_path(&self, path: &std::path::Path) -> Result<usize, ToolError> {
        if path.as_os_str().is_empty() || !path.exists() {
            return Ok(0);
        }
        Err(ToolError::Discovery(format!(
            "Cannot import Python tool module {path:?}; register a ToolModule instead"
        )))
    }

    /// Execute one tool call.
    ///
    /// Unknown tools answer `Unknown tool: <name>` (plus a close match) as an
    /// error-marked result; invalid arguments answer the harness-style
    /// `Invalid arguments for <name>: ...` content; executor failures answer
    /// `{"error": "<message>"}`.
    pub async fn execute(&self, tool_use: &ToolUse) -> ToolResult {
        let Some(registered) = self.tools.get(&tool_use.name) else {
            let mut message = format!("Unknown tool: {}", tool_use.name);
            let matches = get_close_matches(&tool_use.name, &self.order, 1, 0.6);
            if let Some(candidate) = matches.first() {
                message.push_str(&format!(". Did you mean '{candidate}'?"));
            }
            return ToolResult::json_error(tool_use.id.clone(), message);
        };

        let mut inputs = tool_use.input.clone();
        coerce_tool_input(&registered.tool, &mut inputs);
        if let Err(errors) = validate_arguments(&registered.tool, &inputs) {
            // Parity: harness_tools returns the pydantic error inside a dict,
            // which the registry wraps as a normal (non-error) result.
            return ToolResult::text(
                tool_use.id.clone(),
                invalid_arguments_content(&registered.tool.name, &errors),
            );
        }

        let params = registered.tool.parameter_names();
        let prepared = self.prepare_call_inputs(&inputs, &params, Some(&self.extra_env));
        match (registered.executor)(prepared).await {
            Ok(result) => result.with_id_if_empty(tool_use.id.clone()),
            Err(error) => ToolResult::json_error(tool_use.id.clone(), error.to_string()),
        }
    }

    /// Merge framework context into a tool call's model-supplied arguments.
    ///
    /// Session context is the base, execution context (task-local) wins, only
    /// parameters the tool declares are injected, and context params are
    /// stripped from the model's input so the framework values are
    /// authoritative.
    ///
    /// Parity: `ToolRegistry._prepare_call_inputs`.
    pub fn prepare_call_inputs(
        &self,
        inputs: &Map<String, Value>,
        tool_params: &BTreeSet<String>,
        extra_env: Option<&BTreeMap<String, String>>,
    ) -> Map<String, Value> {
        let mut base: BTreeMap<String, Value> = self.session_context.clone();
        if let Some(execution) = current_execution_context() {
            base.extend(execution);
        }
        let filtered: BTreeMap<String, Value> = base
            .into_iter()
            .filter(|(key, _)| tool_params.contains(key))
            .collect();
        let mut merged: Map<String, Value> = inputs
            .iter()
            .filter(|(key, _)| !is_context_param(key))
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect();

        if tool_params.contains("env") {
            let mut injected: BTreeMap<String, String> = extra_env.cloned().unwrap_or_default();
            if let Some(principal) = filtered.get("principal").and_then(Value::as_str) {
                injected.insert("HIVE_PRINCIPAL".into(), principal.to_string());
            }
            if let Some(profile) = filtered.get("profile").and_then(Value::as_str) {
                injected.insert("HIVE_BROWSER_SESSION".into(), profile.to_string());
            }
            if let Some(display) = filtered.get("profile_display_name").and_then(Value::as_str) {
                injected.insert(
                    "HIVE_BROWSER_PROFILE_DISPLAY_NAME".into(),
                    display.to_string(),
                );
            }
            if let Some(session_cwd) = filtered.get("session_cwd").and_then(Value::as_str) {
                injected.insert("HIVE_STORAGE_PATH".into(), session_cwd.to_string());
            }
            if !injected.is_empty() {
                let mut env: Map<String, Value> = merged
                    .get("env")
                    .and_then(Value::as_object)
                    .cloned()
                    .unwrap_or_default();
                for (key, value) in injected {
                    env.insert(key, Value::String(value));
                }
                merged.insert("env".into(), Value::Object(env));
            }
        }

        for (key, value) in filtered {
            merged.insert(key, value);
        }
        merged
    }

    /// Build the provider → tool-name index from credential specs.
    ///
    /// Parity: `ToolRegistry.build_provider_index` (the caller resolves the
    /// credential-spec mapping; the registry only indexes).
    pub fn build_provider_index(&mut self, mapping: &BTreeMap<String, BTreeSet<String>>) {
        self.provider_index = mapping.clone();
    }

    /// Registered tools belonging to `provider`, in registration order.
    pub fn get_by_provider(&self, provider: &str) -> Vec<(String, Tool)> {
        let Some(names) = self.provider_index.get(provider) else {
            return Vec::new();
        };
        self.get_tools()
            .into_iter()
            .filter(|(name, _)| names.contains(name))
            .collect()
    }

    /// Sorted registered tool names belonging to `provider`.
    pub fn get_tool_names_by_provider(&self, provider: &str) -> Vec<String> {
        let mut names: Vec<String> = self
            .get_by_provider(provider)
            .into_iter()
            .map(|(name, _)| name)
            .collect();
        names.sort();
        names
    }

    /// Sorted registered names that belong to any provider.
    pub fn get_all_provider_tool_names(&self) -> Vec<String> {
        let all: BTreeSet<&String> = self.provider_index.values().flatten().collect();
        let mut names: Vec<String> = self
            .tools
            .keys()
            .filter(|name| all.contains(name))
            .cloned()
            .collect();
        names.sort();
        names
    }

    /// Record already-registered in-process tools under a group so allowlists,
    /// `@server:` references and the Tool Library can see them.
    ///
    /// Parity: `ToolRegistry.record_builtin_tools`.
    pub fn record_builtin_tools(&mut self, group: &str, names: &[String]) {
        let kept: BTreeSet<String> = names
            .iter()
            .filter(|name| self.tools.contains_key(*name))
            .cloned()
            .collect();
        touch_server_order(&mut self.server_order, group);
        let members = self.server_tools.entry(group.to_string()).or_default();
        members.extend(kept);
        let catalog = catalog_entries(&self.tools, members);
        self.full_catalog.insert(group.to_string(), catalog.clone());
        self.harness_groups
            .insert(group.to_string(), (members.clone(), catalog));
    }

    /// Record a harness group's tools (a group request is a no-op the second
    /// time, mirroring `_register_harness_group`).
    ///
    /// Returns how many tools were newly registered.
    pub fn register_harness_group(&mut self, group: &str, tools: Vec<HarnessTool>) -> usize {
        if self.harness_groups.contains_key(group) {
            return 0;
        }
        touch_server_order(&mut self.server_order, group);
        self.server_tools.entry(group.to_string()).or_default();
        let mut registered = Vec::new();
        for harness in tools {
            if self.tools.contains_key(&harness.tool.name) {
                continue;
            }
            let name = harness.tool.name.clone();
            self.register(name.clone(), harness.tool, harness.executor);
            if let Some(members) = self.server_tools.get_mut(group) {
                members.insert(name.clone());
            }
            registered.push(name);
        }
        let members = self.server_tools.get(group).cloned().unwrap_or_default();
        let catalog = catalog_entries(&self.tools, &members);
        self.full_catalog.insert(group.to_string(), catalog.clone());
        self.harness_groups
            .insert(group.to_string(), (members, catalog));
        registered.len()
    }

    /// Tool names recorded from one server/group.
    pub fn get_server_tool_names(&self, server: &str) -> BTreeSet<String> {
        self.server_tools.get(server).cloned().unwrap_or_default()
    }

    /// Per-server catalog (`name`, `description`, `input_schema`, `provider`).
    pub fn get_full_catalog(&self) -> BTreeMap<String, Vec<Value>> {
        self.full_catalog.clone()
    }

    /// The first server/group (insertion order) that registered `tool_name`.
    pub fn find_origin_server(&self, tool_name: &str) -> Option<String> {
        for server in &self.server_order {
            if self
                .server_tools
                .get(server)
                .is_some_and(|names| names.contains(tool_name))
            {
                return Some(server.clone());
            }
        }
        self.server_tools
            .iter()
            .find(|(_, names)| names.contains(tool_name))
            .map(|(server, _)| server.clone())
    }

    /// Names recorded as MCP-owned (bookkeeping for RT-08).
    pub fn mcp_tool_names(&self) -> &BTreeSet<String> {
        &self.mcp_tool_names
    }
}

/// Register a server/group in the insertion-order bookkeeping list.
fn touch_server_order(order: &mut Vec<String>, server: &str) {
    if !order.iter().any(|existing| existing == server) {
        order.push(server.to_string());
    }
}

fn catalog_entries(
    tools: &BTreeMap<String, RegisteredTool>,
    members: &BTreeSet<String>,
) -> Vec<Value> {
    members
        .iter()
        .filter_map(|name| tools.get(name))
        .map(|registered| {
            json!({
                "name": registered.tool.name,
                "description": registered.tool.description,
                "input_schema": registered.tool.input_schema(),
                "provider": Value::Null,
            })
        })
        .collect()
}

fn module_result_to_value(tool_name: &str, result: &ToolResult) -> Result<ToolResult, ToolError> {
    if result.content.is_empty() {
        return Ok(ToolResult::text("", "{}"));
    }
    match serde_json::from_str::<Value>(&result.content) {
        Ok(Value::String(text)) => Ok(ToolResult::text("", text)),
        Ok(value) => Ok(ToolResult::text("", value.to_string())),
        Err(error) => Ok(ToolResult::text(
            "",
            json!({
                "error": format!("Invalid JSON response from tool '{tool_name}': {error}"),
                "raw_content": result.content,
            })
            .to_string(),
        )),
    }
}

#[cfg(test)]
mod tests {
    // Parity: framework/loader/tool_registry.py and core/tests/test_tool_registry.py
    // (go tool_registry_test.go).
    use super::*;
    use crate::tool::{CONTEXT_PARAMS, ToolResult};

    fn tool(name: &str) -> Tool {
        Tool::new(
            name,
            format!("description of {name}"),
            json!({"type": "object", "properties": {"text": {"type": "string"}}}),
        )
    }

    #[tokio::test]
    async fn override_keeps_original_position() {
        let mut registry = ToolRegistry::new();
        registry.register_sync("a", tool("a"), |_| Ok(ToolResult::text("", "a1")));
        registry.register_sync("b", tool("b"), |_| Ok(ToolResult::text("", "b1")));
        registry.register_sync("a", tool("a"), |_| Ok(ToolResult::text("", "a2")));
        assert_eq!(registry.registered_names(), vec!["a", "b"]);
        let result = registry.execute(&ToolUse::new("c1", "a", Map::new())).await;
        assert_eq!(result.content, "a2");
    }

    #[tokio::test]
    async fn unknown_tool_suggests_close_match() {
        let mut registry = ToolRegistry::new();
        registry.register_sync("existent_tool", tool("existent_tool"), |_| {
            Ok(ToolResult::text("", ""))
        });
        let result = registry
            .execute(&ToolUse::new("c1", "existant_tool", Map::new()))
            .await;
        assert!(result.is_error);
        let parsed: Value = serde_json::from_str(&result.content).expect("json");
        assert_eq!(
            parsed["error"],
            "Unknown tool: existant_tool. Did you mean 'existent_tool'?"
        );
    }

    #[tokio::test]
    async fn unknown_tool_without_close_match_has_no_hint() {
        let mut registry = ToolRegistry::new();
        registry.register_sync("read_file", tool("read_file"), |_| {
            Ok(ToolResult::text("", ""))
        });
        let result = registry
            .execute(&ToolUse::new("c1", "zzzzzzzz", Map::new()))
            .await;
        let parsed: Value = serde_json::from_str(&result.content).expect("json");
        assert_eq!(parsed["error"], "Unknown tool: zzzzzzzz");
    }

    #[tokio::test]
    async fn executor_error_becomes_error_result() {
        let mut registry = ToolRegistry::new();
        registry.register_sync("boom", tool("boom"), |_| Err(ToolError::invalid("kaboom")));
        let result = registry
            .execute(&ToolUse::new("c1", "boom", Map::new()))
            .await;
        assert!(result.is_error);
        let parsed: Value = serde_json::from_str(&result.content).expect("json");
        assert_eq!(parsed["error"], "kaboom");
    }

    #[tokio::test]
    async fn invalid_arguments_use_harness_wrapper() {
        let mut registry = ToolRegistry::new();
        registry.register_sync(
            "needs",
            Tool::new(
                "needs",
                "needs a path",
                json!({"type": "object", "properties": {"path": {"type": "string"}}, "required": ["path"]}),
            ),
            |_| Ok(ToolResult::text("", "ran")),
        );
        let result = registry
            .execute(&ToolUse::new("c1", "needs", Map::new()))
            .await;
        assert!(!result.is_error);
        let parsed: Value = serde_json::from_str(&result.content).expect("json");
        assert_eq!(
            parsed["error"],
            "Invalid arguments for needs: path: field required"
        );
    }

    #[tokio::test]
    async fn input_is_coerced_before_dispatch() {
        let mut registry = ToolRegistry::new();
        registry.register_sync(
            "count",
            Tool::new(
                "count",
                "count",
                json!({"type": "object", "properties": {"n": {"type": "integer"}}, "required": ["n"]}),
            ),
            |inputs| Ok(ToolResult::text("", inputs["n"].to_string())),
        );
        let mut input = Map::new();
        input.insert("n".into(), json!("42"));
        let result = registry.execute(&ToolUse::new("c1", "count", input)).await;
        assert_eq!(result.content, "42");
    }

    #[test]
    fn register_function_generates_schema() {
        let mut registry = ToolRegistry::new();
        registry.register_function(
            "echo",
            "",
            &[
                FuncParam::new("text", "str", false),
                FuncParam::new("times", "int", true),
            ],
            |_| Ok(ToolResult::text("", "ok")),
        );
        let tool = registry.get_tool("echo").expect("registered");
        assert_eq!(tool.description, "Execute echo");
        assert_eq!(tool.input_schema()["properties"]["text"]["type"], "string");
        assert_eq!(
            tool.input_schema()["properties"]["times"]["type"],
            "integer"
        );
        assert_eq!(tool.input_schema()["required"], json!(["text"]));
    }

    #[tokio::test]
    async fn session_and_execution_context_are_injected_for_declared_params_only() {
        let mut registry = ToolRegistry::new();
        registry.register_sync(
            "ctx",
            Tool::new(
                "ctx",
                "ctx",
                json!({"type": "object", "properties": {"agent_id": {"type": "string"}, "other": {"type": "string"}}}),
            ),
            |inputs| Ok(ToolResult::text("", json!(inputs).to_string())),
        );
        registry.set_session_context(BTreeMap::from([("agent_id".into(), json!("sess"))]));
        let mut input = Map::new();
        input.insert("agent_id".into(), json!("llm-tried-to-override"));
        input.insert("other".into(), json!("kept"));

        let result = registry.execute(&ToolUse::new("c1", "ctx", input)).await;
        let parsed: Value = serde_json::from_str(&result.content).expect("json");
        assert_eq!(parsed["agent_id"], "sess");
        assert_eq!(parsed["other"], "kept");

        let execution = BTreeMap::from([("agent_id".to_string(), json!("exec"))]);
        let result = crate::context::with_execution_context(execution, async {
            let mut input = Map::new();
            input.insert("agent_id".into(), json!("llm"));
            registry.execute(&ToolUse::new("c2", "ctx", input)).await
        })
        .await;
        let parsed: Value = serde_json::from_str(&result.content).expect("json");
        assert_eq!(parsed["agent_id"], "exec");
    }

    #[tokio::test]
    async fn identity_env_reaches_terminal_style_tools() {
        let mut registry = ToolRegistry::new();
        registry.register_sync(
            "termish",
            Tool::new(
                "termish",
                "termish",
                json!({"type": "object", "properties": {
                    "env": {"type": "object"},
                    "principal": {"type": "string"},
                    "profile": {"type": "string"},
                    "session_cwd": {"type": "string"}
                }}),
            ),
            |inputs| Ok(ToolResult::text("", json!(inputs["env"]).to_string())),
        );
        registry.set_session_context(BTreeMap::from([
            ("principal".into(), json!("colony:acme:queen")),
            ("profile".into(), json!("agent-1")),
            ("session_cwd".into(), json!("/tmp/work")),
        ]));
        registry.set_extra_env(BTreeMap::from([("HIVE_QUEEN_ID".into(), "q1".into())]));
        let mut input = Map::new();
        input.insert(
            "env".into(),
            json!({"KEEP": "yes", "HIVE_PRINCIPAL": "spoofed"}),
        );
        let result = registry
            .execute(&ToolUse::new("c1", "termish", input))
            .await;
        let parsed: Value = serde_json::from_str(&result.content).expect("json");
        assert_eq!(parsed["KEEP"], "yes");
        assert_eq!(parsed["HIVE_PRINCIPAL"], "colony:acme:queen");
        assert_eq!(parsed["HIVE_BROWSER_SESSION"], "agent-1");
        assert_eq!(parsed["HIVE_STORAGE_PATH"], "/tmp/work");
        assert_eq!(parsed["HIVE_QUEEN_ID"], "q1");
    }

    #[tokio::test]
    async fn discover_from_module_handles_invalid_json_and_mock() {
        let mut module = ToolModule::default();
        module.tools.insert("bad_tool".into(), tool("bad_tool"));
        module.tools.insert("mock_tool".into(), tool("mock_tool"));
        module.tool_executor = Some(Arc::new(|tool_use: ToolUse| {
            if tool_use.name == "bad_tool" {
                Ok(ToolResult::text("x", "not {valid json"))
            } else {
                Ok(ToolResult::text("x", ""))
            }
        }));
        let mut registry = ToolRegistry::new();
        assert_eq!(registry.discover_from_module(&module), 2);

        let result = registry
            .execute(&ToolUse::new("c1", "bad_tool", Map::new()))
            .await;
        let parsed: Value = serde_json::from_str(&result.content).expect("json");
        assert_eq!(parsed["raw_content"], "not {valid json");
        assert!(
            parsed["error"]
                .as_str()
                .is_some_and(|text| text.contains("Invalid JSON response"))
        );

        let result = registry
            .execute(&ToolUse::new("c2", "mock_tool", Map::new()))
            .await;
        assert_eq!(result.content, "{}");
    }

    #[test]
    fn discover_from_module_without_executor_uses_mock() {
        let mut module = ToolModule::default();
        module.tools.insert("mock".into(), tool("mock"));
        let mut registry = ToolRegistry::new();
        assert_eq!(registry.discover_from_module(&module), 1);
        let tool = registry.get_tool("mock").expect("registered");
        assert_eq!(tool.name, "mock");
    }

    #[test]
    fn discover_from_module_path_is_explicit() {
        let registry = ToolRegistry::new();
        assert_eq!(
            registry
                .discover_from_module_path(std::path::Path::new(""))
                .expect("empty"),
            0
        );
        let dir = tempfile::tempdir().expect("tempdir");
        let missing = dir.path().join("nope.py");
        assert_eq!(
            registry
                .discover_from_module_path(&missing)
                .expect("missing"),
            0
        );
        let existing = dir.path().join("tools.py");
        std::fs::write(&existing, "").expect("write");
        let error = registry
            .discover_from_module_path(&existing)
            .expect_err("explicit");
        assert!(error.to_string().contains("register a ToolModule instead"));
    }

    #[test]
    fn provider_index_filters_and_sorts() {
        let mut registry = ToolRegistry::new();
        for name in ["zeta", "alpha", "other"] {
            registry.register_sync(name, tool(name), |_| Ok(ToolResult::text("", "")));
        }
        registry.build_provider_index(&BTreeMap::from([(
            "linear".to_string(),
            BTreeSet::from(["zeta".to_string(), "alpha".to_string()]),
        )]));
        assert_eq!(
            registry.get_tool_names_by_provider("linear"),
            vec!["alpha", "zeta"]
        );
        assert_eq!(
            registry.get_all_provider_tool_names(),
            vec!["alpha", "zeta"]
        );
        assert!(registry.get_by_provider("nobody").is_empty());
    }

    #[test]
    fn record_builtin_tools_only_records_registered_names() {
        let mut registry = ToolRegistry::new();
        registry.register_sync("browser_setup", tool("browser_setup"), |_| {
            Ok(ToolResult::text("", ""))
        });
        registry.record_builtin_tools(
            "browser",
            &["browser_setup".to_string(), "not_registered".to_string()],
        );
        assert_eq!(
            registry.get_server_tool_names("browser"),
            BTreeSet::from(["browser_setup".to_string()])
        );
        let catalog = registry.get_full_catalog();
        assert_eq!(catalog["browser"][0]["name"], "browser_setup");
        assert_eq!(catalog["browser"][0]["provider"], Value::Null);
        assert_eq!(
            registry.find_origin_server("browser_setup").as_deref(),
            Some("browser")
        );
        assert_eq!(registry.find_origin_server("nope"), None);
    }

    #[test]
    fn harness_group_is_idempotent_and_skips_shadowed_names() {
        let mut registry = ToolRegistry::new();
        registry.register_sync("taken", tool("taken"), |_| Ok(ToolResult::text("", "")));
        let harness = |name: &str| HarnessTool {
            tool: tool(name),
            executor: Arc::new(|_| Box::pin(async { Ok(ToolResult::text("", "")) })),
        };
        let first =
            registry.register_harness_group("group", vec![harness("taken"), harness("fresh")]);
        assert_eq!(first, 1);
        assert_eq!(
            registry.get_server_tool_names("group"),
            BTreeSet::from(["fresh".to_string()])
        );
        assert_eq!(
            registry.register_harness_group("group", vec![harness("another")]),
            0
        );
    }

    #[test]
    fn strip_context_params_leaves_other_required_entries() {
        let schema = json!({"type": "object", "properties": {}, "required": ["a", "agent_id"]});
        let stripped = crate::tool::strip_context_params(&schema);
        assert_eq!(stripped["required"], json!(["a"]));
        assert!(CONTEXT_PARAMS.contains(&"agent_id"));
    }
}
