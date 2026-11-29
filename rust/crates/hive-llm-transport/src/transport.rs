//! HTTP transport that chooses the wire protocol, executes requests, applies
//! retry policy and assembles completions.
//!
//! Trace: RT-03/RT-04. Parity: `framework/llm/litellm.py`
//! (`LiteLLMProvider.complete`/`stream`, retry loops) and Go
//! `internal/llm/{transport,complete,stream_openai,stream_anthropic}.go`.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt;
use reqwest::StatusCode;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use serde_json::{Map, Value};

use crate::DEFAULT_HTTP_TIMEOUT_SECS;
use crate::base_url::{
    anthropic_messages_endpoint, openai_chat_endpoint, resolve_completion_api_base,
    uses_anthropic_messages_api,
};
use crate::cost::{PricingTable, extract_cost};
use crate::error::{ProviderHttpError, TransportError};
use crate::headers::{content_type, response_headers_to_map};
use crate::request::{
    AnthropicBodyInput, OpenAIBodyInput, anthropic_request_body, anthropic_request_headers,
    openai_request_body, openai_request_headers,
};
use crate::response::{extract_error_message, parse_anthropic_response, parse_openai_response};
use crate::retry::{
    EMPTY_RESPONSE_MAX_RETRIES, EMPTY_STREAM_RETRY_DELAY_SECS, RATE_LIMIT_MAX_RETRIES, RetryPolicy,
    STREAM_TRANSIENT_MAX_RETRIES, Sleeper, TokioSleeper, classify_llm_error, compute_retry_delay,
    is_rate_limit_error, is_stream_transient_error,
};
use crate::stream::{
    AnthropicStreamConsumer, OpenAIStreamConsumer, SseDecoder, StreamParseOutcome, emit_stream_tail,
};
use crate::types::{Completion, CompletionRequest, StreamEvent};

/// Default model when the caller does not name one.
pub const DEFAULT_MODEL: &str = "gpt-4o-mini";

const MAX_RESPONSE_BODY_BYTES: usize = 32 << 20;
const MAX_ERROR_BODY_BYTES: usize = 1 << 20;
const MAX_ERROR_DETAIL_CHARS: usize = 400;

/// Transport configuration.
#[derive(Clone, Debug)]
pub struct TransportConfig {
    /// Model id (routing prefix included).
    pub model: String,
    /// API key; empty means unauthenticated.
    pub api_key: String,
    /// Configured base URL override.
    pub api_base: Option<String>,
    /// Headers applied to every request; request-level headers win.
    pub extra_headers: BTreeMap<String, String>,
    /// Body fields merged into OpenAI requests; request-level fields win.
    pub extra_body: Map<String, Value>,
    /// Treat Anthropic traffic as a Hive bearer-authenticated proxy.
    pub hive_proxy_auth: bool,
    /// Per-request timeout.
    pub timeout: Duration,
    /// Override for rate-limit retries (`None` = `RATE_LIMIT_MAX_RETRIES`).
    pub max_retries: Option<u32>,
    /// Curated pricing used when the provider reports no cost.
    pub pricing: PricingTable,
    /// Output budget for completions (`llm.aux_max_tokens`).
    pub default_aux_max_tokens: u32,
    /// Output budget for streams (`llm.max_tokens`).
    pub default_max_tokens: u32,
}

impl Default for TransportConfig {
    fn default() -> Self {
        Self {
            model: DEFAULT_MODEL.to_string(),
            api_key: String::new(),
            api_base: None,
            extra_headers: BTreeMap::new(),
            extra_body: Map::new(),
            hive_proxy_auth: false,
            timeout: Duration::from_secs(DEFAULT_HTTP_TIMEOUT_SECS),
            max_retries: None,
            pricing: PricingTable::new(),
            default_aux_max_tokens: crate::DEFAULT_AUX_MAX_TOKENS,
            default_max_tokens: crate::DEFAULT_MAX_TOKENS,
        }
    }
}

