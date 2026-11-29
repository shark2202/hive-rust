//! Non-streaming response parsing for both wire protocols.
//!
//! Trace: RT-03/RT-04. Parity: Go `internal/llm/transport.go`
//! (`openAICompletionPayload`, `anthropicMessagePayload`,
//! `anthropicFinishReason`) and `litellm.py::LiteLLMProvider.complete`.

use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::error::TransportError;
use crate::types::{Completion, ToolCall, Usage};

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
struct OpenAIUsage {
    prompt_tokens: u32,
    completion_tokens: u32,
    cache_read_input_tokens: u32,
    cache_creation_input_tokens: u32,
    cost: f64,
    credits: Option<f64>,
    prompt_tokens_details: Option<OpenAIPromptTokensDetails>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
struct OpenAIPromptTokensDetails {
    cached_tokens: u32,
    cache_write_tokens: u32,
    cache_creation_tokens: u32,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
struct OpenAIFunction {
    name: String,
    arguments: Value,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
struct OpenAIToolCall {
    id: String,
    function: OpenAIFunction,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
struct OpenAIMessage {
    content: Value,
    tool_calls: Vec<OpenAIToolCall>,
    function_call: Option<OpenAIFunction>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
struct OpenAIChoice {
    finish_reason: String,
    message: OpenAIMessage,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
struct OpenAICompletion {
    model: String,
    choices: Vec<OpenAIChoice>,
    usage: Option<OpenAIUsage>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
struct AnthropicContentBlock {
    #[serde(rename = "type")]
    kind: String,
    text: String,
    id: String,
    name: String,
    input: Value,
    thinking: String,
    signature: String,
    data: String,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
struct AnthropicUsage {
    input_tokens: u32,
    output_tokens: u32,
    cache_read_input_tokens: u32,
    cache_creation_input_tokens: u32,
    credits: Option<f64>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
struct AnthropicMessage {
    model: String,
    content: Vec<AnthropicContentBlock>,
    stop_reason: String,
    usage: Option<AnthropicUsage>,
}

/// Parse an OpenAI-compatible chat-completions response body.
///
/// Parity: Go `openAICompletionPayload.toCompletionResponse`.
pub fn parse_openai_response(
    payload: &Value,
    requested_model: &str,
) -> Result<Completion, TransportError> {
    let parsed: OpenAICompletion =
        serde_json::from_value(payload.clone()).map_err(|error| TransportError::Decode {
            label: "openai".to_string(),
            detail: error.to_string(),
        })?;
    Ok(openai_completion(&parsed, requested_model))
}

fn openai_completion(payload: &OpenAICompletion, requested_model: &str) -> Completion {
    let mut completion = Completion {
        model: payload.model.clone(),
        ..Completion::default()
    };
    if completion.model.is_empty() {
        completion.model = requested_model.to_string();
    }
    if let Some(choice) = payload.choices.first() {
        completion.content = decode_message_content(&choice.message.content);
        completion.stop_reason = choice.finish_reason.clone();
        completion.tool_calls = openai_tool_calls(&choice.message.tool_calls);
        if completion.tool_calls.is_empty()
            && let Some(function_call) = &choice.message.function_call
        {
            completion.tool_calls = vec![ToolCall {
                id: "call_0".to_string(),
                name: function_call.name.clone(),
                arguments: raw_arguments_string(&function_call.arguments),
            }];
        }
    }
    if let Some(usage) = &payload.usage {
        completion.usage = openai_usage(usage);
    }
    completion
}

fn openai_usage(usage: &OpenAIUsage) -> Usage {
    let mut cached = usage.cache_read_input_tokens;
    let mut cache_creation = usage.cache_creation_input_tokens;
    if let Some(details) = &usage.prompt_tokens_details {
        if details.cached_tokens > 0 {
            cached = details.cached_tokens;
        }
        let detail_write = if details.cache_write_tokens > 0 {
            details.cache_write_tokens
        } else {
            details.cache_creation_tokens
        };
        if detail_write > 0 {
            cache_creation = detail_write;
        }
    }
    Usage {
        input_tokens: usage.prompt_tokens,
        output_tokens: usage.completion_tokens,
        cached_tokens: cached,
        cache_creation_tokens: cache_creation,
        cost_usd: usage.cost.max(0.0),
        credits: usage.credits,
    }
}

/// Accept the string form and the content-parts array some OpenAI-compatible
/// providers return.
///
/// Parity: Go `decodeMessageContent`.
pub fn decode_message_content(raw: &Value) -> String {
    match raw {
        Value::String(text) => text.clone(),
        Value::Array(parts) => {
            let mut out = String::new();
            for part in parts {
                let Some(object) = part.as_object() else {
                    continue;
                };
                if let Some(text) = object.get("text").and_then(Value::as_str) {
                    out.push_str(text);
                } else if let Some(refusal) = object.get("refusal").and_then(Value::as_str) {
                    out.push_str(refusal);
                }
            }
            out
        }
        _ => String::new(),
    }
}

fn openai_tool_calls(calls: &[OpenAIToolCall]) -> Vec<ToolCall> {
    calls
        .iter()
        .map(|call| ToolCall {
            id: call.id.clone(),
            name: call.function.name.clone(),
            arguments: raw_arguments_string(&call.function.arguments),
        })
        .collect()
}

/// Render JSON tool arguments as the string form the wire carries, tolerating
/// providers that send an object.
///
/// Parity: Go `rawArgumentsString`.
pub fn raw_arguments_string(raw: &Value) -> String {
    match raw {
        Value::Null => String::new(),
        Value::String(text) => text.clone(),
        other => serde_json::to_string(other).unwrap_or_default(),
    }
}

/// Parse an Anthropic Messages response body.
///
/// Parity: Go `anthropicMessagePayload.toCompletionResponse`.
pub fn parse_anthropic_response(
    payload: &Value,
    requested_model: &str,
) -> Result<Completion, TransportError> {
    let parsed: AnthropicMessage =
        serde_json::from_value(payload.clone()).map_err(|error| TransportError::Decode {
            label: "anthropic".to_string(),
            detail: error.to_string(),
        })?;
    Ok(anthropic_completion(&parsed, requested_model))
}

fn anthropic_completion(payload: &AnthropicMessage, requested_model: &str) -> Completion {
    let mut completion = Completion {
        model: payload.model.clone(),
        stop_reason: anthropic_finish_reason(&payload.stop_reason),
        ..Completion::default()
    };
    if completion.model.is_empty() {
        completion.model = requested_model.to_string();
    }
    let mut text = String::new();
    for block in &payload.content {
        match block.kind.as_str() {
            "text" => text.push_str(&block.text),
            "tool_use" => {
                let arguments = match &block.input {
                    Value::Null => "{}".to_string(),
                    other => serde_json::to_string(other).unwrap_or_else(|_| "{}".to_string()),
                };
                completion.tool_calls.push(ToolCall {
                    id: block.id.clone(),
                    name: block.name.clone(),
                    arguments,
                });
            }
            "thinking" => {
                if !block.signature.is_empty() {
                    completion.thinking_blocks.push(json!({
                        "type": "thinking",
                        "thinking": block.thinking,
                        "signature": block.signature,
                    }));
                }
            }
            "redacted_thinking" => {
                completion
                    .thinking_blocks
                    .push(json!({"type": "redacted_thinking", "data": block.data}));
            }
            _ => {}
        }
    }
    completion.content = text;
    if let Some(usage) = &payload.usage {
        completion.usage = anthropic_usage(usage);
    }
    completion
}

/// Map Anthropic stop reasons to the OpenAI vocabulary the runtime expects.
///
/// Parity: `litellm.litellm_core_utils.core_helpers.map_finish_reason`.
pub fn anthropic_finish_reason(stop_reason: &str) -> String {
    match stop_reason {
        "" => "",
        "end_turn" | "stop_sequence" => "stop",
        "max_tokens" | "compaction" => "length",
        "tool_use" => "tool_calls",
        "refusal" => "content_filter",
        _ => "stop",
    }
    .to_string()
}

fn anthropic_usage(usage: &AnthropicUsage) -> Usage {
    Usage {
        // Anthropic reports cache tokens separately; fold them into the
        // prompt total so cost accounting sees the full prompt.
        input_tokens: usage.input_tokens
            + usage.cache_read_input_tokens
            + usage.cache_creation_input_tokens,
        output_tokens: usage.output_tokens,
        cached_tokens: usage.cache_read_input_tokens,
        cache_creation_tokens: usage.cache_creation_input_tokens,
        cost_usd: 0.0,
        credits: usage.credits,
    }
}

/// Convert a raw usage object into a [`Usage`], used by stream parsers.
pub(crate) fn openai_usage_value(value: &Value) -> Option<Usage> {
    let usage: OpenAIUsage = serde_json::from_value(value.clone()).ok()?;
    Some(openai_usage(&usage))
}

/// Extract the upstream error message from a non-2xx body.
///
/// Handles the Anthropic/OpenAI `error.message` envelope and `message`/`detail`
/// top-level fields. Falls back to the trimmed raw body.
///
/// Parity: Go `extractErrorMessage`.
pub fn extract_error_message(body: &str) -> String {
    if let Ok(value) = serde_json::from_str::<Value>(body) {
        if let Some(message) = value
            .get("error")
            .and_then(|error| error.get("message"))
            .and_then(Value::as_str)
        {
            return message.trim().to_string();
        }
        if let Some(message) = value.get("message").and_then(Value::as_str) {
            return message.trim().to_string();
        }
        if let Some(detail) = value.get("detail").and_then(Value::as_str) {
            return detail.trim().to_string();
        }
    }
    let trimmed = body.trim();
    let capped: String = trimmed.chars().take(400).collect();
    capped
}

/// Render an OpenAI-shaped message for a non-streaming fallback body.
pub fn message_to_value(message: &Map<String, Value>) -> Value {
    Value::Object(message.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn openai_text_and_usage() {
        let payload = json!({
            "model": "gpt-5.5-2026",
            "choices": [{
                "finish_reason": "stop",
                "message": {"role": "assistant", "content": "hello"}
            }],
            "usage": {
                "prompt_tokens": 12,
                "completion_tokens": 3,
                "cache_read_input_tokens": 4,
                "cache_creation_input_tokens": 2,
                "cost": 0.001,
                "credits": 1.5,
                "prompt_tokens_details": {
                    "cached_tokens": 5,
                    "cache_write_tokens": 1
                }
            }
        });
        let completion = parse_openai_response(&payload, "gpt-5.5").unwrap();
        assert_eq!(completion.content, "hello");
        assert_eq!(completion.model, "gpt-5.5-2026");
        assert_eq!(completion.stop_reason, "stop");
        assert_eq!(completion.usage.input_tokens, 12);
        assert_eq!(completion.usage.output_tokens, 3);
        assert_eq!(completion.usage.cached_tokens, 5);
        assert_eq!(completion.usage.cache_creation_tokens, 1);
        assert_eq!(completion.usage.cost_usd, 0.001);
        assert_eq!(completion.usage.credits, Some(1.5));
    }

    #[test]
    fn openai_content_parts_and_tool_calls() {
        let payload = json!({
            "choices": [{
                "finish_reason": "tool_calls",
                "message": {
                    "content": [{"type": "text", "text": "a"}, {"type": "text", "text": "b"}],
                    "tool_calls": [{
                        "id": "call_1",
                        "type": "function",
                        "function": {"name": "read", "arguments": {"path": "x"}}
                    }]
                }
            }]
        });
        let completion = parse_openai_response(&payload, "fallback").unwrap();
        assert_eq!(completion.content, "ab");
        assert_eq!(completion.model, "fallback");
        assert_eq!(completion.tool_calls.len(), 1);
        assert_eq!(completion.tool_calls[0].id, "call_1");
        assert_eq!(completion.tool_calls[0].arguments, "{\"path\":\"x\"}");
    }

    #[test]
    fn openai_function_call_gets_synthetic_id() {
        let payload = json!({
            "choices": [{
                "message": {
                    "content": null,
                    "function_call": {"name": "read", "arguments": "{\"path\":\"x\"}"}
                }
            }]
        });
        let completion = parse_openai_response(&payload, "m").unwrap();
        assert_eq!(completion.tool_calls[0].id, "call_0");
        assert_eq!(completion.tool_calls[0].name, "read");
    }

    #[test]
    fn anthropic_text_tools_and_thinking() {
        let payload = json!({
            "model": "claude-opus",
            "stop_reason": "tool_use",
            "content": [
                {"type": "thinking", "thinking": "why", "signature": "sig"},
                {"type": "thinking", "thinking": "unsigned", "signature": ""},
                {"type": "text", "text": "calling"},
                {"type": "tool_use", "id": "toolu_1", "name": "read", "input": {"path": "x"}},
                {"type": "redacted_thinking", "data": "opaque"}
            ],
            "usage": {
                "input_tokens": 7,
                "output_tokens": 2,
                "cache_read_input_tokens": 3,
                "cache_creation_input_tokens": 1,
                "credits": 2.0
            }
        });
        let completion = parse_anthropic_response(&payload, "fallback").unwrap();
        assert_eq!(completion.content, "calling");
        assert_eq!(completion.stop_reason, "tool_calls");
        assert_eq!(completion.usage.input_tokens, 11);
        assert_eq!(completion.usage.cached_tokens, 3);
        assert_eq!(completion.usage.credits, Some(2.0));
        assert_eq!(completion.tool_calls.len(), 1);
        assert_eq!(completion.tool_calls[0].arguments, "{\"path\":\"x\"}");
        assert_eq!(completion.thinking_blocks.len(), 2);
        assert_eq!(completion.thinking_blocks[0]["signature"], "sig");
        assert_eq!(completion.thinking_blocks[1]["type"], "redacted_thinking");
    }

    #[test]
    fn anthropic_finish_reason_vocabulary() {
        assert_eq!(anthropic_finish_reason("end_turn"), "stop");
        assert_eq!(anthropic_finish_reason("max_tokens"), "length");
        assert_eq!(anthropic_finish_reason("tool_use"), "tool_calls");
        assert_eq!(anthropic_finish_reason("refusal"), "content_filter");
        assert_eq!(anthropic_finish_reason("weird"), "stop");
        assert_eq!(anthropic_finish_reason(""), "");
    }

    #[test]
    fn error_message_envelope_extraction() {
        assert_eq!(
            extract_error_message(r#"{"error":{"message":"bad key"}}"#),
            "bad key"
        );
        assert_eq!(extract_error_message(r#"{"detail":"nope"}"#), "nope");
        assert_eq!(extract_error_message("plain text"), "plain text");
    }
}
