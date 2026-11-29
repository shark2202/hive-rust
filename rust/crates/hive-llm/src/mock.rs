//! Scriptable mock LLM provider for tests and structural validation.
//!
//! Trace: RT-02. Upstream: `framework/llm/mock.py`. Reference:
//! `go_hive/go-hive/internal/llm/mock.go`.
//!
//! Upstream has no `re`-free constraint, but this crate's dependency set does
//! not include the `regex` crate, so the three output-key patterns are parsed
//! by hand with the same precedence and acceptance rules. Scripted responses
//! are an additive test seam (Go has no equivalent); the default behaviour
//! remains the upstream prompt-derived mock text.

use std::collections::VecDeque;
use std::sync::{Mutex, MutexGuard};

use async_trait::async_trait;

use crate::error::LlmResult;
use crate::provider::{CompletionRequest, LlmProvider, LlmResponse, merged_system_prompt};
use crate::stream_events::StreamEvent;

/// Default mock model name.
pub const DEFAULT_MOCK_MODEL: &str = "mock-model";
/// Plain-text mock response.
pub const MOCK_PLAIN_TEXT: &str = "This is a mock response for testing purposes.";

/// Mock provider with an optional FIFO of scripted responses.
#[derive(Debug)]
pub struct MockProvider {
    model: String,
    scripts: Mutex<VecDeque<LlmResponse>>,
}

impl Default for MockProvider {
    fn default() -> Self {
        Self::with_model(DEFAULT_MOCK_MODEL)
    }
}

impl MockProvider {
    /// A provider reporting `mock-model`.
    pub fn new() -> Self {
        Self::default()
    }

    /// A provider reporting `model` (empty falls back to `mock-model`).
    pub fn with_model(model: impl Into<String>) -> Self {
        let model = model.into();
        Self {
            model: if model.is_empty() {
                DEFAULT_MOCK_MODEL.to_string()
            } else {
                model
            },
            scripts: Mutex::new(VecDeque::new()),
        }
    }

    /// A provider that yields `scripts` in order before falling back to the
    /// prompt-derived mock response.
    pub fn with_scripts(model: impl Into<String>, scripts: Vec<LlmResponse>) -> Self {
        let provider = Self::with_model(model);
        provider.scripts.lock().unwrap().extend(scripts);
        provider
    }

    /// Queue one scripted response.
    pub fn push_script(&self, response: LlmResponse) {
        self.lock_scripts().push_back(response);
    }

    /// Number of scripted responses still queued.
    pub fn queued_scripts(&self) -> usize {
        self.lock_scripts().len()
    }

    fn lock_scripts(&self) -> MutexGuard<'_, VecDeque<LlmResponse>> {
        // Poisoning only means a prior panic; the queue is still usable.
        self.scripts
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn next_script(&self) -> Option<LlmResponse> {
        self.lock_scripts().pop_front()
    }

    /// Extract expected output keys from a system prompt.
    ///
    /// Parity: `mock.py::MockLLMProvider._extract_output_keys`.
    pub fn extract_output_keys(&self, system: &str) -> Vec<String> {
        extract_output_keys(system)
    }

    /// Generate the mock response for a prompt/mode pair.
    ///
    /// Parity: `mock.py::MockLLMProvider._generate_mock_response`.
    pub fn generate_mock_response(&self, system: &str, json_mode: bool) -> String {
        if !json_mode {
            return MOCK_PLAIN_TEXT.to_string();
        }
        let keys = self.extract_output_keys(system);
        if keys.is_empty() {
            ordered_json(&["result".to_string()])
        } else {
            ordered_json(&keys)
        }
    }

    fn default_response(&self, request: &CompletionRequest, json_mode: bool) -> LlmResponse {
        let system = merged_system_prompt(
            &request.system,
            request.system_dynamic_suffix.as_deref().unwrap_or_default(),
        );
        LlmResponse {
            content: self.generate_mock_response(&system, json_mode),
            model: self.model.clone(),
            stop_reason: "mock_complete".to_string(),
            ..LlmResponse::default()
        }
    }
}

