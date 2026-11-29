//! Server-sent-event decoding and streaming response assembly for both wire
//! protocols.
//!
//! Trace: RT-03/RT-04. Parity: Go `internal/llm/stream_openai.go`,
//! `stream_anthropic.go`, `stream_events.go`, `text_tool_calls.go` and
//! `litellm.py::LiteLLMProvider.stream`.

use std::collections::BTreeMap;

use serde::Deserialize;
use serde_json::{Value, json};

use crate::cost::{PricingTable, extract_cost};
use crate::error::TransportError;
use crate::json_repair::{extract_text_tool_calls, parse_tool_call_arguments};
use crate::response::{anthropic_finish_reason, decode_message_content, openai_usage_value};
use crate::types::{Completion, StreamEvent, ToolCall, Usage};

/// One SSE frame (the joined `data:` payload between blank lines).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SseFrame {
    /// Frame data, multi-line `data:` fields joined with `\n`.
    pub data: String,
}

/// Incremental SSE line decoder.
///
/// Only `data:` fields are meaningful for both wire protocols; comments,
/// `event:`, `id:` and `retry:` lines are ignored (multi-line data is joined
/// as the SSE spec requires).
#[derive(Debug, Default)]
pub struct SseDecoder {
    buffer: Vec<u8>,
    data_lines: Vec<String>,
}

impl SseDecoder {
    /// New empty decoder.
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed a byte chunk and return every frame completed by it.
    pub fn push(&mut self, chunk: &[u8]) -> Vec<SseFrame> {
        self.buffer.extend_from_slice(chunk);
        let mut frames = Vec::new();
        while let Some(newline) = self.buffer.iter().position(|byte| *byte == b'\n') {
            let line: Vec<u8> = self.buffer.drain(..=newline).collect();
            let line = String::from_utf8_lossy(&line);
            let line = line.trim_end_matches(['\r', '\n']);
            if let Some(frame) = self.consume_line(line) {
                frames.push(frame);
            }
        }
        frames
    }

    /// Flush a trailing partial line and any pending data as a final frame.
    pub fn finish(&mut self) -> Vec<SseFrame> {
        let mut frames = Vec::new();
        if !self.buffer.is_empty() {
            let line = String::from_utf8_lossy(&self.buffer)
                .trim_end_matches(['\r', '\n'])
                .to_string();
            self.buffer.clear();
            if let Some(frame) = self.consume_line(&line) {
                frames.push(frame);
            }
        }
        if let Some(frame) = self.flush_data() {
            frames.push(frame);
        }
        frames
    }

    fn consume_line(&mut self, line: &str) -> Option<SseFrame> {
        if line.is_empty() {
            return self.flush_data();
        }
        if let Some(payload) = line.strip_prefix("data:") {
            let payload = payload.strip_prefix(' ').unwrap_or(payload);
            self.data_lines.push(payload.to_string());
        }
        None
    }

    fn flush_data(&mut self) -> Option<SseFrame> {
        if self.data_lines.is_empty() {
            return None;
        }
        let data = self.data_lines.join("\n");
        self.data_lines.clear();
        Some(SseFrame { data })
    }
}

/// Result of a completed stream parse.
#[derive(Clone, Debug)]
pub struct StreamParseOutcome {
    /// The assembled completion.
    pub completion: Completion,
    /// Number of incremental events emitted while parsing.
    pub emitted: usize,
    /// True when the stream never reported a finish reason (a cut-off stream;
    /// upstream emits no `finish` event for it).
    pub suppress_finish: bool,
    /// True when the stream produced neither text, tool calls nor a
    /// `length` stop (the shape upstream retries).
    pub empty: bool,
}

fn emit_tracked(emit: &mut dyn FnMut(StreamEvent), emitted: &mut usize, event: StreamEvent) {
    *emitted += 1;
    emit(event);
}

