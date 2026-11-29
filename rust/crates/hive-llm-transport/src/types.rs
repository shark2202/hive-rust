//! LLM value types used by the wire transport.
//!
//! Trace: RT-03/RT-04. Parity: `framework/llm/provider.py`
//! (`LLMResponse`, `Tool`, `ToolUse`, `ToolResult`) and
//! `framework/llm/stream_events.py` (`StreamEvent` union).
//!
//! **Integration with `hive-llm` (RT-02).** The shared contract types are
//! adopted directly from `hive-llm`:
//!
//! * [`Tool`] — `hive_llm::Tool` (name/description/JSON-schema parameters plus
//!   the execution flags RT-02 owns).
//! * [`StreamEvent`] — `hive_llm::StreamEvent`, including its serde `asdict`
//!   shape and `i64` counters.
//!
//! The transport still owns the wire-level value shapes that have no RT-02
//! equivalent:
//!
//! * [`ToolCall`] — upstream `ToolUse` with arguments kept as the raw JSON
//!   string the wire formats carry (RT-04's truncated-JSON repair needs it);
//!   [`hive_llm::ToolUse`] is the parsed form.
//! * [`Usage`] — normalized counters where cache tokens are subsets of
//!   `input_tokens` (`_extract_cache_tokens`).
//! * [`Completion`] — an `LLMResponse` plus the tool calls / thinking blocks a
//!   single wire response can carry. [`Completion::to_llm_response`] bridges
//!   the shared shape.
//! * [`CompletionRequest`] — the RT-02 request plus the sampling / `extra_*`
//!   kwargs the wire builders forward. [`CompletionRequest::from_llm`] adapts.
//!
//! Every other module imports from this one, so future `hive-llm` changes are
//! contained to these aliases and `From` bridges.

use std::collections::BTreeMap;

use serde_json::{Map, Value};

pub use hive_llm::{StreamEvent, Tool};

/// One tool call requested by the model (`provider.ToolUse`), with the raw
/// argument string preserved.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ToolCall {
    /// Provider-assigned call id.
    pub id: String,
    /// Tool name.
    pub name: String,
    /// Raw JSON argument string (`""` when the model sent none).
    pub arguments: String,
}

impl ToolCall {
    /// Parse the raw arguments into the RT-02 `ToolUse` shape.
    ///
    /// Invalid/truncated JSON maps to an empty input rather than failing: the
    /// transport has already surfaced repair diagnostics, and callers treat an
    /// unparseable call as a no-argument call (upstream logs and continues).
    pub fn to_tool_use(&self) -> hive_llm::ToolUse {
        let input = crate::json_repair::parse_tool_call_arguments(&self.arguments, &self.name)
            .unwrap_or_default();
        hive_llm::ToolUse {
            id: self.id.clone(),
            name: self.name.clone(),
            input,
        }
    }
}

impl From<&hive_llm::ToolUse> for ToolCall {
    fn from(value: &hive_llm::ToolUse) -> Self {
        Self {
            id: value.id.clone(),
            name: value.name.clone(),
            arguments: Value::Object(value.input.clone()).to_string(),
        }
    }
}

/// Normalized usage counters for one call.
///
/// `cached_tokens` and `cache_creation_tokens` are subsets of
/// `input_tokens`; never add them to a total.
///
/// Trace: RT-04. Parity: `framework/llm/provider.py::LLMResponse`
/// (`input_tokens`/`output_tokens`/`cached_tokens`/`cache_creation_tokens`)
/// and `_extract_cache_tokens`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Usage {
    /// Prompt tokens, cache-read and cache-write included.
    pub input_tokens: u32,
    /// Generated tokens.
    pub output_tokens: u32,
    /// Cache-read subset of `input_tokens`.
    pub cached_tokens: u32,
    /// Cache-write subset of `input_tokens`.
    pub cache_creation_tokens: u32,
    /// Provider-reported USD cost (`0.0` means unreported, not free).
    pub cost_usd: f64,
    /// Hive proxy credits; `None` means the field was absent.
    pub credits: Option<f64>,
}

/// A non-streaming completion (`provider.LLMResponse` plus wire extras).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Completion {
    /// Visible answer text.
    pub content: String,
    /// Model id reported by the provider (or the requested one).
    pub model: String,
    /// OpenAI-vocabulary stop reason (`stop`, `length`, `tool_calls`, ...).
    pub stop_reason: String,
    /// Tool calls, in wire order.
    pub tool_calls: Vec<ToolCall>,
    /// Token usage and cost.
    pub usage: Usage,
    /// Signed reasoning blocks echoed back on the next request.
    pub thinking_blocks: Vec<Value>,
    /// OpenAI-compatible `reasoning_content` text.
    pub reasoning_content: String,
}

impl Completion {
    /// Bridge to the shared RT-02 response shape (the wire extras are not part
    /// of `LlmResponse`; tool calls travel as stream events).
    pub fn to_llm_response(&self) -> hive_llm::LlmResponse {
        hive_llm::LlmResponse {
            content: self.content.clone(),
            model: self.model.clone(),
            input_tokens: i64::from(self.usage.input_tokens),
            output_tokens: i64::from(self.usage.output_tokens),
            cached_tokens: i64::from(self.usage.cached_tokens),
            cache_creation_tokens: i64::from(self.usage.cache_creation_tokens),
            cost_usd: self.usage.cost_usd,
            credits: self.usage.credits,
            stop_reason: self.stop_reason.clone(),
            raw_response: None,
        }
    }
}

