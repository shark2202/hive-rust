//! Tool definitions shared by every integration module.
//!
//! Trace: TOOL-02. Upstream: `tools/src/aden_tools/tools/**` (`@mcp.tool()`
//! metadata) and `go_hive/go-hive/internal/tools/integrations/gen_catalog.py`
//! (schema extraction rules). Parity: FastMCP's derived schema — the function
//! name, first docstring paragraph, and positional parameters (JSON type,
//! required flag, default) captured by `scripts/gen-integration-tools.py`.
//!
//! A definition and its handler travel together in a [`RegisteredTool`]. The
//! handler returns the JSON object the Python function returns; expected
//! failures are `{"error": ...}` objects (R-021), never panics.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use serde_json::{Map, Value, json};

use crate::credentials::CredentialAdapter;
use crate::http::HttpClient;

/// A handler's future: resolves to the JSON object the Python tool returns.
pub type ToolFuture = Pin<Box<dyn Future<Output = Value> + Send>>;
/// A tool handler: arguments plus the injected context.
pub type ToolHandler = Arc<dyn Fn(Map<String, Value>, &ToolContext) -> ToolFuture + Send + Sync>;

/// One positional parameter of a tool function.
#[derive(Clone, Debug, PartialEq)]
pub struct ParamDef {
    /// Parameter name.
    pub name: &'static str,
    /// JSON-schema type (`string`, `integer`, `number`, `boolean`, `array`,
    /// `object`).
    pub json_type: &'static str,
    /// Whether the parameter has no default in the Python signature.
    pub required: bool,
    /// JSON default value, when the parameter is optional.
    pub default: Option<Value>,
}

impl ParamDef {
    /// Required parameter without a default.
    pub const fn required(name: &'static str, json_type: &'static str) -> Self {
        Self {
            name,
            json_type,
            required: true,
            default: None,
        }
    }

    /// Optional parameter with a JSON default.
    pub fn optional(name: &'static str, json_type: &'static str, default: Value) -> Self {
        Self {
            name,
            json_type,
            required: false,
            default: Some(default),
        }
    }
}

/// A model-facing tool definition, traceable to its upstream module.
#[derive(Clone, Debug, PartialEq)]
pub struct ToolDef {
    /// Upstream package directory (e.g. `time_tool`).
    pub module: &'static str,
    /// Tool name (the Python function name).
    pub name: &'static str,
    /// First docstring paragraph, whitespace-normalised.
    pub description: &'static str,
    /// Positional parameters in signature order.
    pub params: Vec<ParamDef>,
}

impl ToolDef {
    /// Build a definition.
    pub fn new(
        module: &'static str,
        name: &'static str,
        description: &'static str,
        params: Vec<ParamDef>,
    ) -> Self {
        Self {
            module,
            name,
            description,
            params,
        }
    }

    /// JSON Schema for the arguments (FastMCP's derived schema shape).
    pub fn input_schema(&self) -> Value {
        let mut properties = Map::new();
        let mut required = Vec::new();
        for param in &self.params {
            let mut property = Map::new();
            property.insert("type".into(), json!(param.json_type));
            if let Some(default) = &param.default {
                property.insert("default".into(), default.clone());
            }
            properties.insert(param.name.to_string(), Value::Object(property));
            if param.required {
                required.push(json!(param.name));
            }
        }
        let mut schema = Map::new();
        schema.insert("type".into(), json!("object"));
        schema.insert("properties".into(), Value::Object(properties));
        if !required.is_empty() {
            schema.insert("required".into(), Value::Array(required));
        }
        Value::Object(schema)
    }

    /// The framework [`hive_tools::tool::Tool`] for this definition.
    pub fn to_tool(&self) -> hive_tools::tool::Tool {
        hive_tools::tool::Tool::new(self.name, self.description, self.input_schema())
    }

    /// Contract-comparable projection, in the shape of
    /// `contracts/integration-tools.json`.
    pub fn contract_shape(&self) -> Value {
        json!({
            "module": self.module,
            "name": self.name,
            "description": self.description,
            "params": self.params.iter().map(|param| json!({
                "name": param.name,
                "type": param.json_type,
                "required": param.required,
                "default": param.default,
            })).collect::<Vec<_>>(),
        })
    }
}