impl TransportConfig {
    /// Configuration for one model/key/base.
    pub fn new(model: impl Into<String>, api_key: impl Into<String>) -> Self {
        Self {
            model: model.into(),
            api_key: api_key.into(),
            ..Self::default()
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Protocol {
    OpenAi,
    Anthropic,
}

struct RequestParts {
    protocol: Protocol,
    endpoint: String,
    headers: BTreeMap<String, String>,
    body: Map<String, Value>,
}

#[derive(Debug)]
struct StreamFailure {
    error: TransportError,
    emitted: usize,
}

/// Retry counters threaded through the streaming loop.
#[derive(Clone, Copy, Debug, Default)]
struct StreamRetries {
    rate_limit: u32,
    transient: u32,
    empty: u32,
}

/// HTTP transport for one provider/model configuration.
pub struct Transport {
    client: reqwest::Client,
    config: TransportConfig,
    sleeper: Arc<dyn Sleeper>,
}

impl std::fmt::Debug for Transport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Transport")
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

impl Transport {
    /// Build a transport using the Tokio timer for retry backoff.
    pub fn new(config: TransportConfig) -> Result<Self, TransportError> {
        Ok(Self {
            client: build_client()?,
            config,
            sleeper: Arc::new(TokioSleeper),
        })
    }

    /// Build a transport with an injected sleeper (tests use a no-op).
    pub fn with_sleeper(
        config: TransportConfig,
        sleeper: Arc<dyn Sleeper>,
    ) -> Result<Self, TransportError> {
        Ok(Self {
            client: build_client()?,
            config,
            sleeper,
        })
    }

    /// Effective configuration.
    pub fn config(&self) -> &TransportConfig {
        &self.config
    }

    /// Non-streaming completion with upstream's rate-limit and empty-response
    /// retry policy.
    ///
    /// Parity: `litellm.py::_completion_with_rate_limit_retry`.
    pub async fn complete(
        &self,
        request: &CompletionRequest,
    ) -> Result<Completion, TransportError> {
        let retries = self.config.max_retries.unwrap_or(RATE_LIMIT_MAX_RETRIES);
        let empty_cap = retries.min(EMPTY_RESPONSE_MAX_RETRIES);
        let mut attempt = 0u32;
        loop {
            match self.complete_once(request).await {
                Ok(completion) => {
                    if completion_is_empty(&completion)
                        && last_conversation_role(&request.messages) != Some("assistant")
                        && attempt < empty_cap
                    {
                        let delay =
                            compute_retry_delay(attempt, None, RetryPolicy::default_policy());
                        self.sleeper.sleep(seconds(delay)).await;
                        attempt += 1;
                        continue;
                    }
                    return Ok(completion);
                }
                Err(error) => {
                    if is_rate_limit_error(&error) && attempt < retries {
                        let delay =
                            compute_retry_delay(attempt, Some(&error), RetryPolicy::jittered());
                        self.sleeper.sleep(seconds(delay)).await;
                        attempt += 1;
                        continue;
                    }
                    return Err(error);
                }
            }
        }
    }

    /// Streaming completion. Events are emitted in wire order; the returned
    /// completion is the same value the non-streaming path would produce.
    ///
    /// Parity: `litellm.py::LiteLLMProvider.stream`.
    pub async fn stream(
        &self,
        request: &CompletionRequest,
        emit: &mut dyn FnMut(StreamEvent),
    ) -> Result<Completion, TransportError> {
        let rate_limit_cap = self.config.max_retries.unwrap_or(RATE_LIMIT_MAX_RETRIES);
        let mut retries = StreamRetries::default();
        loop {
            let outcome = match self.stream_once(request, emit).await {
                Ok(outcome) => outcome,
                Err(failure) => {
                    if failure.error.status() == Some(429) && retries.rate_limit < rate_limit_cap {
                        let delay = compute_retry_delay(
                            retries.rate_limit,
                            Some(&failure.error),
                            RetryPolicy::jittered(),
                        );
                        self.sleeper.sleep(seconds(delay)).await;
                        retries.rate_limit += 1;
                        continue;
                    }
                    if is_stream_transient_error(&failure.error)
                        && failure.emitted == 0
                        && retries.transient < STREAM_TRANSIENT_MAX_RETRIES
                    {
                        let delay = compute_retry_delay(
                            retries.transient,
                            Some(&failure.error),
                            RetryPolicy::jittered(),
                        );
                        self.sleeper.sleep(seconds(delay)).await;
                        retries.transient += 1;
                        continue;
                    }
                    emit(stream_error_event(&failure.error));
                    return Err(failure.error);
                }
            };

            if outcome.empty && retries.empty < EMPTY_RESPONSE_MAX_RETRIES {
                self.sleeper
                    .sleep(seconds(EMPTY_STREAM_RETRY_DELAY_SECS))
                    .await;
                retries.empty += 1;
                continue;
            }
            let mut outcome = outcome;
            let cost = self.final_cost(&outcome.completion);
            if outcome.empty {
                outcome.completion.usage.cost_usd = cost;
                return Ok(outcome.completion);
            }
            emit_stream_tail(&mut outcome, cost, emit);
            return Ok(outcome.completion);
        }
    }

    async fn complete_once(
        &self,
        request: &CompletionRequest,
    ) -> Result<Completion, TransportError> {
        let parts = self.request_parts(request, false)?;
        let (status, headers, body) = self.execute(&parts).await?;
        if !status.is_success() {
            return Err(http_error(
                parts_label(parts.protocol),
                status,
                &headers,
                &body,
            ));
        }
        let payload: Value =
            serde_json::from_slice(&body).map_err(|error| TransportError::Decode {
                label: parts_label(parts.protocol).to_string(),
                detail: error.to_string(),
            })?;
        let mut completion = match parts.protocol {
            Protocol::OpenAi => parse_openai_response(&payload, &self.config.model)?,
            Protocol::Anthropic => parse_anthropic_response(&payload, &self.config.model)?,
        };
        completion.usage.cost_usd = self.final_cost_with(&completion, Some(&payload));
        Ok(completion)
    }

    async fn stream_once(
        &self,
        request: &CompletionRequest,
        emit: &mut dyn FnMut(StreamEvent),
    ) -> Result<StreamParseOutcome, StreamFailure> {
        let parts = self
            .request_parts(request, true)
            .map_err(|error| StreamFailure { error, emitted: 0 })?;
        let label = parts_label(parts.protocol);
        let response = self
            .send(&parts)
            .await
            .map_err(|error| StreamFailure { error, emitted: 0 })?;
        let status = response.status();
        if !status.is_success() {
            let headers = response.headers().clone();
            let body = read_limited(response, MAX_ERROR_BODY_BYTES)
                .await
                .map_err(|source| StreamFailure {
                    error: TransportError::Request {
                        label: label.to_string(),
                        source,
                    },
                    emitted: 0,
                })?;
            return Err(StreamFailure {
                error: http_error(label, status, &headers, &body),
                emitted: 0,
            });
        }

        let is_sse = content_type(response.headers()).contains("text/event-stream");
        if is_sse {
            return match parts.protocol {
                Protocol::OpenAi => {
                    self.consume_openai_sse(response, &self.config.model, emit)
                        .await
                }
                Protocol::Anthropic => {
                    self.consume_anthropic_sse(response, &self.config.model, emit)
                        .await
                }
            };
        }

        let body = read_limited(response, MAX_RESPONSE_BODY_BYTES)
            .await
            .map_err(|source| StreamFailure {
                error: TransportError::Request {
                    label: label.to_string(),
                    source,
                },
                emitted: 0,
            })?;
        if body.trim_ascii_start().starts_with(b"data:") {
            let text = String::from_utf8_lossy(&body).to_string();
            return match parts.protocol {
                Protocol::OpenAi => parse_sse_with(OpenAiProtocol, &text, &self.config.model, emit),
                Protocol::Anthropic => {
                    parse_sse_with(AnthropicProtocol, &text, &self.config.model, emit)
                }
            };
        }
        self.non_stream_fallback(parts.protocol, &body, emit)
    }

    fn non_stream_fallback(
        &self,
        protocol: Protocol,
        body: &[u8],
        emit: &mut dyn FnMut(StreamEvent),
    ) -> Result<StreamParseOutcome, StreamFailure> {
        let label = parts_label(protocol);
        let payload: Value = serde_json::from_slice(body).map_err(|error| StreamFailure {
            error: TransportError::Decode {
                label: label.to_string(),
                detail: error.to_string(),
            },
            emitted: 0,
        })?;
        let completion = match protocol {
            Protocol::OpenAi => parse_openai_response(&payload, &self.config.model),
            Protocol::Anthropic => parse_anthropic_response(&payload, &self.config.model),
        }
        .map_err(|error| StreamFailure { error, emitted: 0 })?;
        if completion.content.is_empty()
            && completion.tool_calls.is_empty()
            && completion.stop_reason.is_empty()
        {
            return Err(StreamFailure {
                error: TransportError::Decode {
                    label: label.to_string(),
                    detail: "response is not server-sent events".to_string(),
                },
                emitted: 0,
            });
        }
        let mut emitted = 0;
        if !completion.content.is_empty() {
            emit(StreamEvent::TextDelta {
                content: completion.content.clone(),
                snapshot: completion.content.clone(),
            });
            emitted += 1;
        }
        let empty = completion.content.is_empty()
            && completion.tool_calls.is_empty()
            && completion.stop_reason != "length";
        Ok(StreamParseOutcome {
            completion,
            emitted,
            suppress_finish: false,
            empty,
        })
    }

    async fn consume_openai_sse(
        &self,
        response: reqwest::Response,
        requested_model: &str,
        emit: &mut dyn FnMut(StreamEvent),
    ) -> Result<StreamParseOutcome, StreamFailure> {
        let counter = Cell::new(0usize);
        let mut consumer = OpenAIStreamConsumer::new(requested_model);
        let mut decoder = SseDecoder::new();
        let mut stream = response.bytes_stream();
        let mut done = false;
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|source| StreamFailure {
                error: TransportError::Request {
                    label: "openai stream".to_string(),
                    source,
                },
                emitted: counter.get(),
            })?;
            for frame in decoder.push(&chunk) {
                push_openai(&mut consumer, &frame, emit, &counter)?;
                if frame.data.trim() == "[DONE]" {
                    done = true;
                    break;
                }
            }
            if done {
                break;
            }
        }
        if !done {
            for frame in decoder.finish() {
                push_openai(&mut consumer, &frame, emit, &counter)?;
            }
        }
        let mut emitted = counter.get();
        let mut outcome = consumer.finish(emit, &mut emitted);
        outcome.emitted = emitted;
        Ok(outcome)
    }

    async fn consume_anthropic_sse(
        &self,
        response: reqwest::Response,
        requested_model: &str,
        emit: &mut dyn FnMut(StreamEvent),
    ) -> Result<StreamParseOutcome, StreamFailure> {
        let counter = Cell::new(0usize);
        let mut consumer = AnthropicStreamConsumer::new(requested_model);
        let mut decoder = SseDecoder::new();
        let mut stream = response.bytes_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|source| StreamFailure {
                error: TransportError::Request {
                    label: "anthropic stream".to_string(),
                    source,
                },
                emitted: counter.get(),
            })?;
            for frame in decoder.push(&chunk) {
                push_anthropic(&mut consumer, &frame, emit, &counter)?;
            }
        }
        for frame in decoder.finish() {
            push_anthropic(&mut consumer, &frame, emit, &counter)?;
        }
        let mut outcome = consumer.finish();
        outcome.emitted = counter.get();
        Ok(outcome)
    }

    fn request_parts(
        &self,
        request: &CompletionRequest,
        stream: bool,
    ) -> Result<RequestParts, TransportError> {
        let request = self.merged_request(request);
        let model = self.config.model.as_str();
        let base = resolve_completion_api_base(model, self.config.api_base.as_deref());

        if uses_anthropic_messages_api(model) {
            let default_max_tokens = if stream {
                self.config.default_max_tokens
            } else {
                self.config.default_aux_max_tokens
            };
            let mut body = anthropic_request_body(AnthropicBodyInput {
                model,
                request: &request,
                default_max_tokens,
            })?;
            if stream {
                body.insert("stream".into(), Value::Bool(true));
            }
            let headers = anthropic_request_headers(
                &base,
                &self.config.api_key,
                self.config.hive_proxy_auth,
                &request.extra_headers,
            );
            return Ok(RequestParts {
                protocol: Protocol::Anthropic,
                endpoint: anthropic_messages_endpoint(&base),
                headers,
                body,
            });
        }

        let default_max_tokens = if stream {
            self.config.default_max_tokens
        } else {
            self.config.default_aux_max_tokens
        };
        let mut body = openai_request_body(OpenAIBodyInput {
            model,
            request: &request,
            default_max_tokens,
        });
        if stream {
            body.insert("stream".into(), Value::Bool(true));
            body.insert(
                "stream_options".into(),
                serde_json::json!({"include_usage": true}),
            );
            if let Some(Value::Array(tools)) = body.get("tools")
                && !tools.is_empty()
            {
                body.entry("parallel_tool_calls")
                    .or_insert(Value::Bool(true));
            }
        }
        let headers = openai_request_headers(&self.config.api_key, &request.extra_headers);
        Ok(RequestParts {
            protocol: Protocol::OpenAi,
            endpoint: openai_chat_endpoint(&base),
            headers,
            body,
        })
    }

    fn merged_request(&self, request: &CompletionRequest) -> CompletionRequest {
        let mut merged = request.clone();
        if !self.config.extra_headers.is_empty() {
            let mut headers = self.config.extra_headers.clone();
            for (key, value) in &request.extra_headers {
                headers.insert(key.clone(), value.clone());
            }
            merged.extra_headers = headers;
        }
        if !self.config.extra_body.is_empty() {
            let mut body = self.config.extra_body.clone();
            for (key, value) in &request.extra_body {
                body.insert(key.clone(), value.clone());
            }
            merged.extra_body = body;
        }
        merged
    }

    async fn execute(
        &self,
        parts: &RequestParts,
    ) -> Result<(StatusCode, HeaderMap, Vec<u8>), TransportError> {
        let response = self.send(parts).await?;
        let status = response.status();
        let headers = response.headers().clone();
        let body = read_limited(response, MAX_RESPONSE_BODY_BYTES)
            .await
            .map_err(|source| TransportError::Request {
                label: parts_label(parts.protocol).to_string(),
                source,
            })?;
        Ok((status, headers, body))
    }

    async fn send(&self, parts: &RequestParts) -> Result<reqwest::Response, TransportError> {
        let headers = to_header_map(&parts.headers)?;
        self.client
            .post(&parts.endpoint)
            .timeout(self.config.timeout)
            .headers(headers)
            .json(&parts.body)
            .send()
            .await
            .map_err(|source| TransportError::Request {
                label: parts_label(parts.protocol).to_string(),
                source,
            })
    }

    fn final_cost(&self, completion: &Completion) -> f64 {
        extract_cost(
            &completion.usage,
            None,
            &completion.model,
            &self.config.pricing,
        )
    }

    fn final_cost_with(&self, completion: &Completion, payload: Option<&Value>) -> f64 {
        let hidden = payload.and_then(hidden_response_cost);
        extract_cost(
            &completion.usage,
            hidden,
            &completion.model,
            &self.config.pricing,
        )
    }
}