/// Emit the tail events for a successful stream: tool calls, `text_end`, then
/// `finish`.
///
/// `cost_usd` is the final cost after catalogue fallback; it is also written
/// back onto the outcome's usage.
///
/// Parity: Go `emitStreamTail`.
pub fn emit_stream_tail(
    outcome: &mut StreamParseOutcome,
    cost_usd: f64,
    emit: &mut dyn FnMut(StreamEvent),
) {
    if outcome.suppress_finish {
        return;
    }
    outcome.completion.usage.cost_usd = cost_usd;
    for call in &outcome.completion.tool_calls {
        let input = parse_tool_call_arguments(&call.arguments, &call.name).unwrap_or_default();
        emit(StreamEvent::ToolCall {
            tool_use_id: call.id.clone(),
            tool_name: call.name.clone(),
            tool_input: input,
        });
    }
    if !outcome.completion.content.is_empty() {
        emit(StreamEvent::TextEnd {
            full_text: outcome.completion.content.clone(),
        });
    }
    let thinking_blocks = outcome
        .completion
        .thinking_blocks
        .iter()
        .filter_map(|block| block.as_object().cloned())
        .collect();
    emit(StreamEvent::Finish {
        stop_reason: outcome.completion.stop_reason.clone(),
        input_tokens: i64::from(outcome.completion.usage.input_tokens),
        output_tokens: i64::from(outcome.completion.usage.output_tokens),
        cached_tokens: i64::from(outcome.completion.usage.cached_tokens),
        cache_creation_tokens: i64::from(outcome.completion.usage.cache_creation_tokens),
        cost_usd: outcome.completion.usage.cost_usd,
        credits: outcome.completion.usage.credits,
        model: outcome.completion.model.clone(),
        thinking_blocks,
        reasoning_content: outcome.completion.reasoning_content.clone(),
    });
}

// ---------------------------------------------------------------------------
// OpenAI-compatible stream
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
struct OpenAIFunctionDelta {
    name: String,
    arguments: String,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
struct OpenAIToolCallDelta {
    index: Option<i64>,
    id: String,
    function: OpenAIFunctionDelta,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
struct OpenAIStreamDelta {
    content: Value,
    reasoning_content: String,
    tool_calls: Vec<OpenAIToolCallDelta>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
struct OpenAIStreamChoice {
    delta: OpenAIStreamDelta,
    finish_reason: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
struct OpenAIStreamChunk {
    model: String,
    choices: Vec<OpenAIStreamChoice>,
    usage: Option<Value>,
    error: Option<OpenAIStreamError>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
struct OpenAIStreamError {
    message: String,
}

#[derive(Clone, Debug, Default)]
struct OpenAIToolAccumulator {
    id: String,
    name: String,
    arguments: String,
}

/// Stateful OpenAI-compatible stream assembler.
#[derive(Debug)]
pub struct OpenAIStreamConsumer {
    requested_model: String,
    model: String,
    text: String,
    reasoning: String,
    stop_reason: String,
    finish_seen: bool,
    usage: Option<Usage>,
    tools: BTreeMap<i64, OpenAIToolAccumulator>,
    last_tool_index: Option<i64>,
}

impl OpenAIStreamConsumer {
    /// New consumer for `requested_model` (used when the upstream omits it).
    pub fn new(requested_model: &str) -> Self {
        Self {
            requested_model: requested_model.to_string(),
            model: requested_model.to_string(),
            text: String::new(),
            reasoning: String::new(),
            stop_reason: String::new(),
            finish_seen: false,
            usage: None,
            tools: BTreeMap::new(),
            last_tool_index: None,
        }
    }

    /// Process one frame. Returns `true` when the `[DONE]` sentinel arrived.
    pub fn push(
        &mut self,
        frame: &SseFrame,
        emit: &mut dyn FnMut(StreamEvent),
    ) -> Result<bool, TransportError> {
        let trimmed = frame.data.trim();
        if trimmed.is_empty() {
            return Ok(false);
        }
        if trimmed == "[DONE]" {
            return Ok(true);
        }
        let chunk: OpenAIStreamChunk =
            serde_json::from_str(trimmed).map_err(|error| TransportError::Decode {
                label: "openai stream".to_string(),
                detail: error.to_string(),
            })?;
        if let Some(error) = &chunk.error
            && !error.message.is_empty()
        {
            return Err(TransportError::Provider {
                label: "openai stream".to_string(),
                detail: error.message.clone(),
            });
        }
        if !chunk.model.is_empty() {
            self.model = chunk.model.clone();
        }
        if let Some(usage) = &chunk.usage
            && let Some(converted) = openai_usage_value(usage)
        {
            // Cumulative usage rides a trailing choices-less chunk; last
            // one wins.
            self.usage = Some(converted);
        }
        let Some(choice) = chunk.choices.first() else {
            return Ok(false);
        };
        let content = decode_message_content(&choice.delta.content);
        if !content.is_empty() {
            self.text.push_str(&content);
            let snapshot = self.text.clone();
            emit(StreamEvent::TextDelta { content, snapshot });
        }
        if !choice.delta.reasoning_content.is_empty() {
            self.reasoning.push_str(&choice.delta.reasoning_content);
            emit(StreamEvent::ReasoningDelta {
                content: choice.delta.reasoning_content.clone(),
            });
        }
        for call in &choice.delta.tool_calls {
            self.apply_tool_delta(call);
        }
        if let Some(reason) = &choice.finish_reason
            && !reason.is_empty()
        {
            self.stop_reason = normalize_stream_finish_reason(reason, !self.tools.is_empty());
            self.finish_seen = true;
        }
        Ok(false)
    }