#[async_trait]
impl LlmProvider for MockProvider {
    fn model_name(&self) -> &str {
        &self.model
    }

    fn complete(&self, request: CompletionRequest) -> LlmResult<LlmResponse> {
        if let Some(script) = self.next_script() {
            return Ok(script);
        }
        Ok(self.default_response(&request, request.json_mode))
    }

    async fn stream(&self, request: CompletionRequest) -> LlmResult<Vec<StreamEvent>> {
        // Upstream `MockLLMProvider.stream` always generates the plain-text
        // mock (`json_mode=False`), regardless of the request's json_mode.
        let response = self
            .next_script()
            .unwrap_or_else(|| self.default_response(&request, false));
        let mut events = Vec::new();
        let mut accumulated = String::new();
        for (index, word) in response.content.split(' ').enumerate() {
            let chunk = if index == 0 {
                word.to_string()
            } else {
                format!(" {word}")
            };
            accumulated.push_str(&chunk);
            events.push(StreamEvent::TextDelta {
                content: chunk,
                snapshot: accumulated.clone(),
            });
        }
        events.push(StreamEvent::TextEnd {
            full_text: accumulated,
        });
        events.push(StreamEvent::Finish {
            stop_reason: response.stop_reason,
            input_tokens: response.input_tokens,
            output_tokens: response.output_tokens,
            cached_tokens: response.cached_tokens,
            cache_creation_tokens: response.cache_creation_tokens,
            cost_usd: response.cost_usd,
            credits: response.credits,
            model: response.model,
            thinking_blocks: Vec::new(),
            reasoning_content: String::new(),
        });
        Ok(events)
    }
}

/// Case-insensitive ASCII search at character boundaries.
fn find_ascii_ci(haystack: &str, needle: &str) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    let bytes = haystack.as_bytes();
    let needle = needle.as_bytes();
    let last = bytes.len().checked_sub(needle.len())?;
    for index in 0..=last {
        if !haystack.is_char_boundary(index) {
            continue;
        }
        if let Some(window) = bytes.get(index..index + needle.len())
            && window.eq_ignore_ascii_case(needle)
        {
            return Some(index);
        }
    }
    None
}

/// Pattern 1: `output_keys: [key1, key2]` (first `]`, no newline inside).
fn bracket_output_keys(system: &str) -> Option<Vec<String>> {
    let start = find_ascii_ci(system, "output_keys:")? + "output_keys:".len();
    let rest = system[start..].trim_start();
    let rest = rest.strip_prefix('[')?;
    let end = rest.find(']')?;
    let inner = &rest[..end];
    if inner.contains('\n') {
        return None;
    }
    Some(
        inner
            .split(',')
            .map(|key| key.trim().trim_matches(['\'', '"']).to_string())
            .collect(),
    )
}

/// Pattern 2: `keys: key1, key2` or `with keys: key1, key2`.
fn phrase_output_keys(system: &str) -> Option<Vec<String>> {
    let mut best: Option<(usize, usize)> = None;
    for needle in ["keys:", "with keys:"] {
        if let Some(position) = find_ascii_ci(system, needle) {
            let end = position + needle.len();
            if best.is_none_or(|(best_position, _)| position < best_position) {
                best = Some((position, end));
            }
        }
    }
    let (_, end) = best?;
    let mut captured = String::new();
    let mut chars = system[end..].chars().peekable();
    while chars.peek().is_some_and(|ch| ch.is_whitespace()) {
        chars.next();
    }
    while let Some(&ch) = chars.peek() {
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == ',' || ch.is_whitespace() {
            captured.push(ch);
            chars.next();
        } else {
            break;
        }
    }
    Some(
        captured
            .split(',')
            .map(str::trim)
            .filter(|key| !key.is_empty())
            .map(str::to_string)
            .collect(),
    )
}

