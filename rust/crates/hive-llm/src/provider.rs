//! Provider models, the `LlmProvider` trait, and pure routing helpers.
//!
//! Trace: RT-02. Upstream: `framework/llm/provider.py` and the model-routing
//! helpers in `framework/llm/litellm.py`. Reference:
//! `go_hive/go-hive/internal/llm/provider.go` (routing helpers only).
//!
//! No transport lives here: `complete` is a synchronous provider contract and
//! `acomplete`/`stream` are default implementations, exactly like upstream.
//! Real HTTP streaming is RT-03; for the pure core `stream` materialises the
//! default event sequence into a `Vec` so callers see the same events in the
//! same order without a runtime stream dependency.

use async_trait::async_trait;
use serde_json::{Map, Value};

use crate::error::LlmResult;
use crate::stream_events::StreamEvent;

/// Upstream `framework.llm.provider.LLMResponse`.
#[derive(Clone, Debug, PartialEq)]
pub struct LlmResponse {
    pub content: String,
    pub model: String,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cached_tokens: i64,
    pub cache_creation_tokens: i64,
    pub cost_usd: f64,
    pub credits: Option<f64>,
    pub stop_reason: String,
    pub raw_response: Option<Value>,
}

impl Default for LlmResponse {
    fn default() -> Self {
        Self {
            content: String::new(),
            model: String::new(),
            input_tokens: 0,
            output_tokens: 0,
            cached_tokens: 0,
            cache_creation_tokens: 0,
            cost_usd: 0.0,
            credits: None,
            stop_reason: String::new(),
            raw_response: None,
        }
    }
}

impl LlmResponse {
    /// A response with just content and model (other fields default).
    pub fn new(content: impl Into<String>, model: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            model: model.into(),
            ..Self::default()
        }
    }

    /// The default `LLMProvider.stream` event sequence from one response.
    ///
    /// Parity: `provider.py::LLMProvider.stream` (synthetic
    /// `TextDeltaEvent` / `TextEndEvent` / `FinishEvent`).
    pub fn into_stream_events(self) -> Vec<StreamEvent> {
        let content = self.content;
        vec![
            StreamEvent::TextDelta {
                content: content.clone(),
                snapshot: content.clone(),
            },
            StreamEvent::TextEnd { full_text: content },
            StreamEvent::Finish {
                stop_reason: self.stop_reason,
                input_tokens: self.input_tokens,
                output_tokens: self.output_tokens,
                cached_tokens: self.cached_tokens,
                cache_creation_tokens: self.cache_creation_tokens,
                cost_usd: self.cost_usd,
                credits: self.credits,
                model: self.model,
                thinking_blocks: Vec::new(),
                reasoning_content: String::new(),
            },
        ]
    }
}

/// A tool the LLM can use.
#[derive(Clone, Debug, PartialEq)]
pub struct Tool {
    pub name: String,
    pub description: String,
    pub parameters: Map<String, Value>,
    /// The tool may return image content in its result.
    pub produces_image: bool,
    /// Safe to run concurrently with other safe-flagged tools in one turn.
    pub concurrency_safe: bool,
}

impl Tool {
    pub fn new(name: impl Into<String>, description: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            description: description.into(),
            parameters: Map::new(),
            produces_image: false,
            concurrency_safe: false,
        }
    }

    pub fn with_produces_image(mut self, produces_image: bool) -> Self {
        self.produces_image = produces_image;
        self
    }
}

/// A tool call requested by the LLM.
#[derive(Clone, Debug, PartialEq)]
pub struct ToolUse {
    pub id: String,
    pub name: String,
    pub input: Map<String, Value>,
}

/// Result of executing a tool.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ToolResult {
    pub tool_use_id: String,
    pub content: String,
    pub is_error: bool,
    pub image_content: Option<Vec<Map<String, Value>>>,
    /// Marks an activated skill body, protected from pruning.
    pub is_skill_content: bool,
    /// Absolute path to the on-disk spill file, when one was written.
    pub spillover_path: Option<String>,
}

/// One completion request (the Python keyword arguments as a struct).
#[derive(Clone, Debug, Default)]
pub struct CompletionRequest {
    /// Conversation history `[{role, content}]`.
    pub messages: Vec<Map<String, Value>>,
    pub system: String,
    pub tools: Option<Vec<Tool>>,
    pub max_tokens: Option<i64>,
    pub response_format: Option<Map<String, Value>>,
    pub json_mode: bool,
    pub max_retries: Option<i64>,
    pub system_dynamic_suffix: Option<String>,
}

/// Pluggable LLM backend.
///
/// Parity: `provider.py::LLMProvider`. `complete` is the required synchronous
/// contract; `acomplete` and `stream` are the upstream defaults.
#[async_trait]
pub trait LlmProvider: Send + Sync {
    /// Model name reported by the provider.
    fn model_name(&self) -> &str;

    /// Generate a completion.
    fn complete(&self, request: CompletionRequest) -> LlmResult<LlmResponse>;

