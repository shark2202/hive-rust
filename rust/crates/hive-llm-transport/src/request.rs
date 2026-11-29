//! Request shaping for the OpenAI chat-completions and Anthropic Messages
//! wire protocols.
//!
//! Trace: RT-03. Parity: `framework/llm/litellm.py` (`_build_system_message`,
//! `_append_json_instruction`, `_apply_history_cache_breakpoint`,
//! `_tool_to_openai_format`, `complete`/`stream`) and Go
//! `internal/llm/transport.go` (`openAIRequestBody`, `anthropicRequestBody`,
//! `anthropicMessages`, `anthropicTools`, `anthropicRequestHeaders`).

use std::collections::BTreeMap;

use serde_json::{Map, Value, json};

use crate::base_url::{ANTHROPIC_VERSION, api_base_needs_bearer_auth, wire_model_name};
use crate::error::TransportError;
use crate::json_repair::parse_tool_call_arguments;
use crate::types::{CompletionRequest, Tool};

/// Input for [`openai_request_body`].
#[derive(Clone, Copy, Debug)]
pub struct OpenAIBodyInput<'a> {
    /// Requested model (routing prefix included).
    pub model: &'a str,
    /// Call parameters.
    pub request: &'a CompletionRequest,
    /// Output budget used when the request leaves `max_tokens` unset.
    pub default_max_tokens: u32,
}

/// Input for [`anthropic_request_body`].
#[derive(Clone, Copy, Debug)]
pub struct AnthropicBodyInput<'a> {
    /// Requested model (routing prefix included).
    pub model: &'a str,
    /// Call parameters.
    pub request: &'a CompletionRequest,
    /// Output budget used when the request leaves `max_tokens` unset.
    pub default_max_tokens: u32,
}

const JSON_INSTRUCTION: &str = "\n\nPlease respond with a valid JSON object.";

const CACHE_CONTROL_PREFIXES: &[&str] = &[
    "anthropic/",
    "claude-",
    "minimax/",
    "minimax-",
    "MiniMax-",
    "zai-glm",
    "glm-",
];

const OPENROUTER_CACHE_CONTROL_PREFIXES: &[&str] = &[
    "openrouter/anthropic/",
    "openrouter/google/gemini-",
    "openrouter/z-ai/glm",
    "openrouter/minimax/",
];

/// Providers that honor `cache_control` on content blocks.
///
/// Parity: `litellm.py::_model_supports_cache_control`.
pub fn model_supports_cache_control(model: &str) -> bool {
    CACHE_CONTROL_PREFIXES
        .iter()
        .any(|prefix| model.starts_with(prefix))
        || OPENROUTER_CACHE_CONTROL_PREFIXES
            .iter()
            .any(|prefix| model.starts_with(prefix))
}

/// Construct the leading system message, using the two-block cache split when
/// a dynamic suffix and a cache-capable provider are present.
///
/// Parity: `litellm.py::_build_system_message`.
pub fn build_system_message(
    system: &str,
    system_dynamic_suffix: Option<&str>,
    model: &str,
) -> Option<Map<String, Value>> {
    let suffix = system_dynamic_suffix.unwrap_or("");
    if system.is_empty() && suffix.is_empty() {
        return None;
    }
    if !suffix.is_empty() && model_supports_cache_control(model) {
        let mut blocks = Vec::with_capacity(2);
        if !system.is_empty() {
            blocks.push(json!({
                "type": "text",
                "text": system,
                "cache_control": {"type": "ephemeral"},
            }));
        }
        blocks.push(json!({"type": "text", "text": suffix}));
        let mut message = Map::new();
        message.insert("role".into(), Value::String("system".into()));
        message.insert("content".into(), Value::Array(blocks));
        return Some(message);
    }

    let combined = if suffix.is_empty() {
        system.to_string()
    } else if system.is_empty() {
        suffix.to_string()
    } else {
        format!("{system}\n\n{suffix}")
    };
    let mut message = Map::new();
    message.insert("role".into(), Value::String("system".into()));
    message.insert("content".into(), Value::String(combined));
    if model_supports_cache_control(model) {
        message.insert("cache_control".into(), json!({"type": "ephemeral"}));
    }
    Some(message)
}

