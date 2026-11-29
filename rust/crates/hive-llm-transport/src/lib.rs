//! LLM wire transport for the Hive Rust port: Anthropic Messages and
//! OpenAI-compatible chat completions.
//!
//! Trace: RT-03/RT-04. Upstream:
//! `core/framework/llm/litellm.py` (`LiteLLMProvider.complete`/`stream`,
//! `rewrite_proxy_model`, retry/backoff/cost/JSON-repair helpers) and
//! `core/framework/llm/anthropic.py` (`AnthropicProvider`).
//! Reference: `go_hive/go-hive/internal/llm/{transport,stream_openai,
//! stream_anthropic,provider,complete,text_tool_calls}.go` and
//! `internal/nativehttp/` (structure and parity fixtures only; Python is the
//! semantic source).
//!
//! This crate owns the *wire* half of the LLM stack: request shaping, HTTP
//! execution, streaming/non-streaming response parsing, tool-call conversion,
//! provider error mapping, retry/backoff, catalog cost calculation, JSON
//! repair and `extra_body`/`extra_headers`/base-URL handling.
//!
//! The model catalogue, capability set, key pool, endpoints and stream event
//! definitions belong to `hive-llm` (RT-02). This crate depends on it and
//! adopts [`hive_llm::StreamEvent`] and [`hive_llm::Tool`] directly; [`types`]
//! documents the remaining wire-level adapters (`Completion`, `ToolCall`,
//! `Usage`, `CompletionRequest`) and their `From` bridges.

#![forbid(unsafe_code)]

pub mod base_url;
pub mod cost;
pub mod error;
pub mod headers;
pub mod json_repair;
pub mod request;
pub mod response;
pub mod retry;
pub mod stream;
pub mod transport;
pub mod types;

pub use base_url::{
    ANTHROPIC_API_BASE, ANTHROPIC_VERSION, OLLAMA_API_BASE, OPENAI_API_BASE,
    anthropic_messages_endpoint, api_base_needs_bearer_auth, default_api_base_for_model,
    is_anthropic_model, openai_chat_endpoint, resolve_completion_api_base,
    uses_anthropic_messages_api, wire_model_name,
};
pub use cost::{Pricing, PricingTable, cost_from_catalog_pricing, cost_from_tokens, extract_cost};
pub use error::{ProviderHttpError, TransportError};
pub use json_repair::{
    TextToolCall, close_truncated_json_fragment, extract_text_tool_calls,
    parse_tool_call_arguments, repair_truncated_tool_arguments,
};
pub use request::{
    AnthropicBodyInput, OpenAIBodyInput, anthropic_request_body, anthropic_request_headers,
    openai_request_body,
};
pub use response::{parse_anthropic_response, parse_openai_response};
pub use retry::{
    EMPTY_RESPONSE_MAX_RETRIES, RATE_LIMIT_BACKOFF_BASE_SECS, RATE_LIMIT_MAX_DELAY_SECS,
    RATE_LIMIT_MAX_RETRIES, RetryPolicy, STREAM_TRANSIENT_MAX_RETRIES, Sleeper, TokioSleeper,
    classify_llm_error, compute_retry_delay, is_rate_limit_error, is_stream_transient_error,
    is_stream_transient_status, parse_retry_after,
};
pub use stream::{
    SseDecoder, SseFrame, StreamParseOutcome, parse_anthropic_stream, parse_openai_stream,
};
pub use transport::{Transport, TransportConfig};
pub use types::{Completion, CompletionRequest, ErrorType, StreamEvent, Tool, ToolCall, Usage};

/// Default output budget for small utility calls (`llm.aux_max_tokens`).
///
/// Trace: RT-04. Parity: `framework/config.py::DEFAULT_MAX_TOKENS` (8192),
/// surfaced through [`hive_conf::DEFAULT_MAX_TOKENS`].
pub const DEFAULT_AUX_MAX_TOKENS: u32 = hive_conf::DEFAULT_MAX_TOKENS as u32;

/// Default terminal output budget (`llm.max_tokens`).
pub const DEFAULT_MAX_TOKENS: u32 = hive_conf::DEFAULT_MAX_TOKENS as u32;

/// Default per-request HTTP timeout (upstream `DefaultHTTPTimeout`).
pub const DEFAULT_HTTP_TIMEOUT_SECS: u64 = 600;

impl From<TransportError> for hive_types::HiveError {
    fn from(value: TransportError) -> Self {
        hive_types::HiveError::message(value.to_string())
    }
}