    fn apply_tool_delta(&mut self, call: &OpenAIToolCallDelta) {
        let mut index = call.index.unwrap_or(0);
        if !call.id.is_empty() {
            if let Some(existing) = self
                .tools
                .iter()
                .find(|(_, slot)| slot.id == call.id)
                .map(|(index, _)| *index)
            {
                index = existing;
            } else if self
                .tools
                .get(&index)
                .is_some_and(|slot| !slot.id.is_empty() && slot.id != call.id)
            {
                index = self.tools.keys().next_back().copied().unwrap_or(-1) + 1;
            }
            self.last_tool_index = Some(index);
        } else if let Some(last) = self.last_tool_index {
            index = last;
        }
        let slot = self.tools.entry(index).or_default();
        if !call.id.is_empty() {
            slot.id = call.id.clone();
        }
        if !call.function.name.is_empty() {
            slot.name = call.function.name.clone();
        }
        slot.arguments.push_str(&call.function.arguments);
    }

    /// Finalize the stream: extract text-embedded tool calls, build the
    /// completion and report whether the stream was empty/cut off.
    pub fn finish(
        &mut self,
        emit: &mut dyn FnMut(StreamEvent),
        emitted: &mut usize,
    ) -> StreamParseOutcome {
        let (extracted, cleaned) = extract_text_tool_calls(&self.text);
        let mut content = self.text.clone();
        if !extracted.is_empty() {
            content = cleaned;
            emit_tracked(
                emit,
                emitted,
                StreamEvent::TextDelta {
                    content: String::new(),
                    snapshot: content.clone(),
                },
            );
        }

        let mut completion = Completion {
            content,
            model: self.model.clone(),
            stop_reason: self.stop_reason.clone(),
            reasoning_content: self.reasoning.clone(),
            ..Completion::default()
        };
        if let Some(usage) = &self.usage {
            completion.usage = usage.clone();
            completion.usage.cost_usd =
                extract_cost(usage, None, &self.model, &PricingTable::new());
        }
        for slot in self.tools.values() {
            completion.tool_calls.push(ToolCall {
                id: slot.id.clone(),
                name: slot.name.clone(),
                arguments: slot.arguments.trim().to_string(),
            });
        }
        for call in extracted {
            completion.tool_calls.push(ToolCall {
                id: call.id,
                name: call.name,
                arguments: call.arguments,
            });
        }
        if completion.model.is_empty() {
            completion.model = self.requested_model.clone();
        }
        let empty = completion.content.is_empty()
            && completion.tool_calls.is_empty()
            && completion.stop_reason != "length";
        StreamParseOutcome {
            completion,
            emitted: *emitted,
            suppress_finish: !self.finish_seen,
            empty,
        }
    }
}

/// Normalize the upstream `pause_turn` repair: a paused turn with tool calls
/// is a tool-calling stop.
///
/// Parity: Go `normalizeStreamFinishReason`.
pub fn normalize_stream_finish_reason(reason: &str, has_tool_calls: bool) -> String {
    match reason {
        "pause_turn" if has_tool_calls => "tool_calls".to_string(),
        "pause_turn" => "stop".to_string(),
        other => other.to_string(),
    }
}

// ---------------------------------------------------------------------------
// Anthropic Messages stream
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
struct AnthropicStreamDelta {
    #[serde(rename = "type")]
    kind: String,
    text: String,
    partial_json: String,
    thinking: String,
    signature: String,
    stop_reason: String,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
struct AnthropicStreamContentBlock {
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
struct AnthropicStreamMessage {
    model: String,
    usage: Option<Value>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
struct AnthropicStreamError {
    message: String,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
struct AnthropicStreamEvent {
    #[serde(rename = "type")]
    kind: String,
    index: Option<i64>,
    message: Option<AnthropicStreamMessage>,
    content_block: Option<AnthropicStreamContentBlock>,
    delta: Option<AnthropicStreamDelta>,
    usage: Option<Value>,
    error: Option<AnthropicStreamError>,
}

#[derive(Clone, Debug, Default)]
struct AnthropicBlockAccumulator {
    kind: String,
    id: String,
    name: String,
    initial: String,
    arguments: String,
    thinking: String,
    signature: String,
    data: String,
}

/// Stateful Anthropic Messages stream assembler.
#[derive(Debug)]
pub struct AnthropicStreamConsumer {
    model: String,
    text: String,
    stop_reason: String,
    finish_seen: bool,
    input_tokens: u32,
    output_tokens: u32,
    cache_read: u32,
    cache_creation: u32,
    credits: Option<f64>,
    blocks: BTreeMap<i64, AnthropicBlockAccumulator>,
}

impl AnthropicStreamConsumer {
    /// New consumer for `requested_model` (used when upstream omits it).
    pub fn new(requested_model: &str) -> Self {
        Self {
            model: requested_model.to_string(),
            text: String::new(),
            stop_reason: String::new(),
            finish_seen: false,
            input_tokens: 0,
            output_tokens: 0,
            cache_read: 0,
            cache_creation: 0,
            credits: None,
            blocks: BTreeMap::new(),
        }
    }