/// Append the JSON-mode instruction to the leading system message, inserting
/// one when absent.
///
/// Parity: `litellm.py::_append_json_instruction`.
pub fn append_json_instruction(messages: &mut Vec<Map<String, Value>>) {
    if let Some(first) = messages.first_mut()
        && first.get("role").and_then(Value::as_str) == Some("system")
    {
        match first.get_mut("content") {
            Some(Value::String(text)) => {
                text.push_str(JSON_INSTRUCTION);
            }
            Some(Value::Array(blocks)) => {
                blocks.push(json!({"type": "text", "text": JSON_INSTRUCTION.trim()}));
            }
            _ => {}
        }
        return;
    }
    let mut message = Map::new();
    message.insert("role".into(), Value::String("system".into()));
    message.insert(
        "content".into(),
        Value::String(JSON_INSTRUCTION.trim().to_string()),
    );
    messages.insert(0, message);
}

/// Index where the rolling cache breakpoint is placed, or `-1`.
///
/// Parity: `litellm.py::_history_cache_breakpoint_index`.
pub fn history_cache_breakpoint_index(messages: &[Map<String, Value>], model: &str) -> i64 {
    if !model_supports_cache_control(model) || messages.is_empty() {
        return -1;
    }
    let anchor = messages.len() - 1;
    if messages[anchor].get("role").and_then(Value::as_str) == Some("system") {
        return -1;
    }
    anchor as i64
}

/// Attach an ephemeral `cache_control` marker to the last message.
///
/// Parity: `litellm.py::_apply_history_cache_breakpoint`.
pub fn apply_history_cache_breakpoint(messages: &mut [Map<String, Value>], model: &str) {
    let anchor = history_cache_breakpoint_index(messages, model);
    if anchor < 0 {
        return;
    }
    messages[anchor as usize].insert("cache_control".into(), json!({"type": "ephemeral"}));
}

fn full_messages(input: &OpenAIBodyInput<'_>) -> Vec<Map<String, Value>> {
    let mut out = Vec::with_capacity(input.request.messages.len() + 1);
    if let Some(system) = build_system_message(
        &input.request.system,
        input.request.system_dynamic_suffix.as_deref(),
        input.model,
    ) {
        out.push(system);
    }
    out.extend(input.request.messages.iter().cloned());
    apply_history_cache_breakpoint(&mut out, input.model);
    if input.request.json_mode {
        append_json_instruction(&mut out);
    }
    out
}

/// Render the OpenAI-compatible chat payload.
///
/// `thinking_blocks` is an Anthropic Messages concept and is dropped here;
/// `extra_body` is merged last and may override generated fields, matching
/// upstream's kwargs forwarding.
///
/// Parity: Go `openAIRequestBody`.
pub fn openai_request_body(input: OpenAIBodyInput<'_>) -> Map<String, Value> {
    let mut messages = full_messages(&input);
    for message in &mut messages {
        message.remove("thinking_blocks");
    }

    let mut body = Map::new();
    body.insert("model".into(), Value::String(wire_model_name(input.model)));
    body.insert(
        "messages".into(),
        Value::Array(messages.into_iter().map(Value::Object).collect()),
    );
    let max_tokens = input
        .request
        .max_tokens
        .filter(|value| *value > 0)
        .unwrap_or(input.default_max_tokens);
    body.insert("max_tokens".into(), Value::from(max_tokens));

    if let Some(temperature) = input.request.temperature {
        body.insert("temperature".into(), Value::from(temperature));
    }
    if let Some(top_p) = input.request.top_p {
        body.insert("top_p".into(), Value::from(top_p));
    }
    if let Some(stop) = &input.request.stop {
        body.insert("stop".into(), stop.clone());
    }
    if let Some(format) = &input.request.response_format {
        body.insert("response_format".into(), format.clone());
    }
    if !input.request.tools.is_empty() {
        let tools = input
            .request
            .tools
            .iter()
            .map(tool_to_openai_format)
            .map(Value::Object)
            .collect();
        body.insert("tools".into(), Value::Array(tools));
        if let Some(choice) = &input.request.tool_choice {
            body.insert("tool_choice".into(), choice.clone());
        }
    }
    for (key, value) in &input.request.extra_body {
        body.insert(key.clone(), value.clone());
    }
    body
}

/// Wrap a tool definition in the OpenAI function schema.
///
/// `required` is carried only when the definition declares it (an explicit
/// empty list is preserved; a missing key stays missing).
///
/// Parity: `litellm.py::_tool_to_openai_format`.
pub fn tool_to_openai_format(tool: &Tool) -> Map<String, Value> {
    let mut parameters = Map::new();
    parameters.insert("type".into(), Value::String("object".into()));
    parameters.insert("properties".into(), Value::Object(Map::new()));
    if let Some(properties) = tool.parameters.get("properties") {
        parameters.insert("properties".into(), properties.clone());
    }
    if let Some(required) = tool.parameters.get("required") {
        parameters.insert("required".into(), required.clone());
    }
    let mut function = Map::new();
    function.insert("name".into(), Value::String(tool.name.clone()));
    function.insert(
        "description".into(),
        Value::String(tool.description.clone()),
    );
    function.insert("parameters".into(), Value::Object(parameters));

    let mut spec = Map::new();
    spec.insert("type".into(), Value::String("function".into()));
    spec.insert("function".into(), Value::Object(function));
    spec
}