fn build_client() -> Result<reqwest::Client, TransportError> {
    reqwest::Client::builder()
        .build()
        .map_err(|source| TransportError::Request {
            label: "client".to_string(),
            source,
        })
}

fn parts_label(protocol: Protocol) -> &'static str {
    match protocol {
        Protocol::OpenAi => "openai",
        Protocol::Anthropic => "anthropic",
    }
}

fn seconds(delay: f64) -> Duration {
    if delay.is_finite() && delay > 0.0 {
        Duration::from_secs_f64(delay)
    } else {
        Duration::ZERO
    }
}

fn completion_is_empty(completion: &Completion) -> bool {
    completion.content.is_empty()
        && completion.tool_calls.is_empty()
        && completion.stop_reason != "length"
}

fn last_conversation_role(messages: &[Map<String, Value>]) -> Option<&str> {
    for message in messages.iter().rev() {
        let role = message.get("role").and_then(Value::as_str)?;
        if role != "system" {
            return Some(role);
        }
    }
    None
}

fn hidden_response_cost(payload: &Value) -> Option<f64> {
    for container in ["_hidden_params", "hidden_params"] {
        if let Some(cost) = payload
            .get(container)
            .and_then(|hidden| hidden.get("response_cost"))
            .and_then(Value::as_f64)
            && cost > 0.0
        {
            return Some(cost);
        }
    }
    None
}

