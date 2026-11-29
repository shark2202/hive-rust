//! Pure LLM core for the Hive Rust port.
//!
//! Trace: RT-02 (`MAP.md`): model catalogue, capability queries, API-key pool,
//! endpoint resolution, stream events, the `LLMProvider` trait, provider
//! models, the scriptable mock provider, and pure key-check logic.
//!
//! Upstream: `core/framework/llm/` — `model_catalog.py`,
//! `model_catalog.json`, `capabilities.py`, `key_pool.py`, `endpoints.py`,
//! `stream_events.py`, `provider.py`, `mock.py`, `key_check.py`.
//! Reference: `go_hive/go-hive/internal/llm` (structure and parity oracle;
//! Python remains the semantic source, ADR-008).
//!
//! Deliberately excluded — RT-03 owns transport:
//!
//! * real HTTP requests to providers (`litellm.py`, provider clients),
//!   including the endpoint `/models` call and key-check calls;
//! * streaming transport/decoders (Anthropic/OpenAI SSE), retries, cost
//!   extraction and JSON repair (RT-04).
//!
//! Everything here is deterministic, offline and injectable: clocks,
//! credential lookup, endpoint fetches and key-check sends are all seams.
//!
//! # Layout
//!
//! * [`catalog`] — embedded/validated `model_catalog.json`, provider/model/
//!   preset lookups, pricing and vision metadata.
//! * [`capabilities`] — image/document capability queries and tool filtering.
//! * [`key_pool`] — round-robin key rotation with cooldowns and stats.
//! * [`endpoints`] — endpoint names/config, key resolution, model-list
//!   parsing/sorting and a TTL cache over an injected transport.
//! * [`stream_events`] — the discriminated `StreamEvent` union and its JSON
//!   `asdict()` shape.
//! * [`provider`] — `LlmResponse`/`Tool`/`ToolUse`/`ToolResult`, the
//!   `LLMProvider` trait and model-prefix routing helpers.
//! * [`mock`] — the prompt-derived mock provider plus scripted responses.
//! * [`key_check`] — key-validation request shapes and status interpretation.

#![forbid(unsafe_code)]

pub mod capabilities;
pub mod catalog;
pub mod clock;
pub mod endpoints;
pub mod error;
pub mod key_check;
pub mod key_pool;
pub mod mock;
pub mod provider;
pub mod stream_events;

pub use clock::ClockFn;
pub use endpoints::{Endpoint, EndpointClient, EndpointModel, Endpoints};
pub use error::{LlmError, LlmResult};
pub use key_check::{
    CheckResult, KeyCheckRequest, KeyCheckResponse, KeyCheckTransport, KeyCheckTransportError,
    ValidateResult,
};
pub use key_pool::{KeyPool, KeyStats};
pub use mock::MockProvider;
pub use provider::{CompletionRequest, LlmProvider, LlmResponse, Tool, ToolResult, ToolUse};
pub use stream_events::{StreamEvent, all_stream_event_types};

/// Python's `repr()` quoting used by upstream error messages.
///
/// Mirrors `go_hive/.../catalog.go::pyRepr`: prefer single quotes, switch to
/// double only when the value contains a single quote but no double quote.
pub(crate) fn py_repr(value: &str) -> String {
    let quote = if value.contains('\'') && !value.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::with_capacity(value.len() + 2);
    out.push(quote);
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            ch if ch == quote => {
                out.push('\\');
                out.push(ch);
            }
            ch => out.push(ch),
        }
    }
    out.push(quote);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_surface_is_reachable() {
        assert_eq!(provider::DEFAULT_MODEL, "gpt-4o-mini");
        assert_eq!(all_stream_event_types().len(), 8);
        assert_eq!(endpoints::MAGPIE, "magpie");
        assert!(matches!(py_repr("x"), _));
    }
}