/// Render the Anthropic Messages payload.
///
/// Parity: Go `anthropicRequestBody`.
pub fn anthropic_request_body(
    input: AnthropicBodyInput<'_>,
) -> Result<Map<String, Value>, TransportError> {
    let mut raw = input.request.messages.clone();
    if let Some(system) = build_system_message(
        &input.request.system,
        input.request.system_dynamic_suffix.as_deref(),
        input.model,
    ) {
        raw.insert(0, system);
    }
    apply_history_cache_breakpoint(&mut raw, input.model);
    let messages = anthropic_messages(&raw)?;

    let max_tokens = input
        .request
        .max_tokens
        .filter(|value| *value > 0)
        .unwrap_or(input.default_max_tokens);

    let mut body = Map::new();
    body.insert("model".into(), Value::String(wire_model_name(input.model)));
    body.insert("max_tokens".into(), Value::from(max_tokens));
    body.insert(
        "messages".into(),
        Value::Array(messages.into_iter().map(Value::Object).collect()),
    );
    if let Some(system) = anthropic_system(&raw) {
        body.insert("system".into(), system);
    }
    if !input.request.tools.is_empty() {
        body.insert(
            "tools".into(),
            Value::Array(anthropic_tools(&input.request.tools)),
        );
        if let Some(choice) = &input.request.tool_choice
            && let Some(converted) = anthropic_tool_choice(choice)
        {
            body.insert("tool_choice".into(), converted);
        }
    }
    if let Some(temperature) = input.request.temperature {
        body.insert("temperature".into(), Value::from(temperature));
    }
    if let Some(top_p) = input.request.top_p {
        body.insert("top_p".into(), Value::from(top_p));
    }
    if let Some(top_k) = input.request.top_k {
        body.insert("top_k".into(), Value::from(top_k));
    }
    if let Some(metadata) = &input.request.metadata {
        body.insert("metadata".into(), metadata.clone());
    }
    if let Some(thinking) = &input.request.thinking {
        body.insert("thinking".into(), thinking.clone());
    }
    let stop = anthropic_stop_sequences(input.request.stop.as_ref());
    if !stop.is_empty() {
        body.insert("stop_sequences".into(), Value::Array(stop));
    }
    Ok(body)
}

/// Fold `system`/`developer` messages into the top-level Anthropic system
/// field, preserving cache-control breakpoints.
///
/// Parity: Go `anthropicSystem`.
pub fn anthropic_system(raw: &[Map<String, Value>]) -> Option<Value> {
    let mut texts: Vec<String> = Vec::new();
    let mut blocks: Vec<Value> = Vec::new();
    let mut needs_blocks = false;

    for message in raw {
        let role = message.get("role").and_then(Value::as_str).unwrap_or("");
        if role != "system" && role != "developer" {
            continue;
        }
        match message.get("content") {
            Some(Value::String(text)) => {
                if text.trim().is_empty() {
                    continue;
                }
                texts.push(text.clone());
                blocks.push(json!({"type": "text", "text": text}));
            }
            Some(Value::Array(parts)) => {
                for part in parts {
                    if let Some(block) = part.as_object() {
                        blocks.push(Value::Object(block.clone()));
                        needs_blocks = true;
                        if let Some(text) = block.get("text").and_then(Value::as_str) {
                            texts.push(text.to_string());
                        }
                    }
                }
            }
            _ => continue,
        }
        if let Some(cache_control) = message.get("cache_control") {
            if let Some(last) = blocks.last_mut().and_then(Value::as_object_mut) {
                last.insert("cache_control".into(), cache_control.clone());
            }
            needs_blocks = true;
        }
    }

    if blocks.is_empty() {
        return None;
    }
    if needs_blocks {
        Some(Value::Array(blocks))
    } else {
        Some(Value::String(texts.join("\n\n")))
    }
}