    /// Process one frame (the `[DONE]` sentinel is ignored for this protocol).
    pub fn push(
        &mut self,
        frame: &SseFrame,
        emit: &mut dyn FnMut(StreamEvent),
    ) -> Result<(), TransportError> {
        let trimmed = frame.data.trim();
        if trimmed.is_empty() || trimmed == "[DONE]" {
            return Ok(());
        }
        let event: AnthropicStreamEvent =
            serde_json::from_str(trimmed).map_err(|error| TransportError::Decode {
                label: "anthropic stream".to_string(),
                detail: error.to_string(),
            })?;
        match event.kind.as_str() {
            "message_start" => {
                if let Some(message) = &event.message {
                    if !message.model.is_empty() {
                        self.model = message.model.clone();
                    }
                    if let Some(usage) = &message.usage {
                        self.apply_usage(usage);
                    }
                }
            }
            "content_block_start" => {
                let index = event.index.unwrap_or(0);
                let mut block = AnthropicBlockAccumulator::default();
                if let Some(start) = &event.content_block {
                    block.kind = start.kind.clone();
                    block.id = start.id.clone();
                    block.name = start.name.clone();
                    block.initial = match &start.input {
                        Value::Null => String::new(),
                        other => serde_json::to_string(other).unwrap_or_default(),
                    };
                    block.data = start.data.clone();
                    if start.kind == "text" && !start.text.is_empty() {
                        self.text.push_str(&start.text);
                        emit(StreamEvent::TextDelta {
                            content: start.text.clone(),
                            snapshot: self.text.clone(),
                        });
                    }
                    if start.kind == "thinking" {
                        if !start.thinking.is_empty() {
                            block.thinking.push_str(&start.thinking);
                            emit(StreamEvent::ReasoningDelta {
                                content: start.thinking.clone(),
                            });
                        }
                        block.signature = start.signature.clone();
                    }
                }
                self.blocks.insert(index, block);
            }
            "content_block_delta" => {
                let index = event.index.unwrap_or(0);
                if let std::collections::btree_map::Entry::Vacant(e) = self.blocks.entry(index) {
                    let kind = match event.delta.as_ref().map(|delta| delta.kind.as_str()) {
                        Some("thinking_delta" | "signature_delta") => "thinking",
                        Some("input_json_delta") => "tool_use",
                        _ => "text",
                    };
                    e.insert(AnthropicBlockAccumulator {
                        kind: kind.to_string(),
                        ..AnthropicBlockAccumulator::default()
                    });
                }
                let Some(delta) = &event.delta else {
                    return Ok(());
                };
                let Some(block) = self.blocks.get_mut(&index) else {
                    return Ok(());
                };
                match delta.kind.as_str() {
                    "text_delta" => {
                        if !delta.text.is_empty() {
                            self.text.push_str(&delta.text);
                            emit(StreamEvent::TextDelta {
                                content: delta.text.clone(),
                                snapshot: self.text.clone(),
                            });
                        }
                    }
                    "input_json_delta" => block.arguments.push_str(&delta.partial_json),
                    "thinking_delta" => {
                        if !delta.thinking.is_empty() {
                            block.thinking.push_str(&delta.thinking);
                            emit(StreamEvent::ReasoningDelta {
                                content: delta.thinking.clone(),
                            });
                        }
                    }
                    "signature_delta" if !delta.signature.is_empty() => {
                        block.signature = delta.signature.clone();
                    }
                    _ => {}
                }
            }
            "content_block_stop" | "message_stop" | "ping" => {}
            "message_delta" => {
                if let Some(delta) = &event.delta
                    && !delta.stop_reason.is_empty()
                {
                    let has_tool = self.blocks.values().any(|block| block.kind == "tool_use");
                    self.stop_reason = anthropic_stream_stop_reason(&delta.stop_reason, has_tool);
                    self.finish_seen = true;
                }
                if let Some(usage) = &event.usage {
                    self.apply_usage(usage);
                }
            }
            "error" => {
                let message = event
                    .error
                    .as_ref()
                    .map(|error| error.message.clone())
                    .filter(|message| !message.is_empty())
                    .unwrap_or_else(|| "upstream stream error".to_string());
                return Err(TransportError::Provider {
                    label: "anthropic stream".to_string(),
                    detail: message,
                });
            }
            _ => {}
        }
        Ok(())
    }

