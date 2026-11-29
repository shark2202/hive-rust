//! MCP tool discovery and call-result conversion.
//!
//! Trace: RT-08. Parity: `framework/loader/mcp_client.py::MCPTool`,
//! `_split_mcp_content`, `_call_tool_stdio_async`; result wrapping follows
//! `framework/loader/tool_registry.py` (`_wrap_result`) so callers can hand
//! the value straight to the agent loop.

use serde_json::{Map, Value, json};

use crate::error::McpError;

/// A tool advertised by an MCP server.
///
/// Parity: `MCPTool` (name/description/input_schema/server_name).
#[derive(Clone, Debug, PartialEq)]
pub struct McpTool {
    /// Tool name as the server advertises it.
    pub name: String,
    /// Model-facing description.
    pub description: String,
    /// JSON Schema for the arguments.
    pub input_schema: Value,
    /// Server this tool came from.
    pub server_name: String,
}

impl McpTool {
    /// Build a tool from one `tools/list` entry.
    pub fn from_listing(server_name: &str, value: &Value) -> Self {
        Self {
            name: value
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            description: value
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            input_schema: value
                .get("inputSchema")
                .cloned()
                .unwrap_or_else(|| json!({})),
            server_name: server_name.to_string(),
        }
    }

    /// Project this tool into the framework's tool-definition contract.
    ///
    /// Parity: `_convert_mcp_tool_to_framework_tool` only renames the schema
    /// field; context-parameter stripping happens later in the registry.
    pub fn to_definition(&self) -> hive_tools::ToolDefinition {
        hive_tools::Tool::new(
            self.name.clone(),
            self.description.clone(),
            self.input_schema.clone(),
        )
    }

    /// The set of top-level argument names (the injectable context params).
    pub fn parameter_names(&self) -> Vec<String> {
        self.input_schema
            .get("properties")
            .and_then(Value::as_object)
            .map(|map| map.keys().cloned().collect())
            .unwrap_or_default()
    }
}

/// The value an MCP call produced, before it becomes a tool result.
#[derive(Clone, Debug, PartialEq)]
pub enum McpCallOutput {
    /// Text content only.
    Text(String),
    /// Text plus OpenAI-style image/file blocks.
    Content {
        /// Joined text.
        text: String,
        /// `image_url` / `file` blocks.
        images: Vec<Value>,
    },
    /// Content list was empty (Python returns `None`).
    Empty,
    /// A non-text payload (HTTP transports may return structured values).
    Json(Value),
}

impl McpCallOutput {
    /// Convert into the tool-result envelope the agent loop consumes.
    ///
    /// Parity: `ToolRegistry._wrap_result`: `_images` dicts carry the text as
    /// `content` and the blocks as `image_content`; a missing value becomes
    /// the JSON text `null`.
    pub fn to_tool_result(&self, tool_use_id: impl Into<String>) -> hive_tools::ToolResult {
        let id = tool_use_id.into();
        match self {
            Self::Text(text) => hive_tools::ToolResult::text(id, text.clone()),
            Self::Content { text, images } => hive_tools::ToolResult {
                tool_use_id: id,
                content: text.clone(),
                is_error: false,
                image_content: Some(images.clone()),
            },
            Self::Empty => hive_tools::ToolResult::text(id, "null"),
            Self::Json(value) => hive_tools::ToolResult::text(id, value.to_string()),
        }
    }
}

/// Split a content list into joined text plus image/file blocks.
///
/// Parity: `_split_mcp_content`. Text items are joined with `\n`; image
/// items with `application/pdf` become OpenAI `file` blocks (LiteLLM remaps
/// those per provider) and other mime types become `image_url` data URIs.
pub fn split_mcp_content(items: &[Value]) -> (String, Vec<Value>) {
    let mut texts: Vec<String> = Vec::new();
    let mut images: Vec<Value> = Vec::new();
    for item in items {
        if let Some(text) = item.get("text").and_then(Value::as_str) {
            texts.push(text.to_string());
            continue;
        }
        let data = item.get("data");
        let mime = item.get("mimeType").and_then(Value::as_str);
        if let (Some(data), Some(mime)) = (data.and_then(Value::as_str), mime) {
            if mime.eq_ignore_ascii_case("application/pdf") {
                let filename = item
                    .get("_meta")
                    .and_then(|meta| meta.get("filename"))
                    .and_then(Value::as_str)
                    .unwrap_or("document.pdf")
                    .to_string();
                let mut file = Map::new();
                file.insert(
                    "file_data".into(),
                    Value::String(format!("data:application/pdf;base64,{data}")),
                );
                file.insert("filename".into(), Value::String(filename));
                images.push(json!({"type": "file", "file": file}));
            } else {
                images.push(json!({
                    "type": "image_url",
                    "image_url": {"url": format!("data:{mime};base64,{data}")},
                }));
            }
            continue;
        }
        if let Some(data) = data {
            texts.push(match data {
                Value::String(text) => text.clone(),
                other => other.to_string(),
            });
        }
    }
    (texts.join("\n"), images)
}