fn http_error(label: &str, status: StatusCode, headers: &HeaderMap, body: &[u8]) -> TransportError {
    let text = String::from_utf8_lossy(body);
    let mut detail = extract_error_message(&text);
    if detail.is_empty() {
        detail = text.trim().chars().take(MAX_ERROR_DETAIL_CHARS).collect();
    } else {
        detail = detail.chars().take(MAX_ERROR_DETAIL_CHARS).collect();
    }
    TransportError::Http(ProviderHttpError {
        label: label.to_string(),
        status: status.as_u16(),
        headers: response_headers_to_map(headers),
        detail,
    })
}

fn stream_error_event(error: &TransportError) -> StreamEvent {
    let (error_type, status) = classify_llm_error(error);
    let recoverable = match status {
        Some(code) => crate::retry::is_stream_transient_status(code),
        None => is_stream_transient_error(error),
    };
    StreamEvent::Error {
        error: error.to_string(),
        recoverable,
        error_type: error_type.map(|kind| kind.as_str().to_string()),
        upstream_status: status.map(i64::from),
    }
}

fn to_header_map(headers: &BTreeMap<String, String>) -> Result<HeaderMap, TransportError> {
    let mut map = HeaderMap::new();
    for (name, value) in headers {
        let name = HeaderName::from_bytes(name.as_bytes()).map_err(|error| {
            TransportError::InvalidRequest(format!("llm: invalid header name {name:?}: {error}"))
        })?;
        let value = HeaderValue::from_str(value).map_err(|error| {
            TransportError::InvalidRequest(format!(
                "llm: invalid header value for {name:?}: {error}"
            ))
        })?;
        map.insert(name, value);
    }
    Ok(map)
}