/// Every `"name":` occurrence (scan order), used by pattern 3.
fn schema_key_matches(system: &str) -> Vec<(usize, String)> {
    let bytes = system.as_bytes();
    let mut matches = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'"' {
            let start = index + 1;
            let mut end = start;
            while end < bytes.len() && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_') {
                end += 1;
            }
            if end > start && end < bytes.len() && bytes[end] == b'"' {
                let colon = end + 1;
                if colon < bytes.len() && bytes[colon] == b':' {
                    matches.push((index, system[start..end].to_string()));
                    index = colon + 1;
                    continue;
                }
            }
        }
        index += 1;
    }
    matches
}

/// Pattern 3: keys from a JSON-like snippet, deduplicated in first-seen order.
fn schema_output_keys(system: &str) -> Option<Vec<String>> {
    let matches = schema_key_matches(system);
    let anchored = matches.iter().any(|(position, _)| {
        system[..*position]
            .rfind('{')
            .is_some_and(|open| !system[open..*position].contains('}'))
    });
    if !anchored {
        return None;
    }
    let mut seen = std::collections::HashSet::new();
    let mut keys = Vec::new();
    for (_, key) in matches {
        if seen.insert(key.clone()) {
            keys.push(key);
        }
    }
    Some(keys)
}

fn extract_output_keys(system: &str) -> Vec<String> {
    if let Some(keys) = bracket_output_keys(system) {
        return keys;
    }
    if let Some(keys) = phrase_output_keys(system) {
        return keys;
    }
    schema_output_keys(system).unwrap_or_default()
}

fn ordered_json(keys: &[String]) -> String {
    let mut output = String::from("{\n");
    for (index, key) in keys.iter().enumerate() {
        output.push_str("  ");
        output.push_str(&json_string(key));
        output.push_str(": ");
        output.push_str(&json_string(&format!("mock_{key}_value")));
        if index + 1 != keys.len() {
            output.push(',');
        }
        output.push('\n');
    }
    output.push('}');
    output
}