/// Injected dependencies for one tool call.
#[derive(Clone)]
pub struct ToolContext {
    /// Outbound HTTP (real client in production, mock in tests).
    pub http: Arc<dyn HttpClient>,
    /// Credential lookup (`CredentialStoreAdapter` semantics).
    pub credentials: Arc<dyn CredentialAdapter>,
}

impl ToolContext {
    /// Build a context from its parts.
    pub fn new(http: Arc<dyn HttpClient>, credentials: Arc<dyn CredentialAdapter>) -> Self {
        Self { http, credentials }
    }
}

impl std::fmt::Debug for ToolContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ToolContext").finish_non_exhaustive()
    }
}

/// A definition plus its handler.
#[derive(Clone)]
pub struct RegisteredTool {
    /// Model-facing definition.
    pub definition: ToolDef,
    /// Call implementation.
    pub handler: ToolHandler,
}

impl std::fmt::Debug for RegisteredTool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RegisteredTool")
            .field("definition", &self.definition)
            .finish_non_exhaustive()
    }
}

impl RegisteredTool {
    /// Build a registered tool from a definition and an async function.
    pub fn new<F, Fut>(definition: ToolDef, handler: F) -> Self
    where
        F: Fn(Map<String, Value>, &ToolContext) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Value> + Send + 'static,
    {
        Self {
            definition,
            handler: Arc::new(move |args, ctx| Box::pin(handler(args, ctx))),
        }
    }

    /// Invoke the handler.
    pub async fn call(&self, args: Map<String, Value>, ctx: &ToolContext) -> Value {
        (self.handler)(args, ctx).await
    }
}

/// The upstream `{"error": ...}` object.
pub fn error_object(message: impl Into<String>) -> Value {
    json!({"error": message.into()})
}

/// Read a required string argument. Python's FastMCP validates presence; a
/// missing or non-string value is reported with the same shape as an
/// upstream validation failure.
pub fn required_str(args: &Map<String, Value>, name: &str) -> Result<String, Value> {
    match args.get(name) {
        Some(Value::String(value)) => Ok(value.clone()),
        Some(other) => Ok(other.to_string()),
        None => Err(error_object(format!("Missing required argument: '{name}'"))),
    }
}

/// Read an optional string argument, falling back to `default`.
pub fn optional_str(args: &Map<String, Value>, name: &str, default: &str) -> String {
    match args.get(name) {
        Some(Value::String(value)) => value.clone(),
        Some(other) if !other.is_null() => other.to_string(),
        _ => default.to_string(),
    }
}

/// Read an optional integer argument, falling back to `default`.
pub fn optional_i64(args: &Map<String, Value>, name: &str, default: i64) -> i64 {
    match args.get(name) {
        Some(Value::Number(number)) => number
            .as_i64()
            .or_else(|| number.as_f64().map(|value| value as i64))
            .unwrap_or(default),
        Some(Value::String(text)) => text.parse().unwrap_or(default),
        _ => default,
    }
}

/// Read an optional boolean argument, falling back to `default`.
pub fn optional_bool(args: &Map<String, Value>, name: &str, default: bool) -> bool {
    match args.get(name) {
        Some(Value::Bool(flag)) => *flag,
        Some(Value::String(text)) => text.eq_ignore_ascii_case("true"),
        _ => default,
    }
}

/// Read a required float argument.
pub fn required_f64(args: &Map<String, Value>, name: &str) -> Result<f64, Value> {
    match args.get(name) {
        Some(Value::Number(number)) => number
            .as_f64()
            .ok_or_else(|| error_object(format!("Invalid number for '{name}'"))),
        Some(Value::String(text)) => text
            .parse()
            .map_err(|_| error_object(format!("Invalid number for '{name}'"))),
        _ => Err(error_object(format!("Missing required argument: '{name}'"))),
    }
}