async fn read_limited(
    response: reqwest::Response,
    limit: usize,
) -> Result<Vec<u8>, reqwest::Error> {
    let mut stream = response.bytes_stream();
    let mut out = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk?;
        let remaining = limit.saturating_sub(out.len());
        if remaining == 0 {
            break;
        }
        let take = remaining.min(chunk.len());
        out.extend_from_slice(&chunk[..take]);
        if take < chunk.len() {
            break;
        }
    }
    Ok(out)
}

fn push_openai(
    consumer: &mut OpenAIStreamConsumer,
    frame: &crate::stream::SseFrame,
    emit: &mut dyn FnMut(StreamEvent),
    counter: &Cell<usize>,
) -> Result<(), StreamFailure> {
    let mut tracking = |event: StreamEvent| {
        counter.set(counter.get() + 1);
        emit(event);
    };
    consumer
        .push(frame, &mut tracking)
        .map_err(|error| StreamFailure {
            error,
            emitted: counter.get(),
        })?;
    Ok(())
}

fn push_anthropic(
    consumer: &mut AnthropicStreamConsumer,
    frame: &crate::stream::SseFrame,
    emit: &mut dyn FnMut(StreamEvent),
    counter: &Cell<usize>,
) -> Result<(), StreamFailure> {
    let mut tracking = |event: StreamEvent| {
        counter.set(counter.get() + 1);
        emit(event);
    };
    consumer
        .push(frame, &mut tracking)
        .map_err(|error| StreamFailure {
            error,
            emitted: counter.get(),
        })?;
    Ok(())
}