/// Convert OpenAI-shaped messages to Anthropic messages, merging adjacent
/// same-role turns.
///
/// Parity: Go `anthropicMessages` / `appendAnthropicMessage`.
pub fn anthropic_messages(
    raw: &[Map<String, Value>],
) -> Result<Vec<Map<String, Value>>, TransportError> {
    let mut out: Vec<Map<String, Value>> = Vec::with_capacity(raw.len());
    for message in raw {
        let role = message.get("role").and_then(Value::as_str).unwrap_or("");
        match role {
            "system" | "developer" => continue,
            "assistant" => {
                let mut blocks = anthropic_assistant_blocks(message)?;
                apply_anthropic_cache_control(&mut blocks, message);
                if blocks.is_empty() {
                    continue;
                }
                append_anthropic_message(&mut out, "assistant", blocks);
            }
            "tool" => {
                let call_id = message
                    .get("tool_call_id")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if call_id.is_empty() {
                    continue;
                }
                let content = anthropic_tool_result_content(message.get("content"));
                let block = json!({
                    "type": "tool_result",
                    "tool_use_id": call_id,
                    "content": content,
                });
                let mut blocks = vec![block];
                apply_anthropic_cache_control(&mut blocks, message);
                append_anthropic_message(&mut out, "user", blocks);
            }
            _ => {
                let mut blocks = anthropic_user_blocks(message.get("content"));
                apply_anthropic_cache_control(&mut blocks, message);
                if blocks.is_empty() {
                    continue;
                }
                append_anthropic_message(&mut out, "user", blocks);
            }
        }
    }
    Ok(out)
}

fn append_anthropic_message(out: &mut Vec<Map<String, Value>>, role: &str, blocks: Vec<Value>) {
    if let Some(previous) = out.last_mut()
        && previous.get("role").and_then(Value::as_str) == Some(role)
        && let Some(Value::Array(existing)) = previous.get_mut("content")
    {
        existing.extend(blocks);
        return;
    }
    let mut message = Map::new();
    message.insert("role".into(), Value::String(role.to_string()));
    message.insert("content".into(), Value::Array(blocks));
    out.push(message);
}

fn apply_anthropic_cache_control(blocks: &mut [Value], message: &Map<String, Value>) {
    let Some(cache_control) = message.get("cache_control") else {
        return;
    };
    if let Some(last) = blocks.last_mut().and_then(Value::as_object_mut) {
        last.insert("cache_control".into(), cache_control.clone());
    }
}

fn anthropic_assistant_blocks(message: &Map<String, Value>) -> Result<Vec<Value>, TransportError> {
    let mut blocks = Vec::new();
    if let Some(Value::Array(thinking)) = message.get("thinking_blocks") {
        for block in thinking {
            if let Some(object) = block.as_object() {
                blocks.push(Value::Object(object.clone()));
            }
        }
    }
    blocks.extend(anthropic_text_blocks(message.get("content")));

    if let Some(Value::Array(tool_calls)) = message.get("tool_calls") {
        for call in tool_calls {
            let Some(call_object) = call.as_object() else {
                continue;
            };
            let Some(function) = call_object.get("function").and_then(Value::as_object) else {
                continue;
            };
            let name = function.get("name").and_then(Value::as_str).unwrap_or("");
            if name.is_empty() {
                continue;
            }
            let raw_arguments = raw_arguments_string(function.get("arguments"));
            let input = parse_tool_call_arguments(&raw_arguments, name).map_err(|error| {
                TransportError::InvalidRequest(format!(
                    "llm: anthropic tool call {name:?} has invalid arguments: {error}"
                ))
            })?;
            blocks.push(json!({
                "type": "tool_use",
                "id": call_object.get("id").cloned().unwrap_or(Value::String(String::new())),
                "name": name,
                "input": Value::Object(input),
            }));
        }
    }
    Ok(blocks)
}

fn anthropic_text_blocks(content: Option<&Value>) -> Vec<Value> {
    match content {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::String(text)) => {
            if text.trim().is_empty() {
                Vec::new()
            } else {
                vec![json!({"type": "text", "text": text})]
            }
        }
        Some(Value::Array(parts)) => {
            let mut blocks = Vec::new();
            for part in parts {
                let Some(object) = part.as_object() else {
                    continue;
                };
                let kind = object.get("type").and_then(Value::as_str).unwrap_or("");
                if kind == "text"
                    && object
                        .get("text")
                        .and_then(Value::as_str)
                        .is_some_and(|text| text.trim().is_empty())
                {
                    continue;
                }
                blocks.push(Value::Object(object.clone()));
            }
            blocks
        }
        Some(other) => vec![json!({"type": "text", "text": other.to_string()})],
    }
}

