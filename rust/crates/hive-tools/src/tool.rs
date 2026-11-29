//! Tool definitions and results.
//!
//! Trace: RT-07. Parity: `framework/llm/provider.py::Tool` /
//! `ToolResult`, and `framework/loader/tool_registry.py::ToolRegistry`
//! (CONTEXT_PARAMS, CONCURRENCY_SAFE_TOOLS, produces-image naming rule).

use std::collections::BTreeSet;
use std::sync::OnceLock;

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Framework-internal context keys injected into tool calls.
///
/// Parity: `ToolRegistry.CONTEXT_PARAMS`. They are stripped from the
/// LLM-facing schema and force-injected at call time (see
/// [`crate::registry::ToolRegistry::prepare_call_inputs`]).
pub const CONTEXT_PARAMS: &[&str] = &[
    "agent_id",
    "data_dir",
    "profile",
    "profile_display_name",
    "session_cwd",
    "colony_id",
    "principal",
];

/// Tools that perform no filesystem/process/network writes and are safe to
/// run concurrently with other safe tools in the same assistant turn.
///
/// Parity: `ToolRegistry.CONCURRENCY_SAFE_TOOLS`.
pub const CONCURRENCY_SAFE_TOOLS: &[&str] = &[
    "pdf_read",
    "terminal_rg",
    "terminal_glob",
    "terminal_output_get",
    "web_scrape",
    "search_papers",
    "search_wikipedia",
    "download_paper",
];

/// Tool names matching this pattern are assumed to return image content.
///
/// Parity: `tool_registry._IMAGE_TOOL_NAME_RE` (case-insensitive, bare name).
const IMAGE_TOOL_PATTERN: &str =
    r"(?i)(screenshot|screen_capture|capture_image|render_image|get_image|snapshot_image)";

fn image_tool_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    // INFALLIBLE: the pattern is a constant literal exercised by the unit tests.
    RE.get_or_init(|| Regex::new(IMAGE_TOOL_PATTERN).expect("constant image-tool regex"))
}

/// Whether a tool name announces image output (used to hide it from
/// text-only models).
pub fn produces_image_name(name: &str) -> bool {
    image_tool_re().is_match(name)
}

/// Whether `name` is a framework context parameter.
pub fn is_context_param(name: &str) -> bool {
    CONTEXT_PARAMS.contains(&name)
}

/// A model-facing tool definition plus the runtime flags the registry needs.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Tool {
    /// Tool name (unique in a registry).
    pub name: String,
    /// Human/model-facing description.
    #[serde(default)]
    pub description: String,
    /// JSON-Schema object describing the arguments.
    #[serde(default)]
    pub parameters: Value,
    /// True when the tool returns image content.
    #[serde(default)]
    pub produces_image: bool,
    /// True when the tool is safe to run concurrently.
    #[serde(default)]
    pub concurrency_safe: bool,
}

/// Alias matching the name used by the tool-definition contract
/// (`contracts/tool-definitions.json`).
pub type ToolDefinition = Tool;

impl Tool {
    /// Build a tool, deriving `produces_image` and `concurrency_safe` from the
    /// name the same way Python's registry does.
    pub fn new(name: impl Into<String>, description: impl Into<String>, parameters: Value) -> Self {
        let name = name.into();
        let produces_image = produces_image_name(&name);
        let concurrency_safe = CONCURRENCY_SAFE_TOOLS.contains(&name.as_str());
        Self {
            name,
            description: description.into(),
            parameters,
            produces_image,
            concurrency_safe,
        }
    }

    /// The argument schema, normalized to an object schema when absent.
    pub fn input_schema(&self) -> Value {
        if self.parameters.is_null() {
            json!({"type": "object", "properties": {}})
        } else {
            self.parameters.clone()
        }
    }

    /// The projection sent to an LLM: `name` / `description` / `input_schema`
    /// with framework context params stripped.
    ///
    /// Parity: `_convert_mcp_tool_to_framework_tool` + the provider's
    /// `_tool_to_openai_format` projection.
    pub fn model_schema(&self) -> Value {
        json!({
            "name": self.name,
            "description": self.description,
            "input_schema": strip_context_params(&self.input_schema()),
        })
    }

    /// Names this tool declares as accepted arguments.
    pub fn parameter_names(&self) -> BTreeSet<String> {
        let schema = self.input_schema();
        let mut out = BTreeSet::new();
        if let Some(props) = schema.get("properties").and_then(Value::as_object) {
            out.extend(props.keys().cloned());
        }
        out
    }
}

/// One tool invocation.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ToolUse {
    /// Provider-assigned call id.
    #[serde(default)]
    pub id: String,
    /// Tool name.
    #[serde(default)]
    pub name: String,
    /// Arguments supplied by the model.
    #[serde(default)]
    pub input: serde_json::Map<String, Value>,
}

impl ToolUse {
    /// Construct a call.
    pub fn new(
        id: impl Into<String>,
        name: impl Into<String>,
        input: serde_json::Map<String, Value>,
    ) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            input,
        }
    }
}

/// The outcome of one tool call.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ToolResult {
    /// Id of the call this answers.
    #[serde(default)]
    pub tool_use_id: String,
    /// Content shown to the model.
    #[serde(default)]
    pub content: String,
    /// Whether the loop should surface this as a tool error.
    #[serde(default)]
    pub is_error: bool,
    /// Image blocks produced by the tool (`image_url` blocks).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_content: Option<Vec<Value>>,
}

