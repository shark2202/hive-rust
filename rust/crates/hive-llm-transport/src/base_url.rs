//! Base-URL resolution, endpoint completion and model routing.
//!
//! Trace: RT-03. Parity: `framework/llm/litellm.py`
//! (`_default_api_base_for_model`, `rewrite_proxy_model`,
//! `_api_base_needs_bearer_auth`) and the Go
//! `internal/llm/transport.go` resolvers.

use std::env;

/// Default OpenAI-compatible base (already carries `/v1`).
pub const OPENAI_API_BASE: &str = "https://api.openai.com/v1";
/// Anthropic Messages API base.
pub const ANTHROPIC_API_BASE: &str = "https://api.anthropic.com";
/// Local Ollama base.
pub const OLLAMA_API_BASE: &str = "http://127.0.0.1:11434";
/// MiniMax OpenAI-compatible base.
pub const MINIMAX_API_BASE: &str = "https://api.minimax.io/v1";
/// OpenRouter base.
pub const OPENROUTER_API_BASE: &str = "https://openrouter.ai/api/v1";
/// Kimi For Coding base (Anthropic-compatible, no `/v1` suffix).
pub const KIMI_API_BASE: &str = "https://api.kimi.com/coding";
/// Hive managed proxy base.
pub const HIVE_LLM_ENDPOINT: &str = "https://llm.open-hive.com";
/// Anthropic API version header value.
pub const ANTHROPIC_VERSION: &str = "2023-06-01";

/// Routing prefixes that select a transport rather than name an upstream
/// model; [`wire_model_name`] strips them.
const ROUTING_PREFIXES: &[&str] = &[
    "openai",
    "openrouter",
    "anthropic",
    "ollama",
    "ollama_chat",
    "vllm",
    "lm_studio",
    "llamacpp",
    "minimax",
    "kimi",
    "hive",
    "groq",
    "deepseek",
    "mistral",
    "xai",
    "perplexity",
    "together",
    "cerebras",
    "gemini",
];

/// True for models served by the Anthropic Messages API (`anthropic/*`,
/// `claude-*`).
///
/// Parity: Go `IsAnthropicModel`.
pub fn is_anthropic_model(model: &str) -> bool {
    let lower = model.to_ascii_lowercase();
    lower.starts_with("anthropic/") || lower.starts_with("claude-")
}

/// True when the model is routed to the Anthropic Messages wire protocol.
///
/// `openrouter/` wins first (it is an OpenAI-compatible gateway even for
/// Anthropic models); `kimi/` and `hive/` are rewritten to `anthropic/` by
/// upstream.
///
/// Parity: `litellm.py::rewrite_proxy_model` and Go
/// `transport.go::usesAnthropicMessagesAPI`.
pub fn uses_anthropic_messages_api(model: &str) -> bool {
    let lower = model.to_ascii_lowercase();
    if lower.starts_with("openrouter/") {
        return false;
    }
    is_anthropic_model(&lower) || lower.starts_with("kimi/") || lower.starts_with("hive/")
}

/// Strip one routing prefix from a model id.
///
/// Parity: `litellm.py::rewrite_proxy_model` (prefix rewrite) and Go
/// `transport.go::wireModelName`.
pub fn wire_model_name(model: &str) -> String {
    let Some(index) = model.find('/') else {
        return model.to_string();
    };
    let prefix = model[..index].to_ascii_lowercase();
    if ROUTING_PREFIXES.contains(&prefix.as_str()) {
        model[index + 1..].to_string()
    } else {
        model.to_string()
    }
}

/// Default API base for a routing prefix, if the model carries one.
///
/// Parity: Go `DefaultAPIBaseForModel`.
pub fn default_api_base_for_model(model: &str) -> Option<&'static str> {
    let lower = model.to_ascii_lowercase();
    if lower.starts_with("minimax/") || lower.starts_with("minimax-") {
        return Some(MINIMAX_API_BASE);
    }
    if lower.starts_with("openrouter/") {
        return Some(OPENROUTER_API_BASE);
    }
    if lower.starts_with("kimi/") {
        return Some(KIMI_API_BASE);
    }
    if lower.starts_with("hive/") {
        return Some(HIVE_LLM_ENDPOINT);
    }
    None
}

/// True for `ollama/` and `ollama_chat/` models.
pub fn is_ollama_model(model: &str) -> bool {
    model.starts_with("ollama/") || model.starts_with("ollama_chat/")
}