/// Protocol marker used by the whole-body SSE path.
trait StreamProtocol {
    fn parse(
        body: &str,
        requested_model: &str,
        emit: &mut dyn FnMut(StreamEvent),
    ) -> Result<StreamParseOutcome, TransportError>;
}

struct OpenAiProtocol;
struct AnthropicProtocol;

impl StreamProtocol for OpenAiProtocol {
    fn parse(
        body: &str,
        requested_model: &str,
        emit: &mut dyn FnMut(StreamEvent),
    ) -> Result<StreamParseOutcome, TransportError> {
        let counter = Cell::new(0usize);
        let mut consumer = OpenAIStreamConsumer::new(requested_model);
        let mut decoder = SseDecoder::new();
        let mut emitted = 0usize;
        let outcome = {
            let mut tracking = |event: StreamEvent| {
                counter.set(counter.get() + 1);
                emit(event);
            };
            for frame in decoder.push(body.as_bytes()) {
                if consumer.push(&frame, &mut tracking)? {
                    break;
                }
            }
            for frame in decoder.finish() {
                if consumer.push(&frame, &mut tracking)? {
                    break;
                }
            }
            consumer.finish(&mut tracking, &mut emitted)
        };
        let mut outcome = outcome;
        outcome.emitted = emitted;
        Ok(outcome)
    }
}