fn json_string(value: &str) -> String {
    // INFALLIBLE: serializing a Rust string to JSON cannot fail.
    serde_json::to_string(&serde_json::Value::String(value.to_string()))
        .expect("serializing a string cannot fail")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::CompletionRequest;
    use serde_json::json;

    // Parity: core/tests/test_litellm_provider.py::test_mock_provider_acomplete
    #[test]
    fn acomplete_returns_non_empty_content_and_model() {
        let provider = MockProvider::new();
        let response = block_on(provider.acomplete(CompletionRequest {
            messages: vec![json!({"role": "user", "content": "test"})
                .as_object()
                .unwrap()
                .clone()],
            system: "Be helpful.".into(),
            ..CompletionRequest::default()
        }))
        .unwrap();
        assert!(!response.content.is_empty());
        assert_eq!(response.model, "mock-model");
    }

    // Parity-exempt: no Python test module covers MockLLMProvider's internals.
    #[test]
    fn complete_plain_text_shape() {
        let provider = MockProvider::with_model("mock-model");
        let response = provider.complete(CompletionRequest::default()).unwrap();
        assert_eq!(
            response,
            LlmResponse {
                content: MOCK_PLAIN_TEXT.into(),
                model: "mock-model".into(),
                stop_reason: "mock_complete".into(),
                ..LlmResponse::default()
            }
        );
    }

    // Parity-exempt: see `complete_plain_text_shape`.
    #[test]
    fn json_mode_fallback() {
        let provider = MockProvider::new();
        assert_eq!(
            provider.generate_mock_response("Be helpful.", true),
            "{\n  \"result\": \"mock_result_value\"\n}"
        );
    }

    // Parity-exempt: see `complete_plain_text_shape`.
    #[test]
    fn extracts_bracket_output_keys() {
        let provider = MockProvider::new();
        let system = r#"output_keys: [ "name" , 'age' ]"#;
        assert_eq!(provider.extract_output_keys(system), ["name", "age"]);
        assert_eq!(
            provider.generate_mock_response(system, true),
            "{\n  \"name\": \"mock_name_value\",\n  \"age\": \"mock_age_value\"\n}"
        );
    }

    // Parity-exempt: see `complete_plain_text_shape`.
    #[test]
    fn extracts_phrase_keys() {
        let provider = MockProvider::new();
        let system = "Generate JSON with keys: name, age";
        assert_eq!(provider.extract_output_keys(system), ["name", "age"]);
    }

    // Parity-exempt: see `complete_plain_text_shape`.
    #[test]
    fn extracts_schema_keys() {
        let provider = MockProvider::new();
        let system = r#"Return {"alpha": 1, "beta": "x"}"#;
        assert_eq!(provider.extract_output_keys(system), ["alpha", "beta"]);
    }

    // Parity-exempt: see `complete_plain_text_shape`.
    #[test]
    fn output_keys_bracket_pattern_wins() {
        let provider = MockProvider::new();
        let system = "output_keys: [first]\nkeys: second";
        assert_eq!(provider.extract_output_keys(system), ["first"]);
    }

    // Parity-exempt: see `complete_plain_text_shape`.
    #[test]
    fn empty_bracket_list_keeps_empty_key() {
        let provider = MockProvider::new();
        assert_eq!(provider.extract_output_keys("output_keys: []"), [""]);
        assert_eq!(
            provider.generate_mock_response("output_keys: []", true),
            "{\n  \"\": \"mock__value\"\n}"
        );
    }

    // Parity-exempt: see `complete_plain_text_shape`.
    #[test]
    fn schema_pattern_requires_a_braced_anchor() {
        let provider = MockProvider::new();
        assert!(
            provider
                .extract_output_keys(r#"no braces "key": 1"#)
                .is_empty()
        );
        assert_eq!(
            provider.extract_output_keys(r#"{"k": 1} then "other": 2"#),
            ["k", "other"]
        );
    }

    // Parity-exempt: see `complete_plain_text_shape`.
    #[test]
    fn streams_word_by_word_with_snapshots() {
        let provider = MockProvider::with_model("mock-model");
        let events = block_on(provider.stream(CompletionRequest::default())).unwrap();
        let words: Vec<&str> = MOCK_PLAIN_TEXT.split(' ').collect();
        assert_eq!(events.len(), words.len() + 2);
        let mut accumulated = String::new();
        for (index, word) in words.iter().enumerate() {
            let expected = if index == 0 {
                (*word).to_string()
            } else {
                format!(" {word}")
            };
            accumulated.push_str(&expected);
            assert_eq!(
                events[index],
                StreamEvent::text_delta(&expected, &accumulated)
            );
        }
        assert_eq!(events[words.len()], StreamEvent::text_end(&accumulated));
        match &events[words.len() + 1] {
            StreamEvent::Finish {
                stop_reason, model, ..
            } => {
                assert_eq!(stop_reason, "mock_complete");
                assert_eq!(model, "mock-model");
            }
            other => panic!("unexpected finish: {other:?}"),
        }
    }

    // Parity: mock.py::MockLLMProvider.stream ignores the request's json_mode
    // and always streams the plain-text mock.
    #[test]
    fn stream_ignores_json_mode_like_upstream() {
        let provider = MockProvider::new();
        let events = block_on(provider.stream(CompletionRequest {
            json_mode: true,
            ..CompletionRequest::default()
        }))
        .unwrap();
        let streamed: String = events
            .iter()
            .filter_map(|event| match event {
                StreamEvent::TextDelta { content, .. } => Some(content.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(streamed, MOCK_PLAIN_TEXT);
    }

    // Parity-exempt: see `complete_plain_text_shape`.
    #[test]
    fn dynamic_suffix_is_appended() {
        let provider = MockProvider::new();
        let response = provider
            .complete(CompletionRequest {
                system: "output_keys: [name]".into(),
                system_dynamic_suffix: Some("keys: age".into()),
                json_mode: true,
                ..CompletionRequest::default()
            })
            .unwrap();
        assert_eq!(response.content, "{\n  \"name\": \"mock_name_value\"\n}");
        let response = provider
            .complete(CompletionRequest {
                system_dynamic_suffix: Some("output_keys: [solo]".into()),
                json_mode: true,
                ..CompletionRequest::default()
            })
            .unwrap();
        assert_eq!(response.content, "{\n  \"solo\": \"mock_solo_value\"\n}");
    }

    // Parity-exempt: see `complete_plain_text_shape`.
    #[test]
    fn default_model_ignores_empty_override() {
        assert_eq!(MockProvider::with_model("").model_name(), "mock-model");
        assert_eq!(MockProvider::with_model("custom").model_name(), "custom");
        assert_eq!(MockProvider::default().model_name(), "mock-model");
    }

    // Parity-exempt: scriptable responses are a Rust test seam (upstream mock
    // has no queue); they must not disturb the default generation path.
    #[test]
    fn scripted_responses_are_returned_in_order_then_fallback() {
        let provider = MockProvider::with_scripts(
            "scripted",
            vec![
                LlmResponse {
                    content: "first".into(),
                    model: "scripted".into(),
                    stop_reason: "stop".into(),
                    ..LlmResponse::default()
                },
                LlmResponse {
                    content: "second".into(),
                    model: "scripted".into(),
                    stop_reason: "stop".into(),
                    ..LlmResponse::default()
                },
            ],
        );
        assert_eq!(provider.queued_scripts(), 2);
        assert_eq!(
            provider
                .complete(CompletionRequest::default())
                .unwrap()
                .content,
            "first"
        );
        assert_eq!(
            provider
                .complete(CompletionRequest::default())
                .unwrap()
                .content,
            "second"
        );
        assert_eq!(provider.queued_scripts(), 0);
        assert_eq!(
            provider
                .complete(CompletionRequest::default())
                .unwrap()
                .content,
            MOCK_PLAIN_TEXT
        );

        provider.push_script(LlmResponse::new("third", "scripted"));
        assert_eq!(
            provider
                .complete(CompletionRequest::default())
                .unwrap()
                .content,
            "third"
        );
    }

    // Parity-exempt: see `scripted_responses_are_returned_in_order_then_fallback`.
    #[test]
    fn scripted_stream_echoes_script_content() {
        let provider = MockProvider::with_scripts(
            "scripted",
            vec![LlmResponse {
                content: "one two".into(),
                model: "scripted".into(),
                stop_reason: "done".into(),
                input_tokens: 4,
                output_tokens: 2,
                ..LlmResponse::default()
            }],
        );
        let events = block_on(provider.stream(CompletionRequest::default())).unwrap();
        assert_eq!(events[0], StreamEvent::text_delta("one", "one"));
        assert_eq!(events[1], StreamEvent::text_delta(" two", "one two"));
        assert_eq!(events[2], StreamEvent::text_end("one two"));
        match &events[3] {
            StreamEvent::Finish {
                stop_reason,
                input_tokens,
                output_tokens,
                model,
                ..
            } => {
                assert_eq!(stop_reason, "done");
                assert_eq!((*input_tokens, *output_tokens), (4, 2));
                assert_eq!(model, "scripted");
            }
            other => panic!("unexpected finish: {other:?}"),
        }
    }

    /// Minimal block-on for the async trait call without pulling a runtime.
    ///
    /// The mock provider never awaits I/O, so every future here is immediately
    /// ready; polling once is enough.
    fn block_on<F: std::future::Future>(future: F) -> F::Output {
        use std::task::{Context, Poll, Waker};

        let mut context = Context::from_waker(Waker::noop());
        let mut future = Box::pin(future);
        match future.as_mut().poll(&mut context) {
            Poll::Ready(output) => output,
            Poll::Pending => panic!("mock provider future should be ready immediately"),
        }
    }
}