/// Resolve the effective base URL for a completion: configured base first,
/// then per-prefix default, then Ollama, then OpenAI.
///
/// Trace: RT-03. Parity: `litellm.py::LiteLLMProvider._default_api_base_for_model`
/// and Go `resolveCompletionAPIBase`.
pub fn resolve_completion_api_base(model: &str, configured: Option<&str>) -> String {
    if let Some(base) = configured {
        let trimmed = base.trim().trim_end_matches('/');
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    if let Some(base) = default_api_base_for_model(model) {
        return base.trim_end_matches('/').to_string();
    }
    if is_ollama_model(model) {
        if let Ok(host) = env::var("OLLAMA_HOST") {
            let trimmed = host.trim().trim_end_matches('/');
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
        return OLLAMA_API_BASE.to_string();
    }
    if is_anthropic_model(model) {
        return ANTHROPIC_API_BASE.to_string();
    }
    OPENAI_API_BASE.to_string()
}

/// Complete an OpenAI-compatible base with `/chat/completions`, tolerating a
/// base that already ends in `/v1` or the full endpoint.
///
/// Parity: Go `openAIChatEndpoint`.
pub fn openai_chat_endpoint(base: &str) -> String {
    let base = base.trim_end_matches('/');
    if base.ends_with("/chat/completions") {
        return base.to_string();
    }
    if base.ends_with("/v1") {
        return format!("{base}/chat/completions");
    }
    format!("{base}/v1/chat/completions")
}

/// Complete an Anthropic base with `/v1/messages`, tolerating a base that
/// already ends in `/v1` or `/messages`.
///
/// Parity: Go `anthropicMessagesEndpoint`.
pub fn anthropic_messages_endpoint(base: &str) -> String {
    let base = base.trim_end_matches('/');
    if base.ends_with("/messages") {
        return base.to_string();
    }
    if base.ends_with("/v1") {
        return format!("{base}/messages");
    }
    format!("{base}/v1/messages")
}

/// Anthropic-compatible proxies (Hive, managed hosts) mint JWTs and expect
/// `Authorization: Bearer` rather than `x-api-key`.
///
/// Trace: RT-03. Parity: `litellm.py::_api_base_needs_bearer_auth`.
pub fn api_base_needs_bearer_auth(api_base: &str) -> bool {
    if api_base.is_empty() {
        return false;
    }
    let lowered = api_base.to_ascii_lowercase();
    for host in [
        "adenhq.com",
        "open-hive.com",
        "127.0.0.1:8890",
        "localhost:8890",
    ] {
        if lowered.contains(host) {
            return true;
        }
    }
    match env::var("HIVE_LLM_BASE_URL") {
        Ok(override_base) => {
            let override_base = override_base.trim().to_ascii_lowercase();
            !override_base.is_empty() && lowered.contains(&override_base)
        }
        Err(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_routing_matches_upstream() {
        assert!(uses_anthropic_messages_api("claude-sonnet-4-5"));
        assert!(uses_anthropic_messages_api("anthropic/claude-opus"));
        assert!(uses_anthropic_messages_api("kimi/kimi-k2"));
        assert!(uses_anthropic_messages_api("hive/hive-2.1"));
        assert!(!uses_anthropic_messages_api("openrouter/anthropic/claude"));
        assert!(!uses_anthropic_messages_api("gpt-5.5"));
    }

    #[test]
    fn wire_model_strips_known_prefix_only() {
        assert_eq!(wire_model_name("anthropic/claude-opus"), "claude-opus");
        assert_eq!(wire_model_name("openrouter/z-ai/glm-5"), "z-ai/glm-5");
        assert_eq!(wire_model_name("gpt-5.5"), "gpt-5.5");
        assert_eq!(wire_model_name("weird/name"), "weird/name");
    }

    #[test]
    fn endpoints_tolerate_full_paths() {
        assert_eq!(
            openai_chat_endpoint("http://127.0.0.1:1/v1"),
            "http://127.0.0.1:1/v1/chat/completions"
        );
        assert_eq!(
            openai_chat_endpoint("http://127.0.0.1:1/v1/chat/completions"),
            "http://127.0.0.1:1/v1/chat/completions"
        );
        assert_eq!(
            openai_chat_endpoint("http://127.0.0.1:1"),
            "http://127.0.0.1:1/v1/chat/completions"
        );
        assert_eq!(
            anthropic_messages_endpoint("http://127.0.0.1:1"),
            "http://127.0.0.1:1/v1/messages"
        );
        assert_eq!(
            anthropic_messages_endpoint("http://127.0.0.1:1/v1"),
            "http://127.0.0.1:1/v1/messages"
        );
        assert_eq!(
            anthropic_messages_endpoint("http://127.0.0.1:1/v1/messages"),
            "http://127.0.0.1:1/v1/messages"
        );
    }

    #[test]
    fn resolve_base_prefers_configured_then_prefix() {
        assert_eq!(
            resolve_completion_api_base("claude-opus", Some("http://x/v1/")),
            "http://x/v1"
        );
        assert_eq!(
            resolve_completion_api_base("openrouter/z-ai/glm", None),
            OPENROUTER_API_BASE
        );
        assert_eq!(
            resolve_completion_api_base("claude-opus", None),
            ANTHROPIC_API_BASE
        );
        assert_eq!(
            resolve_completion_api_base("gpt-5.5", None),
            OPENAI_API_BASE
        );
        assert_eq!(
            resolve_completion_api_base("minimax/MiniMax-M2", None),
            MINIMAX_API_BASE
        );
        assert_eq!(
            resolve_completion_api_base("kimi/kimi-k2", None),
            KIMI_API_BASE
        );
    }

    #[test]
    fn bearer_auth_host_list_matches_upstream() {
        assert!(api_base_needs_bearer_auth("https://llm.open-hive.com"));
        assert!(api_base_needs_bearer_auth("http://127.0.0.1:8890"));
        assert!(!api_base_needs_bearer_auth("https://api.anthropic.com"));
    }
}