    fn apply_usage(&mut self, usage: &Value) {
        let number = |key: &str| {
            usage
                .get(key)
                .and_then(Value::as_u64)
                .map(|value| value as u32)
        };
        if let Some(input) = number("input_tokens")
            && input > 0
        {
            self.input_tokens = input;
            self.cache_read = number("cache_read_input_tokens").unwrap_or(0);
            self.cache_creation = number("cache_creation_input_tokens").unwrap_or(0);
        }
        if let Some(output) = number("output_tokens") {
            self.output_tokens = output;
        }
        if let Some(credits) = usage.get("credits").and_then(Value::as_f64) {
            self.credits = Some(credits);
        }
    }

    /// Finalize the stream and assemble the completion.
    pub fn finish(&mut self) -> StreamParseOutcome {
        let mut completion = Completion {
            content: self.text.clone(),
            model: self.model.clone(),
            stop_reason: self.stop_reason.clone(),
            ..Completion::default()
        };
        completion.usage = Usage {
            input_tokens: self.input_tokens + self.cache_read + self.cache_creation,
            output_tokens: self.output_tokens,
            cached_tokens: self.cache_read,
            cache_creation_tokens: self.cache_creation,
            cost_usd: 0.0,
            credits: self.credits,
        };
        for block in self.blocks.values() {
            match block.kind.as_str() {
                "tool_use" if !block.name.is_empty() => {
                    let mut arguments = block.arguments.trim().to_string();
                    if arguments.is_empty() {
                        arguments = if block.initial.is_empty()
                            || block.initial == "null"
                            || block.initial == "{}"
                        {
                            "{}".to_string()
                        } else {
                            block.initial.clone()
                        };
                    }
                    completion.tool_calls.push(ToolCall {
                        id: block.id.clone(),
                        name: block.name.clone(),
                        arguments,
                    });
                }
                "thinking" if !block.signature.is_empty() => {
                    completion.thinking_blocks.push(json!({
                        "type": "thinking",
                        "thinking": block.thinking,
                        "signature": block.signature,
                    }));
                }
                "redacted_thinking" => {
                    completion
                        .thinking_blocks
                        .push(json!({"type": "redacted_thinking", "data": block.data}));
                }
                _ => {}
            }
        }
        let empty = completion.content.is_empty()
            && completion.tool_calls.is_empty()
            && completion.stop_reason != "length";
        StreamParseOutcome {
            completion,
            emitted: 0,
            suppress_finish: !self.finish_seen,
            empty,
        }
    }
}

fn anthropic_stream_stop_reason(raw: &str, has_tool_calls: bool) -> String {
    if raw == "pause_turn" {
        return normalize_stream_finish_reason(raw, has_tool_calls);
    }
    anthropic_finish_reason(raw)
}

// ---------------------------------------------------------------------------
// Whole-body convenience parsers
// ---------------------------------------------------------------------------

fn decode_all_frames(body: &str) -> Vec<SseFrame> {
    let mut decoder = SseDecoder::new();
    let mut frames = decoder.push(body.as_bytes());
    frames.extend(decoder.finish());
    frames
}

/// Parse a complete OpenAI-compatible SSE body, emitting incremental events
/// and the tail, and returning the completion.
///
/// Parity: Go `parseOpenAIStream` + `emitStreamTail`.
pub fn parse_openai_stream(
    body: &str,
    requested_model: &str,
    pricing: &PricingTable,
    emit: &mut dyn FnMut(StreamEvent),
) -> Result<Completion, TransportError> {
    let mut consumer = OpenAIStreamConsumer::new(requested_model);
    let mut emitted = 0usize;
    for frame in decode_all_frames(body) {
        if consumer.push(&frame, emit)? {
            break;
        }
    }
    let mut outcome = consumer.finish(emit, &mut emitted);
    let cost = extract_cost(
        &outcome.completion.usage,
        None,
        &outcome.completion.model,
        pricing,
    );
    emit_stream_tail(&mut outcome, cost, emit);
    Ok(outcome.completion)
}

/// Parse a complete Anthropic Messages SSE body.
///
/// Parity: Go `parseAnthropicStream` + `emitStreamTail`.
pub fn parse_anthropic_stream(
    body: &str,
    requested_model: &str,
    pricing: &PricingTable,
    emit: &mut dyn FnMut(StreamEvent),
) -> Result<Completion, TransportError> {
    let mut consumer = AnthropicStreamConsumer::new(requested_model);
    let counter = std::cell::Cell::new(0usize);
    let mut outcome = {
        let mut tracking = |event: StreamEvent| {
            counter.set(counter.get() + 1);
            emit(event);
        };
        for frame in decode_all_frames(body) {
            consumer.push(&frame, &mut tracking)?;
        }
        consumer.finish()
    };
    outcome.emitted = counter.get();
    let cost = extract_cost(
        &outcome.completion.usage,
        None,
        &outcome.completion.model,
        pricing,
    );
    emit_stream_tail(&mut outcome, cost, emit);
    Ok(outcome.completion)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sse_decoder_joins_multiline_and_ignores_comments() {
        let mut decoder = SseDecoder::new();
        let frames = decoder.push(b": keepalive\nevent: message\ndata: {\"a\":\ndata: 1}\n\n");
        assert_eq!(
            frames,
            vec![SseFrame {
                data: "{\"a\":\n1}".to_string()
            }]
        );
    }

    #[test]
    fn sse_decoder_flushes_trailing_frame() {
        let mut decoder = SseDecoder::new();
        assert!(decoder.push(b"data: [DONE]").is_empty());
        assert_eq!(
            decoder.finish(),
            vec![SseFrame {
                data: "[DONE]".to_string()
            }]
        );
    }

    #[test]
    fn openai_stream_emits_text_then_tail() {
        let body = concat!(
            "data: {\"model\":\"gpt-5.5\",\"choices\":[{\"delta\":{\"content\":\"Hel\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"lo\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
            "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":4,\"completion_tokens\":2}}\n\n",
            "data: [DONE]\n\n"
        );
        let mut events = Vec::new();
        let completion = parse_openai_stream(body, "gpt-5.5", &PricingTable::new(), &mut |event| {
            events.push(event)
        })
        .unwrap();
        assert_eq!(completion.content, "Hello");
        assert_eq!(completion.usage.input_tokens, 4);
        let types: Vec<&str> = events.iter().map(StreamEvent::event_type).collect();
        assert_eq!(
            types,
            vec!["text_delta", "text_delta", "text_end", "finish"]
        );
        match &events[0] {
            StreamEvent::TextDelta { content, snapshot } => {
                assert_eq!(content, "Hel");
                assert_eq!(snapshot, "Hel");
            }
            other => panic!("unexpected event {other:?}"),
        }
        match events.last().unwrap() {
            StreamEvent::Finish {
                stop_reason,
                input_tokens,
                output_tokens,
                ..
            } => {
                assert_eq!(stop_reason, "stop");
                assert_eq!(*input_tokens, 4);
                assert_eq!(*output_tokens, 2);
            }
            other => panic!("unexpected event {other:?}"),
        }
    }

    #[test]
    fn openai_stream_assembles_tool_call_fragments() {
        let body = concat!(
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",\"function\":{\"name\":\"read\",\"arguments\":\"{\\\"pa\"}}]}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"th\\\":\\\"x\\\"}\"}}]}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n",
            "data: [DONE]\n\n"
        );
        let mut events = Vec::new();
        let completion = parse_openai_stream(body, "m", &PricingTable::new(), &mut |event| {
            events.push(event)
        })
        .unwrap();
        assert_eq!(completion.tool_calls[0].id, "call_1");
        assert_eq!(completion.tool_calls[0].arguments, "{\"path\":\"x\"}");
        assert!(events.iter().any(|event| matches!(
            event,
            StreamEvent::ToolCall { tool_name, tool_input, .. }
                if tool_name == "read" && tool_input.get("path").is_some()
        )));
    }

    #[test]
    fn anthropic_stream_emits_text_and_finish() {
        let body = concat!(
            "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"model\":\"claude-opus\",\"usage\":{\"input_tokens\":5,\"output_tokens\":0}}}\n\n",
            "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
            "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"Hi\"}}\n\n",
            "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
            "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":1}}\n\n",
            "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n"
        );
        let mut events = Vec::new();
        let completion =
            parse_anthropic_stream(body, "claude-opus", &PricingTable::new(), &mut |event| {
                events.push(event)
            })
            .unwrap();
        assert_eq!(completion.content, "Hi");
        assert_eq!(completion.stop_reason, "stop");
        assert_eq!(completion.usage.input_tokens, 5);
        assert_eq!(completion.usage.output_tokens, 1);
        let types: Vec<&str> = events.iter().map(StreamEvent::event_type).collect();
        assert_eq!(types, vec!["text_delta", "text_end", "finish"]);
    }