impl ToolResult {
    /// Plain successful content.
    pub fn text(tool_use_id: impl Into<String>, content: impl Into<String>) -> Self {
        Self {
            tool_use_id: tool_use_id.into(),
            content: content.into(),
            is_error: false,
            image_content: None,
        }
    }

    /// Content that must not be used as a successful tool result.
    pub fn error(tool_use_id: impl Into<String>, content: impl Into<String>) -> Self {
        Self {
            tool_use_id: tool_use_id.into(),
            content: content.into(),
            is_error: true,
            image_content: None,
        }
    }

    /// The registry's error envelope: `{"error": "<message>"}` with `is_error`.
    ///
    /// Parity: `executor` in `tool_registry.py` — `ToolResult(content=
    /// json.dumps({"error": error_msg}), is_error=True)`. The separator is the
    /// Python default `": "`; consumers parse the JSON, so whitespace is not
    /// semantic (ADR-003).
    pub fn json_error(tool_use_id: impl Into<String>, message: impl AsRef<str>) -> Self {
        let quoted = serde_json::to_string(message.as_ref()).unwrap_or_else(|_| "\"\"".to_string());
        Self::error(tool_use_id, format!("{{\"error\": {quoted}}}"))
    }

    /// Attach image blocks, preserving the text content.
    pub fn with_images(mut self, images: Vec<Value>) -> Self {
        self.image_content = Some(images);
        self
    }

    /// Fill an empty call id with `tool_use_id` (Python's `_wrap_result`).
    pub fn with_id_if_empty(mut self, tool_use_id: impl Into<String>) -> Self {
        if self.tool_use_id.is_empty() {
            self.tool_use_id = tool_use_id.into();
        }
        self
    }
}

/// Return a copy of a JSON Schema object without the framework context params.
///
/// Parity: `ToolRegistry._convert_mcp_tool_to_framework_tool` (properties and
/// `required` are filtered; the input map is left untouched).
pub fn strip_context_params(schema: &Value) -> Value {
    let Some(object) = schema.as_object() else {
        return schema.clone();
    };
    let mut out = object.clone();
    if let Some(properties) = object.get("properties").and_then(Value::as_object) {
        let mut kept = serde_json::Map::new();
        for (name, value) in properties {
            if !is_context_param(name) {
                kept.insert(name.clone(), value.clone());
            }
        }
        out.insert("properties".into(), Value::Object(kept));
    }
    match object.get("required") {
        Some(Value::Array(required)) => {
            let filtered: Vec<Value> = required
                .iter()
                .filter(|value| value.as_str().is_none_or(|name| !is_context_param(name)))
                .cloned()
                .collect();
            out.insert("required".into(), Value::Array(filtered));
        }
        Some(Value::String(name)) if is_context_param(name) => {
            out.remove("required");
        }
        _ => {}
    }
    Value::Object(out)
}

#[cfg(test)]
mod tests {
    // Parity: framework/llm/provider.py::Tool/ToolResult;
    // tool_registry.CONTEXT_PARAMS / CONCURRENCY_SAFE_TOOLS.
    use super::*;

    #[test]
    fn image_name_rule_matches_upstream() {
        assert!(produces_image_name("browser_screenshot"));
        assert!(produces_image_name("SCREEN_CAPTURE"));
        assert!(produces_image_name("chart_render_image"));
        assert!(!produces_image_name("read_file"));
        assert!(!produces_image_name("terminal_exec"));
    }

    #[test]
    fn concurrency_safe_is_derived_from_name() {
        let tool = Tool::new("web_scrape", "read", json!({}));
        assert!(tool.concurrency_safe);
        let write = Tool::new("write_file", "write", json!({}));
        assert!(!write.concurrency_safe);
    }

    #[test]
    fn strip_removes_properties_and_required_only_for_context_params() {
        let schema = json!({
            "type": "object",
            "properties": {
                "command": {"type": "string"},
                "session_cwd": {"type": ["string", "null"]},
                "principal": {"type": "string"},
            },
            "required": ["command", "session_cwd"],
        });
        let stripped = strip_context_params(&schema);
        let props = stripped["properties"].as_object().expect("properties");
        assert!(props.contains_key("command"));
        assert!(!props.contains_key("session_cwd"));
        assert!(!props.contains_key("principal"));
        assert_eq!(stripped["required"], json!(["command"]));
        // Input left untouched.
        assert_eq!(schema["required"], json!(["command", "session_cwd"]));
    }

    #[test]
    fn model_schema_projects_name_description_and_input_schema() {
        let tool = Tool::new(
            "read_file",
            "Read",
            json!({"type": "object", "properties": {"path": {"type": "string"}}, "required": ["path"]}),
        );
        let schema = tool.model_schema();
        assert_eq!(schema["name"], "read_file");
        assert_eq!(schema["description"], "Read");
        assert_eq!(schema["input_schema"]["required"], json!(["path"]));
    }

    #[test]
    fn json_error_keeps_python_separator_and_escapes() {
        let result = ToolResult::json_error("c1", "Unknown tool: x\n");
        assert!(result.is_error);
        let parsed: Value = serde_json::from_str(&result.content).expect("json");
        assert_eq!(parsed["error"], "Unknown tool: x\n");
    }
}