fn anthropic_user_blocks(content: Option<&Value>) -> Vec<Value> {
    match content {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::String(text)) => {
            if text.trim().is_empty() {
                Vec::new()
            } else {
                vec![json!({"type": "text", "text": text})]
            }
        }
        Some(Value::Array(parts)) => {
            let mut blocks = Vec::new();
            for part in parts {
                let Some(object) = part.as_object() else {
                    continue;
                };
                match object.get("type").and_then(Value::as_str).unwrap_or("") {
                    "text" => {
                        if object
                            .get("text")
                            .and_then(Value::as_str)
                            .is_some_and(|text| text.trim().is_empty())
                        {
                            continue;
                        }
                        blocks.push(Value::Object(object.clone()));
                    }
                    "image_url" => {
                        if let Some(image) = anthropic_image_block(object) {
                            blocks.push(image);
                        }
                    }
                    "file" => {
                        if let Some(document) = anthropic_document_block(object) {
                            blocks.push(document);
                        }
                    }
                    _ => blocks.push(Value::Object(object.clone())),
                }
            }
            blocks
        }
        Some(other) => vec![json!({"type": "text", "text": other.to_string()})],
    }
}

fn anthropic_image_block(block: &Map<String, Value>) -> Option<Value> {
    let url = match block.get("image_url") {
        Some(Value::String(url)) => url.clone(),
        Some(Value::Object(object)) => object.get("url").and_then(Value::as_str)?.to_string(),
        _ => return None,
    };
    if url.is_empty() {
        return None;
    }
    let mut converted = Map::new();
    converted.insert("type".into(), Value::String("image".into()));
    if let Some(rest) = url.strip_prefix("data:") {
        let (media_type, data) = parse_data_url(rest)?;
        converted.insert(
            "source".into(),
            json!({"type": "base64", "media_type": media_type, "data": data}),
        );
    } else {
        converted.insert("source".into(), json!({"type": "url", "url": url}));
    }
    if let Some(cache_control) = block.get("cache_control") {
        converted.insert("cache_control".into(), cache_control.clone());
    }
    Some(Value::Object(converted))
}

/// Map the OpenAI/LiteLLM `file` content part to an Anthropic `document`
/// block. Only base64 PDFs are accepted (an `image_url` carrying a PDF is
/// rejected by the Messages API).
///
/// Parity: Go `anthropicDocumentBlock`.
pub fn anthropic_document_block(block: &Map<String, Value>) -> Option<Value> {
    let file = block.get("file")?.as_object()?;
    let file_data = file.get("file_data")?.as_str()?;
    let rest = file_data.strip_prefix("data:")?;
    let (media_type, data) = parse_data_url(rest)?;
    if media_type != "application/pdf" {
        return None;
    }
    Some(json!({
        "type": "document",
        "source": {"type": "base64", "media_type": media_type, "data": data},
    }))
}

fn parse_data_url(rest: &str) -> Option<(String, String)> {
    let (header, payload) = rest.split_once(',')?;
    if !header.contains("base64") {
        return None;
    }
    let media_type = header.trim_end_matches(";base64");
    if media_type.is_empty() {
        return None;
    }
    Some((media_type.to_string(), payload.to_string()))
}

fn anthropic_tool_result_content(content: Option<&Value>) -> Value {
    match content {
        None | Some(Value::Null) => Value::String(String::new()),
        Some(Value::String(text)) => Value::String(text.clone()),
        Some(Value::Array(parts)) => {
            let blocks = anthropic_user_blocks(Some(&Value::Array(parts.clone())));
            if blocks.is_empty() {
                Value::String(String::new())
            } else {
                Value::Array(blocks)
            }
        }
        Some(other) => Value::String(other.to_string()),
    }
}

/// Map OpenAI function specs to Anthropic tool definitions.
///
/// Parity: Go `anthropicTools`.
pub fn anthropic_tools(tools: &[Tool]) -> Vec<Value> {
    let mut out = Vec::with_capacity(tools.len());
    for tool in tools {
        let parameters = if tool.parameters.is_empty() {
            json!({"type": "object", "properties": {}})
        } else {
            Value::Object(tool.parameters.clone())
        };
        let mut converted = Map::new();
        converted.insert("name".into(), Value::String(tool.name.clone()));
        converted.insert("input_schema".into(), parameters);
        if !tool.description.is_empty() {
            converted.insert(
                "description".into(),
                Value::String(tool.description.clone()),
            );
        }
        out.push(Value::Object(converted));
    }
    out
}