    #[test]
    fn anthropic_stream_assembles_tool_use_and_thinking() {
        let body = concat!(
            "data: {\"type\":\"message_start\",\"message\":{\"model\":\"claude-opus\",\"usage\":{\"input_tokens\":2,\"output_tokens\":0}}}\n\n",
            "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"thinking\",\"thinking\":\"\",\"signature\":\"\"}}\n\n",
            "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"plan\"}}\n\n",
            "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"signature_delta\",\"signature\":\"sig\"}}\n\n",
            "data: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_1\",\"name\":\"read\",\"input\":{}}}\n\n",
            "data: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"path\\\":\\\"x\\\"}\"}}\n\n",
            "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\"},\"usage\":{\"output_tokens\":3}}\n\n",
            "data: {\"type\":\"message_stop\"}\n\n"
        );
        let mut events = Vec::new();
        let completion =
            parse_anthropic_stream(body, "claude-opus", &PricingTable::new(), &mut |event| {
                events.push(event)
            })
            .unwrap();
        assert_eq!(completion.stop_reason, "tool_calls");
        assert_eq!(completion.tool_calls[0].arguments, r#"{"path":"x"}"#);
        assert_eq!(completion.thinking_blocks[0]["signature"], "sig");
        assert!(events.iter().any(|event| matches!(
            event,
            StreamEvent::ReasoningDelta { content } if content == "plan"
        )));
    }

    #[test]
    fn empty_streams_are_reported() {
        let body = "";
        let completion = parse_openai_stream(body, "m", &PricingTable::new(), &mut |_| {}).unwrap();
        assert!(completion.content.is_empty());
        let mut consumer = OpenAIStreamConsumer::new("m");
        let mut emitted = 0;
        let outcome = consumer.finish(&mut |_| {}, &mut emitted);
        assert!(outcome.empty);
        assert!(outcome.suppress_finish);
    }
}