/// Convert a `tools/call` result into a call output.
///
/// Parity: `_call_tool_stdio_async` — server-side `isError` results become
/// the `[Server: ...] [Transport: ...] Tool '...' failed: ...` error; empty
/// content becomes [`McpCallOutput::Empty`].
pub fn stdio_call_output(
    server: &str,
    transport: &str,
    tool: &str,
    result: &Value,
) -> Result<McpCallOutput, McpError> {
    if result.get("isError").and_then(Value::as_bool) == Some(true) {
        let error_text = result
            .get("content")
            .and_then(Value::as_array)
            .and_then(|items| items.first())
            .and_then(|item| item.get("text"))
            .and_then(Value::as_str)
            .unwrap_or_default();
        return Err(McpError::message(format!(
            "[Server: {server}] [Transport: {transport}] Tool '{tool}' failed: {error_text}"
        )));
    }
    let Some(items) = result.get("content").and_then(Value::as_array) else {
        return Ok(McpCallOutput::Empty);
    };
    if items.is_empty() {
        return Ok(McpCallOutput::Empty);
    }
    let (text, images) = split_mcp_content(items);
    if !images.is_empty() {
        return Ok(McpCallOutput::Content { text, images });
    }
    if text.is_empty() {
        return Ok(McpCallOutput::Empty);
    }
    Ok(McpCallOutput::Text(text))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn listing_becomes_definition() {
        let tool = McpTool::from_listing(
            "srv",
            &json!({
                "name": "echo",
                "description": "Echo text",
                "inputSchema": {"type": "object", "properties": {"text": {"type": "string"}}}
            }),
        );
        assert_eq!(tool.parameter_names(), vec!["text"]);
        let definition = tool.to_definition();
        assert_eq!(definition.name, "echo");
        assert_eq!(definition.description, "Echo text");
        assert_eq!(
            definition.parameters["properties"]["text"]["type"],
            "string"
        );
    }

    #[test]
    fn text_content_joins_with_newlines() {
        let (text, images) = split_mcp_content(&[
            json!({"type": "text", "text": "one"}),
            json!({"type": "text", "text": "two"}),
        ]);
        assert_eq!(text, "one\ntwo");
        assert!(images.is_empty());
    }

    #[test]
    fn pdf_content_becomes_file_block() {
        let (text, images) = split_mcp_content(&[json!({
            "type": "image",
            "data": "JVBERi0=",
            "mimeType": "application/pdf",
            "_meta": {"filename": "репорт.pdf"}
        })]);
        assert!(text.is_empty());
        assert_eq!(images[0]["type"], "file");
        assert_eq!(images[0]["file"]["filename"], "репорт.pdf");
        assert_eq!(
            images[0]["file"]["file_data"],
            "data:application/pdf;base64,JVBERi0="
        );
    }

    #[test]
    fn image_content_becomes_image_url() {
        let (_, images) = split_mcp_content(&[json!({
            "type": "image",
            "data": "aGVsbG8=",
            "mimeType": "image/png"
        })]);
        assert_eq!(images[0]["type"], "image_url");
        assert_eq!(
            images[0]["image_url"]["url"],
            "data:image/png;base64,aGVsbG8="
        );
    }

    #[test]
    fn server_error_results_are_errors() {
        let error = stdio_call_output(
            "srv",
            "stdio",
            "boom",
            &json!({"isError": true, "content": [{"type": "text", "text": "kaboom"}]}),
        )
        .unwrap_err();
        assert_eq!(
            error.to_string(),
            "[Server: srv] [Transport: stdio] Tool 'boom' failed: kaboom"
        );
    }

    #[test]
    fn empty_and_text_results() {
        assert_eq!(
            stdio_call_output("s", "stdio", "t", &json!({"content": []})).unwrap(),
            McpCallOutput::Empty
        );
        assert_eq!(
            stdio_call_output(
                "s",
                "stdio",
                "t",
                &json!({"content": [{"type": "text", "text": "hi"}]})
            )
            .unwrap(),
            McpCallOutput::Text("hi".into())
        );
    }

    #[test]
    fn tool_result_mapping_matches_wrap_result() {
        let result = McpCallOutput::Content {
            text: "caption".into(),
            images: vec![json!({"type": "image_url"})],
        }
        .to_tool_result("call-1");
        assert_eq!(result.content, "caption");
        assert!(result.image_content.is_some());
        assert_eq!(
            McpCallOutput::Empty.to_tool_result("call-2").content,
            "null"
        );
        assert_eq!(
            McpCallOutput::Json(json!({"a": 1}))
                .to_tool_result("call-3")
                .content,
            r#"{"a":1}"#
        );
    }
}