/// Map an OpenAI `tool_choice` value to the Anthropic shape.
///
/// Parity: Go `anthropicToolChoice`.
pub fn anthropic_tool_choice(raw: &Value) -> Option<Value> {
    match raw {
        Value::String(value) => match value.as_str() {
            "auto" => Some(json!({"type": "auto"})),
            "required" | "any" => Some(json!({"type": "any"})),
            "none" => Some(json!({"type": "none"})),
            _ => None,
        },
        Value::Object(object) => {
            if let Some(name) = object
                .get("function")
                .and_then(Value::as_object)
                .and_then(|function| function.get("name"))
                .and_then(Value::as_str)
                && !name.is_empty()
            {
                return Some(json!({"type": "tool", "name": name}));
            }
            if let Some(name) = object.get("name").and_then(Value::as_str)
                && !name.is_empty()
            {
                return Some(json!({"type": "tool", "name": name}));
            }
            match object.get("type").and_then(Value::as_str) {
                Some(kind @ ("auto" | "any" | "none")) => Some(json!({"type": kind})),
                _ => None,
            }
        }
        _ => None,
    }
}

fn anthropic_stop_sequences(value: Option<&Value>) -> Vec<Value> {
    match value {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::String(text)) => {
            if text.is_empty() {
                Vec::new()
            } else {
                vec![Value::String(text.clone())]
            }
        }
        Some(Value::Array(items)) => items
            .iter()
            .filter(|item| item.as_str().is_some_and(|text| !text.is_empty()))
            .cloned()
            .collect(),
        _ => Vec::new(),
    }
}

fn raw_arguments_string(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(text)) => text.clone(),
        Some(other) => other.to_string(),
    }
}

/// Build OpenAI-compatible request headers.
///
/// Extra headers win over the generated `Authorization`.
pub fn openai_request_headers(
    api_key: &str,
    extra_headers: &BTreeMap<String, String>,
) -> BTreeMap<String, String> {
    let mut headers = extra_headers.clone();
    if !api_key.is_empty() && !has_header(&headers, "Authorization") {
        headers.insert("Authorization".into(), format!("Bearer {api_key}"));
    }
    headers
}

/// Build Anthropic request headers.
///
/// An Anthropic-compatible proxy or a Claude Code OAuth key uses
/// `Authorization: Bearer`; otherwise the key travels in `x-api-key`.
///
/// Parity: Go `anthropicRequestHeaders`, `litellm.py::_api_base_needs_bearer_auth`.
pub fn anthropic_request_headers(
    api_base: &str,
    api_key: &str,
    hive_proxy_auth: bool,
    extra_headers: &BTreeMap<String, String>,
) -> BTreeMap<String, String> {
    let mut headers = extra_headers.clone();
    headers.insert("anthropic-version".into(), ANTHROPIC_VERSION.to_string());
    if api_key.is_empty() {
        return headers;
    }
    let oauth = api_key.starts_with("sk-ant-oat");
    let bearer = oauth || hive_proxy_auth || api_base_needs_bearer_auth(api_base);
    if bearer {
        if !has_header(&headers, "Authorization") {
            headers.insert("Authorization".into(), format!("Bearer {api_key}"));
        }
    } else if !has_header(&headers, "x-api-key") {
        headers.insert("x-api-key".into(), api_key.to_string());
    }
    headers
}

fn has_header(headers: &BTreeMap<String, String>, name: &str) -> bool {
    headers.keys().any(|key| key.eq_ignore_ascii_case(name))
}