impl From<&hive_llm::LlmResponse> for Completion {
    fn from(value: &hive_llm::LlmResponse) -> Self {
        Self {
            content: value.content.clone(),
            model: value.model.clone(),
            stop_reason: value.stop_reason.clone(),
            tool_calls: Vec::new(),
            usage: Usage {
                input_tokens: counter(value.input_tokens),
                output_tokens: counter(value.output_tokens),
                cached_tokens: counter(value.cached_tokens),
                cache_creation_tokens: counter(value.cache_creation_tokens),
                cost_usd: value.cost_usd,
                credits: value.credits,
            },
            thinking_blocks: Vec::new(),
            reasoning_content: String::new(),
        }
    }
}

fn counter(value: i64) -> u32 {
    u32::try_from(value.max(0)).unwrap_or(u32::MAX)
}

/// Coarse, client-branchable LLM error categories.
///
/// Trace: RT-04. Parity: `framework/llm/litellm.py::_classify_llm_error`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ErrorType {
    /// HTTP 402 (billing gate).
    PaymentRequired,
    /// HTTP 429 (quota/rate window).
    RateLimit,
}

impl ErrorType {
    /// Wire value used in `StreamErrorEvent.error_type`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::PaymentRequired => "payment_required",
            Self::RateLimit => "rate_limit",
        }
    }
}

impl std::fmt::Display for ErrorType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One completion request, in the shape both wire protocols consume.
///
/// Trace: RT-03. Parity: `LLMProvider.complete` / `stream` parameters plus the
/// sampling kwargs `LiteLLMProvider` forwards.
#[derive(Clone, Debug, Default)]
pub struct CompletionRequest {
    /// Conversation messages; system/developer roles are folded into the
    /// top-level Anthropic `system` field by [`crate::request`].
    pub messages: Vec<Map<String, Value>>,
    /// Static system prompt.
    pub system: String,
    /// Per-turn system tail (two-block cache split when supported).
    pub system_dynamic_suffix: Option<String>,
    /// Tools available to the model.
    pub tools: Vec<Tool>,
    /// Output budget; `None` resolves to the aux default for completions and
    /// the main default for streams.
    pub max_tokens: Option<u32>,
    /// Append the JSON instruction to the system prompt.
    pub json_mode: bool,
    /// Structured-output `response_format` (OpenAI path).
    pub response_format: Option<Value>,
    /// Tool-selection hint.
    pub tool_choice: Option<Value>,
    /// Sampling temperature.
    pub temperature: Option<f64>,
    /// Nucleus sampling.
    pub top_p: Option<f64>,
    /// Anthropic top-k.
    pub top_k: Option<i64>,
    /// Stop sequence(s).
    pub stop: Option<Value>,
    /// Anthropic extended-thinking configuration.
    pub thinking: Option<Value>,
    /// Anthropic request metadata.
    pub metadata: Option<Value>,
    /// Provider-specific body fields merged last (OpenAI path).
    pub extra_body: Map<String, Value>,
    /// Provider-specific headers; these override auth defaults.
    pub extra_headers: BTreeMap<String, String>,
}

impl CompletionRequest {
    /// Adapt the RT-02 request shape (no sampling or `extra_*` fields).
    pub fn from_llm(request: &hive_llm::CompletionRequest) -> Self {
        Self {
            messages: request.messages.clone(),
            system: request.system.clone(),
            system_dynamic_suffix: request.system_dynamic_suffix.clone(),
            tools: request.tools.clone().unwrap_or_default(),
            max_tokens: request
                .max_tokens
                .and_then(|value| u32::try_from(value).ok())
                .filter(|value| *value > 0),
            json_mode: request.json_mode,
            response_format: request.response_format.clone().map(Value::Object),
            ..Self::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_type_wire_values() {
        assert_eq!(ErrorType::PaymentRequired.as_str(), "payment_required");
        assert_eq!(ErrorType::RateLimit.to_string(), "rate_limit");
    }

    #[test]
    fn completion_bridges_to_llm_response() {
        let completion = Completion {
            content: "hi".into(),
            model: "m".into(),
            stop_reason: "stop".into(),
            usage: Usage {
                input_tokens: 3,
                output_tokens: 2,
                cached_tokens: 1,
                cache_creation_tokens: 0,
                cost_usd: 0.5,
                credits: Some(2.0),
            },
            ..Completion::default()
        };
        let response = completion.to_llm_response();
        assert_eq!(response.content, "hi");
        assert_eq!(response.input_tokens, 3);
        assert_eq!(response.cached_tokens, 1);
        assert_eq!(response.credits, Some(2.0));
    }

    #[test]
    fn llm_request_adapts_to_wire_request() {
        let mut tool = Tool::new("read", "Read a file");
        tool.parameters
            .insert("type".into(), Value::String("object".into()));
        let request = hive_llm::CompletionRequest {
            messages: vec![Map::new()],
            system: "sys".into(),
            tools: Some(vec![tool]),
            max_tokens: Some(128),
            response_format: None,
            json_mode: true,
            max_retries: None,
            system_dynamic_suffix: Some("tail".into()),
        };
        let wire = CompletionRequest::from_llm(&request);
        assert_eq!(wire.system, "sys");
        assert_eq!(wire.system_dynamic_suffix.as_deref(), Some("tail"));
        assert_eq!(wire.tools.len(), 1);
        assert_eq!(wire.max_tokens, Some(128));
        assert!(wire.json_mode);
    }

    #[test]
    fn tool_call_round_trips_through_tool_use() {
        let call = ToolCall {
            id: "id".into(),
            name: "read".into(),
            arguments: r#"{"path":"a"}"#.into(),
        };
        let use_value = call.to_tool_use();
        assert_eq!(
            use_value.input.get("path"),
            Some(&Value::String("a".into()))
        );
        assert_eq!(ToolCall::from(&use_value), call);
    }
}