    /// Async completion. The default folds `system_dynamic_suffix` into
    /// `system` and delegates to [`LlmProvider::complete`].
    async fn acomplete(&self, mut request: CompletionRequest) -> LlmResult<LlmResponse> {
        request.system = merged_system_prompt(
            &request.system,
            request.system_dynamic_suffix.as_deref().unwrap_or_default(),
        );
        // Upstream `complete()` has no suffix parameter; clearing it prevents
        // a provider that folds the suffix itself from appending it twice.
        request.system_dynamic_suffix = None;
        self.complete(request)
    }

    /// Stream a completion as the default synthetic event sequence.
    async fn stream(&self, request: CompletionRequest) -> LlmResult<Vec<StreamEvent>> {
        let response = self.acomplete(request).await?;
        Ok(response.into_stream_events())
    }
}

/// Fold a per-turn dynamic suffix into the static system prompt.
///
/// Parity: `litellm.py::LiteLLMProvider.stream` (`system + "\n\n" + suffix`).
pub fn merged_system_prompt(system: &str, dynamic_suffix: &str) -> String {
    if dynamic_suffix.is_empty() {
        return system.to_string();
    }
    if system.is_empty() {
        return dynamic_suffix.to_string();
    }
    format!("{system}\n\n{dynamic_suffix}")
}

/// Go reference default when no model is configured.
pub const DEFAULT_MODEL: &str = "gpt-4o-mini";

/// MiniMax API base.
pub const MINIMAX_API_BASE: &str = "https://api.minimax.io/v1";
/// OpenRouter API base (shared with `hive-conf`).
pub const OPENROUTER_API_BASE: &str = hive_conf::OPENROUTER_API_BASE;
/// Kimi For Coding API base.
pub const KIMI_API_BASE: &str = "https://api.kimi.com/coding";
/// Hive managed LLM endpoint (`framework.config.HIVE_LLM_ENDPOINT`).
pub const HIVE_LLM_ENDPOINT: &str = "https://llm.open-hive.com";

/// Default API base implied by a model prefix, when one applies.
///
/// Parity: `litellm.py` model-prefix routing; reference
/// `go_hive/.../provider.go::DefaultAPIBaseForModel`.
pub fn default_api_base_for_model(model: &str) -> Option<&'static str> {
    let model = model.to_lowercase();
    if model.starts_with("minimax/") || model.starts_with("minimax-") {
        Some(MINIMAX_API_BASE)
    } else if model.starts_with("openrouter/") {
        Some(OPENROUTER_API_BASE)
    } else if model.starts_with("kimi/") {
        Some(KIMI_API_BASE)
    } else if model.starts_with("hive/") {
        Some(HIVE_LLM_ENDPOINT)
    } else {
        None
    }
}

/// Whether a model routes through MiniMax.
pub fn is_minimax_model(model: &str) -> bool {
    let model = model.to_lowercase();
    model.starts_with("minimax/") || model.starts_with("minimax-")
}

const LOCAL_MODEL_PREFIXES: &[&str] = &[
    "ollama/",
    "ollama_chat/",
    "vllm/",
    "lm_studio/",
    "llamacpp/",
];

/// Whether a model is served by a local runtime.
pub fn is_local_model(model: &str) -> bool {
    let model = model.to_lowercase();
    LOCAL_MODEL_PREFIXES
        .iter()
        .any(|prefix| model.starts_with(prefix))
}

/// Whether a model is an Ollama model.
pub fn is_ollama_model(model: &str) -> bool {
    model.starts_with("ollama/") || model.starts_with("ollama_chat/")
}