/// True when the key is a Claude Code OAuth token.
pub fn is_claude_code_oauth_key(api_key: &str) -> bool {
    api_key.starts_with("sk-ant-oat")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn message(value: Value) -> Map<String, Value> {
        value.as_object().cloned().unwrap_or_default()
    }

    fn tool(name: &str, description: &str, parameters: Value) -> Tool {
        let mut tool = Tool::new(name, description);
        tool.parameters = parameters.as_object().cloned().unwrap_or_default();
        tool
    }

    #[test]
    fn system_message_splits_for_cache_capable_model() {
        let msg = build_system_message("static", Some("dynamic"), "claude-opus").unwrap();
        assert_eq!(
            Value::Object(msg),
            json!({
                "role": "system",
                "content": [
                    {"type": "text", "text": "static", "cache_control": {"type": "ephemeral"}},
                    {"type": "text", "text": "dynamic"}
                ]
            })
        );
    }

    #[test]
    fn system_message_merges_for_openai_model() {
        let msg = build_system_message("static", Some("dynamic"), "gpt-5.5").unwrap();
        assert_eq!(msg.get("content"), Some(&json!("static\n\ndynamic")));
        assert!(msg.get("cache_control").is_none());
    }

    #[test]
    fn json_instruction_appends_to_string_and_list_content() {
        let mut string_messages = vec![message(json!({"role": "system", "content": "sys"}))];
        append_json_instruction(&mut string_messages);
        assert_eq!(
            string_messages[0].get("content"),
            Some(&json!("sys\n\nPlease respond with a valid JSON object."))
        );

        let mut list_messages = vec![message(json!({
            "role": "system",
            "content": [{"type": "text", "text": "sys"}]
        }))];
        append_json_instruction(&mut list_messages);
        let content = list_messages[0]["content"].as_array().unwrap();
        assert_eq!(content.len(), 2);
        assert_eq!(
            content[1]["text"],
            "Please respond with a valid JSON object."
        );
    }

    #[test]
    fn history_cache_breakpoint_skips_system_and_unknown_models() {
        let mut messages = vec![
            message(json!({"role": "user", "content": "hi"})),
            message(json!({"role": "assistant", "content": "yo"})),
        ];
        apply_history_cache_breakpoint(&mut messages, "claude-opus");
        assert_eq!(
            messages[1].get("cache_control"),
            Some(&json!({"type": "ephemeral"}))
        );
        assert!(messages[0].get("cache_control").is_none());

        let mut openai_messages = vec![message(json!({"role": "user", "content": "hi"}))];
        apply_history_cache_breakpoint(&mut openai_messages, "gpt-5.5");
        assert!(openai_messages[0].get("cache_control").is_none());
    }

    #[test]
    fn openai_body_strips_thinking_and_merges_extra_body() {
        let mut request = CompletionRequest {
            messages: vec![message(json!({
                "role": "assistant",
                "content": "hi",
                "thinking_blocks": [{"type": "thinking", "thinking": "x"}],
            }))],
            max_tokens: Some(16),
            ..CompletionRequest::default()
        };
        request.extra_body.insert("top_k".into(), json!(7));
        let body = openai_request_body(OpenAIBodyInput {
            model: "openai/gpt-5.5",
            request: &request,
            default_max_tokens: 8192,
        });
        assert_eq!(body.get("model"), Some(&json!("gpt-5.5")));
        assert_eq!(body.get("max_tokens"), Some(&json!(16)));
        assert_eq!(body.get("top_k"), Some(&json!(7)));
        let messages = body["messages"].as_array().unwrap();
        assert!(messages[0].get("thinking_blocks").is_none());
    }

    #[test]
    fn openai_body_keeps_cache_control_for_cache_capable_models() {
        let request = CompletionRequest {
            messages: vec![
                message(json!({"role": "user", "content": "one"})),
                message(json!({"role": "assistant", "content": "two"})),
            ],
            ..CompletionRequest::default()
        };
        let body = openai_request_body(OpenAIBodyInput {
            model: "openrouter/anthropic/claude-opus",
            request: &request,
            default_max_tokens: 10,
        });
        let messages = body["messages"].as_array().unwrap();
        assert_eq!(messages[1]["cache_control"], json!({"type": "ephemeral"}));
    }

    #[test]
    fn openai_tool_conversion_preserves_required_presence() {
        let with_required = tool(
            "t",
            "d",
            json!({"type": "object", "properties": {}, "required": []}),
        );
        let spec = tool_to_openai_format(&with_required);
        assert!(spec["function"]["parameters"].get("required").is_some());

        let without_required = tool("t", "d", json!({"type": "object"}));
        let spec = tool_to_openai_format(&without_required);
        assert!(spec["function"]["parameters"].get("required").is_none());
        assert_eq!(spec["function"]["parameters"]["properties"], json!({}));
    }

    #[test]
    fn anthropic_body_folds_system_and_converts_tools() {
        let request = CompletionRequest {
            messages: vec![
                message(json!({"role": "system", "content": "sys"})),
                message(json!({"role": "user", "content": "hi"})),
                message(json!({
                    "role": "assistant",
                    "content": "calling",
                    "tool_calls": [{
                        "id": "call_1",
                        "type": "function",
                        "function": {"name": "read", "arguments": "{\"path\":\"a\"}"}
                    }]
                })),
                message(json!({
                    "role": "tool",
                    "tool_call_id": "call_1",
                    "content": "done"
                })),
            ],
            tools: vec![tool("read", "Read a file", json!({"type": "object"}))],
            tool_choice: Some(json!("required")),
            stop: Some(json!(["END"])),
            ..CompletionRequest::default()
        };
        let body = anthropic_request_body(AnthropicBodyInput {
            model: "claude-opus",
            request: &request,
            default_max_tokens: 8192,
        })
        .unwrap();

        assert_eq!(body.get("system"), Some(&json!("sys")));
        assert_eq!(body.get("max_tokens"), Some(&json!(8192)));
        let messages = body["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 3);
        assert_eq!(messages[0]["role"], "user");
        assert_eq!(messages[1]["role"], "assistant");
        assert_eq!(messages[1]["content"][1]["type"], "tool_use");
        assert_eq!(messages[1]["content"][1]["input"], json!({"path": "a"}));
        assert_eq!(messages[2]["role"], "user");
        assert_eq!(messages[2]["content"][0]["type"], "tool_result");
        assert_eq!(body["tools"][0]["input_schema"], json!({"type": "object"}));
        assert_eq!(body["tool_choice"], json!({"type": "any"}));
        assert_eq!(body["stop_sequences"], json!(["END"]));
        assert_eq!(
            messages[2]["content"][0]["cache_control"],
            json!({"type": "ephemeral"})
        );
    }

    #[test]
    fn anthropic_body_includes_separate_system_prompt() {
        let request = CompletionRequest {
            messages: vec![message(json!({"role": "user", "content": "hi"}))],
            system: "static".to_string(),
            system_dynamic_suffix: Some("dynamic".to_string()),
            ..CompletionRequest::default()
        };
        let body = anthropic_request_body(AnthropicBodyInput {
            model: "claude-opus",
            request: &request,
            default_max_tokens: 10,
        })
        .unwrap();
        assert_eq!(
            body["system"],
            json!([
                {"type": "text", "text": "static", "cache_control": {"type": "ephemeral"}},
                {"type": "text", "text": "dynamic"}
            ])
        );
        assert_eq!(body["messages"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn anthropic_merges_adjacent_same_role_turns() {
        let request = CompletionRequest {
            messages: vec![
                message(json!({"role": "user", "content": "one"})),
                message(json!({"role": "user", "content": "two"})),
            ],
            ..CompletionRequest::default()
        };
        let body = anthropic_request_body(AnthropicBodyInput {
            model: "claude-opus",
            request: &request,
            default_max_tokens: 10,
        })
        .unwrap();
        let messages = body["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0]["content"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn anthropic_converts_data_url_image_and_pdf_document() {
        let request = CompletionRequest {
            messages: vec![message(json!({
                "role": "user",
                "content": [
                    {"type": "text", "text": "look"},
                    {"type": "image_url", "image_url": {"url": "data:image/png;base64,AAAA"}},
                    {"type": "file", "file": {"file_data": "data:application/pdf;base64,BBBB"}}
                ]
            }))],
            ..CompletionRequest::default()
        };
        let body = anthropic_request_body(AnthropicBodyInput {
            model: "claude-opus",
            request: &request,
            default_max_tokens: 10,
        })
        .unwrap();
        let blocks = body["messages"][0]["content"].as_array().unwrap();
        assert_eq!(
            blocks[1],
            json!({
                "type": "image",
                "source": {"type": "base64", "media_type": "image/png", "data": "AAAA"}
            })
        );
        assert_eq!(
            blocks[2],
            json!({
                "type": "document",
                "source": {"type": "base64", "media_type": "application/pdf", "data": "BBBB"},
                "cache_control": {"type": "ephemeral"}
            })
        );
    }

    #[test]
    fn anthropic_headers_choose_bearer_or_api_key() {
        let mut extra = BTreeMap::new();
        extra.insert("X-Custom".into(), "1".into());

        let direct =
            anthropic_request_headers("https://api.anthropic.com", "sk-ant-api", false, &extra);
        assert_eq!(
            direct.get("x-api-key").map(String::as_str),
            Some("sk-ant-api")
        );
        assert_eq!(
            direct.get("anthropic-version").map(String::as_str),
            Some(ANTHROPIC_VERSION)
        );
        assert!(!direct.contains_key("Authorization"));

        let proxy =
            anthropic_request_headers("https://llm.open-hive.com", "sk-ant-api", false, &extra);
        assert_eq!(
            proxy.get("Authorization").map(String::as_str),
            Some("Bearer sk-ant-api")
        );
        assert!(!proxy.contains_key("x-api-key"));

        let oauth =
            anthropic_request_headers("https://api.anthropic.com", "sk-ant-oat01", false, &extra);
        assert_eq!(
            oauth.get("Authorization").map(String::as_str),
            Some("Bearer sk-ant-oat01")
        );
    }

    #[test]
    fn openai_headers_respect_extra_authorization() {
        let mut extra = BTreeMap::new();
        extra.insert("authorization".into(), "Bearer custom".into());
        let headers = openai_request_headers("sk-real", &extra);
        assert_eq!(
            headers.get("authorization").map(String::as_str),
            Some("Bearer custom")
        );
        assert!(!headers.keys().any(|key| key == "Authorization"));
    }
}