impl StreamProtocol for AnthropicProtocol {
    fn parse(
        body: &str,
        requested_model: &str,
        emit: &mut dyn FnMut(StreamEvent),
    ) -> Result<StreamParseOutcome, TransportError> {
        let counter = Cell::new(0usize);
        let mut consumer = AnthropicStreamConsumer::new(requested_model);
        let mut decoder = SseDecoder::new();
        let mut outcome = {
            let mut tracking = |event: StreamEvent| {
                counter.set(counter.get() + 1);
                emit(event);
            };
            for frame in decoder.push(body.as_bytes()) {
                consumer.push(&frame, &mut tracking)?;
            }
            for frame in decoder.finish() {
                consumer.push(&frame, &mut tracking)?;
            }
            consumer.finish()
        };
        outcome.emitted = counter.get();
        Ok(outcome)
    }
}

fn parse_sse_with<P: StreamProtocol>(
    _protocol: P,
    body: &str,
    requested_model: &str,
    emit: &mut dyn FnMut(StreamEvent),
) -> Result<StreamParseOutcome, StreamFailure> {
    P::parse(body, requested_model, emit).map_err(|error| StreamFailure { error, emitted: 0 })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn message(value: Value) -> Map<String, Value> {
        value.as_object().cloned().unwrap_or_default()
    }

    #[test]
    fn last_role_skips_system() {
        let messages = vec![
            message(json!({"role": "user", "content": "hi"})),
            message(json!({"role": "assistant", "content": "yo"})),
            message(json!({"role": "system", "content": "tail"})),
        ];
        assert_eq!(last_conversation_role(&messages), Some("assistant"));
        assert_eq!(last_conversation_role(&[]), None);
    }

    #[test]
    fn empty_completion_allows_length_stop() {
        let mut completion = Completion::default();
        assert!(completion_is_empty(&completion));
        completion.stop_reason = "length".into();
        assert!(!completion_is_empty(&completion));
        completion.stop_reason = "stop".into();
        completion.content = "x".into();
        assert!(!completion_is_empty(&completion));
    }

    #[test]
    fn hidden_response_cost_reads_both_shapes() {
        assert_eq!(
            hidden_response_cost(&json!({"_hidden_params": {"response_cost": 1.5}})),
            Some(1.5)
        );
        assert_eq!(
            hidden_response_cost(&json!({"hidden_params": {"response_cost": 2.5}})),
            Some(2.5)
        );
        assert_eq!(hidden_response_cost(&json!({})), None);
    }

    #[test]
    fn stream_error_event_classifies() {
        let error = TransportError::Http(ProviderHttpError {
            label: "openai stream".into(),
            status: 402,
            headers: BTreeMap::new(),
            detail: "billing".into(),
        });
        match stream_error_event(&error) {
            StreamEvent::Error {
                recoverable,
                error_type,
                upstream_status,
                ..
            } => {
                assert!(!recoverable);
                assert_eq!(error_type.as_deref(), Some("payment_required"));
                assert_eq!(upstream_status, Some(402));
            }
            other => panic!("unexpected event {other:?}"),
        }
    }

    #[test]
    fn invalid_header_is_rejected() {
        let mut headers = BTreeMap::new();
        headers.insert("bad header".into(), "x".into());
        assert!(matches!(
            to_header_map(&headers),
            Err(TransportError::InvalidRequest(_))
        ));
    }
}