/// Map `ollama/<name>` to the chat-completions prefix `ollama_chat/<name>`.
pub fn ensure_ollama_chat_prefix(model: &str) -> String {
    match model.strip_prefix("ollama/") {
        Some(rest) => format!("ollama_chat/{rest}"),
        None => model.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // Parity: provider.py::LLMProvider.stream default event sequence.
    #[test]
    fn response_materialises_default_stream_sequence() {
        let response = LlmResponse {
            content: "hello".into(),
            model: "m".into(),
            input_tokens: 3,
            output_tokens: 4,
            cached_tokens: 1,
            cache_creation_tokens: 2,
            cost_usd: 0.25,
            credits: Some(5.0),
            stop_reason: "end_turn".into(),
            raw_response: None,
        };
        let events = response.into_stream_events();
        assert_eq!(events.len(), 3);
        assert_eq!(events[0], StreamEvent::text_delta("hello", "hello"));
        assert_eq!(events[1], StreamEvent::text_end("hello"));
        match &events[2] {
            StreamEvent::Finish {
                stop_reason,
                input_tokens,
                output_tokens,
                cached_tokens,
                cache_creation_tokens,
                cost_usd,
                credits,
                model,
                ..
            } => {
                assert_eq!(stop_reason, "end_turn");
                assert_eq!((*input_tokens, *output_tokens), (3, 4));
                assert_eq!((*cached_tokens, *cache_creation_tokens), (1, 2));
                assert_eq!(*cost_usd, 0.25);
                assert_eq!(*credits, Some(5.0));
                assert_eq!(model, "m");
            }
            other => panic!("unexpected finish event: {other:?}"),
        }
    }

    // Parity: provider.py::LLMProvider.acomplete default (suffix join).
    #[test]
    fn merged_system_prompt_matches_upstream_join() {
        assert_eq!(merged_system_prompt("sys", ""), "sys");
        assert_eq!(merged_system_prompt("", "suffix"), "suffix");
        assert_eq!(merged_system_prompt("sys", "suffix"), "sys\n\nsuffix");
        assert_eq!(merged_system_prompt("", ""), "");
    }

    #[test]
    fn tool_defaults_match_provider_py() {
        let tool = Tool::new("read", "read a file");
        assert!(tool.parameters.is_empty());
        assert!(!tool.produces_image);
        assert!(!tool.concurrency_safe);
        assert!(tool.with_produces_image(true).produces_image);
        let result = ToolResult::default();
        assert_eq!(result.spillover_path, None);
        assert!(!result.is_skill_content);
        assert!(result.image_content.is_none());
    }

    #[test]
    fn tool_use_keeps_input_map() {
        let tool_use = ToolUse {
            id: "call_1".into(),
            name: "calc".into(),
            input: json!({"x": 1}).as_object().unwrap().clone(),
        };
        assert_eq!(tool_use.input["x"], 1);
    }

    // Parity: litellm.py model-prefix routing.
    #[test]
    fn default_api_base_routes_known_prefixes() {
        assert_eq!(
            default_api_base_for_model("minimax/MiniMax-M2.7"),
            Some(MINIMAX_API_BASE)
        );
        assert_eq!(
            default_api_base_for_model("MiniMax-M2.7"),
            Some(MINIMAX_API_BASE)
        );
        assert_eq!(
            default_api_base_for_model("openrouter/openai/gpt-5.4"),
            Some(OPENROUTER_API_BASE)
        );
        assert_eq!(
            default_api_base_for_model("kimi/kimi-k2.6"),
            Some(KIMI_API_BASE)
        );
        assert_eq!(
            default_api_base_for_model("hive/queen"),
            Some(HIVE_LLM_ENDPOINT)
        );
        assert_eq!(default_api_base_for_model("gpt-5.5"), None);
    }

    #[test]
    fn local_and_ollama_helpers_match_go_reference() {
        for model in [
            "ollama/llama",
            "ollama_chat/llama",
            "vllm/x",
            "lm_studio/x",
            "llamacpp/x",
        ] {
            assert!(is_local_model(model), "{model}");
        }
        assert!(!is_local_model("openai/gpt-5.4"));
        assert!(is_ollama_model("ollama/x"));
        assert!(is_ollama_model("ollama_chat/x"));
        assert!(!is_ollama_model("vllm/x"));
        assert_eq!(
            ensure_ollama_chat_prefix("ollama/llama3"),
            "ollama_chat/llama3"
        );
        assert_eq!(
            ensure_ollama_chat_prefix("ollama_chat/llama3"),
            "ollama_chat/llama3"
        );
        assert!(is_minimax_model("MINIMAX-M2.7"));
        assert!(!is_minimax_model("openai/gpt-5.5"));
    }

    struct StaticProvider;

    #[async_trait::async_trait]
    impl LlmProvider for StaticProvider {
        fn model_name(&self) -> &str {
            "static"
        }

        fn complete(&self, request: CompletionRequest) -> LlmResult<LlmResponse> {
            Ok(LlmResponse {
                content: format!("{}:{}", request.system, request.max_tokens.unwrap_or(-1)),
                model: "static".into(),
                stop_reason: "done".into(),
                ..LlmResponse::default()
            })
        }
    }

    // Parity: provider.py::LLMProvider.acomplete/stream defaults (suffix fold,
    // then synthetic text/end/finish events).
    #[test]
    fn default_acomplete_and_stream_fold_suffix() {
        let provider = StaticProvider;
        let events = block_on(provider.stream(CompletionRequest {
            system: "sys".into(),
            system_dynamic_suffix: Some("tail".into()),
            max_tokens: Some(7),
            ..CompletionRequest::default()
        }))
        .unwrap();
        assert_eq!(events.len(), 3);
        assert_eq!(
            events[0],
            StreamEvent::text_delta("sys\n\ntail:7", "sys\n\ntail:7")
        );
        assert_eq!(events[1], StreamEvent::text_end("sys\n\ntail:7"));
        match &events[2] {
            StreamEvent::Finish {
                stop_reason, model, ..
            } => {
                assert_eq!(stop_reason, "done");
                assert_eq!(model, "static");
            }
            other => panic!("unexpected finish: {other:?}"),
        }
    }

    fn block_on<F: std::future::Future>(future: F) -> F::Output {
        use std::task::{Context, Poll, Waker};

        let mut context = Context::from_waker(Waker::noop());
        let mut future = Box::pin(future);
        match future.as_mut().poll(&mut context) {
            Poll::Ready(output) => output,
            Poll::Pending => panic!("default provider future should be ready immediately"),
        }
    }
}
