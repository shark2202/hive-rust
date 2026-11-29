//! Local fake HTTP server and wire-behavior tests.
//!
//! Every request points at `127.0.0.1`; no test touches a public provider.
//! Trace: RT-03/RT-04. Parity assertions mirror
//! `go_hive/go-hive/internal/llm/*_test.go` and
//! `framework/llm/litellm.py`.

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use axum::Router;
use axum::body::Bytes;
use axum::extract::{OriginalUri, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::Response;
use axum::routing::post;
use hive_llm_transport::{
    CompletionRequest, Pricing, PricingTable, Sleeper, StreamEvent, Tool, Transport,
    TransportConfig, TransportError,
};
use serde_json::{Map, Value, json};

#[derive(Clone, Debug)]
struct FakeResponse {
    status: u16,
    content_type: &'static str,
    body: String,
    delay: Option<Duration>,
    headers: BTreeMap<String, String>,
}

impl FakeResponse {
    fn json(body: Value) -> Self {
        Self {
            status: 200,
            content_type: "application/json",
            body: body.to_string(),
            delay: None,
            headers: BTreeMap::new(),
        }
    }

    fn sse(body: impl Into<String>) -> Self {
        Self {
            status: 200,
            content_type: "text/event-stream",
            body: body.into(),
            delay: None,
            headers: BTreeMap::new(),
        }
    }

    fn status(status: u16, content_type: &'static str, body: impl Into<String>) -> Self {
        Self {
            status,
            content_type,
            body: body.into(),
            delay: None,
            headers: BTreeMap::new(),
        }
    }

    fn header(mut self, name: &str, value: &str) -> Self {
        self.headers.insert(name.to_string(), value.to_string());
        self
    }

    fn delayed(mut self, delay: Duration) -> Self {
        self.delay = Some(delay);
        self
    }
}

#[derive(Clone, Debug)]
struct Recorded {
    path: String,
    headers: BTreeMap<String, String>,
    body: Value,
}

struct FakeState {
    records: Mutex<Vec<Recorded>>,
    responses: Mutex<VecDeque<FakeResponse>>,
}

struct FakeServer {
    addr: std::net::SocketAddr,
    state: Arc<FakeState>,
    handle: tokio::task::JoinHandle<()>,
}

impl FakeServer {
    async fn start(responses: Vec<FakeResponse>) -> Self {
        let state = Arc::new(FakeState {
            records: Mutex::new(Vec::new()),
            responses: Mutex::new(responses.into()),
        });
        let app = Router::new()
            .route("/{*path}", post(handle))
            .with_state(state.clone());
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("bind fake server");
        let addr = listener.local_addr().expect("local addr");
        let handle = tokio::spawn(async move {
            axum::serve(listener, app).await.expect("fake server");
        });
        Self {
            addr,
            state,
            handle,
        }
    }

    fn base_url(&self) -> String {
        format!("http://{}", self.addr)
    }

    fn records(&self) -> Vec<Recorded> {
        self.state.records.lock().expect("records").clone()
    }
}

impl Drop for FakeServer {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

async fn handle(
    State(state): State<Arc<FakeState>>,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let recorded_headers: BTreeMap<String, String> = headers
        .iter()
        .filter_map(|(name, value)| {
            value
                .to_str()
                .ok()
                .map(|value| (name.as_str().to_ascii_lowercase(), value.to_string()))
        })
        .collect();
    let recorded_body = serde_json::from_slice::<Value>(&body).unwrap_or(Value::Null);
    state.records.lock().expect("records").push(Recorded {
        path: uri.path().to_string(),
        headers: recorded_headers,
        body: recorded_body,
    });
    let response = state
        .responses
        .lock()
        .expect("responses")
        .pop_front()
        .unwrap_or_else(|| FakeResponse::status(500, "text/plain", "no queued response"));
    if let Some(delay) = response.delay {
        tokio::time::sleep(delay).await;
    }
    let mut builder = Response::builder()
        .status(StatusCode::from_u16(response.status).expect("valid status"))
        .header(header::CONTENT_TYPE, response.content_type);
    for (name, value) in &response.headers {
        builder = builder.header(name, value);
    }
    builder
        .body(axum::body::Body::from(response.body))
        .expect("response")
}

#[derive(Default)]
struct RecordingSleeper {
    waits: Mutex<Vec<Duration>>,
}

#[async_trait]
impl Sleeper for RecordingSleeper {
    async fn sleep(&self, duration: Duration) {
        self.waits.lock().expect("waits").push(duration);
    }
}

impl RecordingSleeper {
    fn waits(&self) -> Vec<Duration> {
        self.waits.lock().expect("waits").clone()
    }
}

fn object(value: Value) -> Map<String, Value> {
    value.as_object().cloned().expect("object")
}

fn user_message(content: &str) -> Map<String, Value> {
    object(json!({"role": "user", "content": content}))
}

fn openai_config(base: &str, model: &str) -> TransportConfig {
    TransportConfig {
        model: model.to_string(),
        api_key: "sk-test".to_string(),
        api_base: Some(base.to_string()),
        timeout: Duration::from_secs(5),
        ..TransportConfig::default()
    }
}

fn transport(config: TransportConfig, sleeper: Arc<RecordingSleeper>) -> Transport {
    Transport::with_sleeper(config, sleeper).expect("transport")
}

fn event_types(events: &[StreamEvent]) -> Vec<&'static str> {
    events.iter().map(StreamEvent::event_type).collect()
}

#[tokio::test]
async fn openai_text_request_shape_and_response_parsing() {
    let server = FakeServer::start(vec![FakeResponse::json(json!({
        "model": "gpt-5.5-2026",
        "choices": [{
            "finish_reason": "stop",
            "message": {"role": "assistant", "content": "hello"}
        }],
        "usage": {"prompt_tokens": 3, "completion_tokens": 1, "cost": 0.002}
    }))])
    .await;
    let sleeper = Arc::new(RecordingSleeper::default());
    let mut config = openai_config(&server.base_url(), "openai/gpt-5.5");
    config
        .extra_headers
        .insert("X-Provider".to_string(), "fake".to_string());
    let transport = transport(config, sleeper);

    let request = CompletionRequest {
        messages: vec![user_message("hi")],
        system: "sys".to_string(),
        ..CompletionRequest::default()
    };
    let completion = transport.complete(&request).await.expect("completion");
    assert_eq!(completion.content, "hello");
    assert_eq!(completion.model, "gpt-5.5-2026");
    assert_eq!(completion.usage.input_tokens, 3);
    assert!((completion.usage.cost_usd - 0.002).abs() < 1e-12);

    let records = server.records();
    assert_eq!(records.len(), 1);
    let record = &records[0];
    assert_eq!(
        record.headers.get("authorization").map(String::as_str),
        Some("Bearer sk-test")
    );
    assert_eq!(
        record.headers.get("x-provider").map(String::as_str),
        Some("fake")
    );
    assert_eq!(record.body["model"], "gpt-5.5");
    assert_eq!(record.body["messages"][0]["role"], "system");
    assert_eq!(record.body["messages"][1]["content"], "hi");
    assert_eq!(record.body["max_tokens"], 8192);
}

#[tokio::test]
async fn anthropic_request_shape_auth_and_tool_parsing() {
    let server = FakeServer::start(vec![FakeResponse::json(json!({
        "model": "claude-opus",
        "stop_reason": "tool_use",
        "content": [
            {"type": "text", "text": "calling"},
            {"type": "tool_use", "id": "toolu_1", "name": "read", "input": {"path": "a"}}
        ],
        "usage": {"input_tokens": 5, "output_tokens": 2, "cache_read_input_tokens": 1}
    }))])
    .await;
    let sleeper = Arc::new(RecordingSleeper::default());
    let config = TransportConfig {
        model: "claude-opus".to_string(),
        api_key: "sk-ant-api".to_string(),
        api_base: Some(server.base_url()),
        timeout: Duration::from_secs(5),
        ..TransportConfig::default()
    };
    let transport = transport(config, sleeper);

    let request = CompletionRequest {
        messages: vec![
            object(json!({"role": "system", "content": "sys"})),
            user_message("read it"),
        ],
        tools: vec![{
            let mut tool = Tool::new("read", "Read a file");
            tool.parameters = json!({"type": "object", "properties": {"path": {"type": "string"}}})
                .as_object()
                .cloned()
                .unwrap_or_default();
            tool
        }],
        ..CompletionRequest::default()
    };
    let completion = transport.complete(&request).await.expect("completion");
    assert_eq!(completion.content, "calling");
    assert_eq!(completion.stop_reason, "tool_calls");
    assert_eq!(completion.tool_calls[0].id, "toolu_1");
    assert_eq!(completion.tool_calls[0].arguments, r#"{"path":"a"}"#);
    assert_eq!(completion.usage.input_tokens, 6);

    let records = server.records();
    let record = &records[0];
    assert_eq!(record.path, "/v1/messages");
    assert_eq!(
        record.headers.get("x-api-key").map(String::as_str),
        Some("sk-ant-api")
    );
    assert_eq!(
        record.headers.get("anthropic-version").map(String::as_str),
        Some("2023-06-01")
    );
    assert!(!record.headers.contains_key("authorization"));
    assert_eq!(record.body["system"], "sys");
    assert_eq!(record.body["model"], "claude-opus");
    assert_eq!(record.body["tools"][0]["name"], "read");
    assert_eq!(record.body["tools"][0]["input_schema"]["type"], "object");
    assert_eq!(
        record.body["messages"].as_array().expect("messages").len(),
        1
    );
}

#[tokio::test]
async fn anthropic_proxy_uses_bearer_auth() {
    let server = FakeServer::start(vec![FakeResponse::json(json!({
        "content": [{"type": "text", "text": "ok"}],
        "stop_reason": "end_turn"
    }))])
    .await;
    let sleeper = Arc::new(RecordingSleeper::default());
    let config = TransportConfig {
        model: "hive/hive-2.1".to_string(),
        api_key: "jwt-token".to_string(),
        api_base: Some(server.base_url()),
        hive_proxy_auth: true,
        timeout: Duration::from_secs(5),
        ..TransportConfig::default()
    };
    let transport = transport(config, sleeper);
    let request = CompletionRequest {
        messages: vec![user_message("hi")],
        ..CompletionRequest::default()
    };
    transport.complete(&request).await.expect("completion");

    let records = server.records();
    assert_eq!(
        records[0].headers.get("authorization").map(String::as_str),
        Some("Bearer jwt-token")
    );
    assert!(!records[0].headers.contains_key("x-api-key"));
    assert_eq!(records[0].body["model"], "hive-2.1");
}

#[tokio::test]
async fn openai_stream_emits_deltas_then_tail() {
    let body = concat!(
        "data: {\"model\":\"gpt-5.5\",\"choices\":[{\"delta\":{\"content\":\"Hel\"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"content\":\"lo\"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
        "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":4,\"completion_tokens\":2}}\n\n",
        "data: [DONE]\n\n"
    );
    let server = FakeServer::start(vec![FakeResponse::sse(body)]).await;
    let sleeper = Arc::new(RecordingSleeper::default());
    let transport = transport(openai_config(&server.base_url(), "gpt-5.5"), sleeper);
    let request = CompletionRequest {
        messages: vec![user_message("hi")],
        ..CompletionRequest::default()
    };
    let mut events = Vec::new();
    let completion = transport
        .stream(&request, &mut |event| events.push(event))
        .await
        .expect("stream");
    assert_eq!(completion.content, "Hello");
    assert_eq!(
        event_types(&events),
        vec!["text_delta", "text_delta", "text_end", "finish"]
    );

    let records = server.records();
    assert_eq!(records[0].body["stream"], true);
    assert_eq!(records[0].body["stream_options"]["include_usage"], true);
}

#[tokio::test]
async fn anthropic_stream_emits_text_and_usage() {
    let body = concat!(
        "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"model\":\"claude-opus\",\"usage\":{\"input_tokens\":5,\"output_tokens\":0}}}\n\n",
        "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
        "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"Hi\"}}\n\n",
        "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
        "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":1}}\n\n",
        "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n"
    );
    let server = FakeServer::start(vec![FakeResponse::sse(body)]).await;
    let sleeper = Arc::new(RecordingSleeper::default());
    let config = TransportConfig {
        model: "claude-opus".to_string(),
        api_key: "sk-ant-api".to_string(),
        api_base: Some(server.base_url()),
        timeout: Duration::from_secs(5),
        ..TransportConfig::default()
    };
    let transport = transport(config, sleeper);
    let request = CompletionRequest {
        messages: vec![user_message("hi")],
        ..CompletionRequest::default()
    };
    let mut events = Vec::new();
    let completion = transport
        .stream(&request, &mut |event| events.push(event))
        .await
        .expect("stream");
    assert_eq!(completion.content, "Hi");
    assert_eq!(completion.usage.input_tokens, 5);
    assert_eq!(completion.usage.output_tokens, 1);
    assert_eq!(
        event_types(&events),
        vec!["text_delta", "text_end", "finish"]
    );
    assert_eq!(server.records()[0].body["stream"], true);
    assert_eq!(
        server.records()[0]
            .headers
            .get("x-api-key")
            .map(String::as_str),
        Some("sk-ant-api")
    );
}

#[tokio::test]
async fn stream_falls_back_to_plain_json() {
    let server = FakeServer::start(vec![FakeResponse::json(json!({
        "model": "claude-opus",
        "stop_reason": "end_turn",
        "content": [{"type": "text", "text": "whole answer"}]
    }))])
    .await;
    let sleeper = Arc::new(RecordingSleeper::default());
    let config = TransportConfig {
        model: "claude-opus".to_string(),
        api_key: String::new(),
        api_base: Some(server.base_url()),
        timeout: Duration::from_secs(5),
        ..TransportConfig::default()
    };
    let transport = transport(config, sleeper);
    let request = CompletionRequest {
        messages: vec![user_message("hi")],
        ..CompletionRequest::default()
    };
    let mut events = Vec::new();
    let completion = transport
        .stream(&request, &mut |event| events.push(event))
        .await
        .expect("stream");
    assert_eq!(completion.content, "whole answer");
    assert_eq!(
        event_types(&events),
        vec!["text_delta", "text_end", "finish"]
    );
}

#[tokio::test]
async fn rate_limit_retries_and_honors_retry_after() {
    let server = FakeServer::start(vec![
        FakeResponse::status(
            429,
            "application/json",
            r#"{"error":{"message":"rate limited"}}"#,
        )
        .header("retry-after", "7"),
        FakeResponse::json(json!({
            "choices": [{"finish_reason": "stop", "message": {"content": "ok"}}]
        })),
    ])
    .await;
    let sleeper = Arc::new(RecordingSleeper::default());
    let transport = transport(
        openai_config(&server.base_url(), "gpt-5.5"),
        sleeper.clone(),
    );
    let request = CompletionRequest {
        messages: vec![user_message("hi")],
        ..CompletionRequest::default()
    };
    let completion = transport.complete(&request).await.expect("completion");
    assert_eq!(completion.content, "ok");
    assert_eq!(server.records().len(), 2);
    let waits = sleeper.waits();
    assert_eq!(waits.len(), 1);
    assert!((waits[0].as_secs_f64() - 7.0).abs() < 1e-9);
}

#[tokio::test]
async fn server_error_is_mapped_with_status_and_detail() {
    let server = FakeServer::start(vec![FakeResponse::status(
        500,
        "application/json",
        r#"{"error":{"message":"boom"}}"#,
    )])
    .await;
    let sleeper = Arc::new(RecordingSleeper::default());
    let transport = transport(
        openai_config(&server.base_url(), "gpt-5.5"),
        sleeper.clone(),
    );
    let request = CompletionRequest {
        messages: vec![user_message("hi")],
        ..CompletionRequest::default()
    };
    let error = transport.complete(&request).await.expect_err("500");
    assert_eq!(error.status(), Some(500));
    assert_eq!(error.to_string(), "llm: openai returned status 500: boom");
    assert_eq!(server.records().len(), 1);
    assert!(sleeper.waits().is_empty());
}

#[tokio::test]
async fn auth_error_is_not_retried() {
    let server = FakeServer::start(vec![
        FakeResponse::status(
            401,
            "application/json",
            r#"{"error":{"message":"bad key"}}"#,
        ),
        FakeResponse::status(
            401,
            "application/json",
            r#"{"error":{"message":"bad key"}}"#,
        ),
    ])
    .await;
    let sleeper = Arc::new(RecordingSleeper::default());
    let transport = transport(
        openai_config(&server.base_url(), "gpt-5.5"),
        sleeper.clone(),
    );
    let request = CompletionRequest {
        messages: vec![user_message("hi")],
        ..CompletionRequest::default()
    };
    let error = transport.complete(&request).await.expect_err("401");
    assert_eq!(error.status(), Some(401));
    assert!(error.to_string().contains("bad key"));
    assert_eq!(server.records().len(), 1);
    assert!(sleeper.waits().is_empty());

    let mut events = Vec::new();
    let stream_error = transport
        .stream(&request, &mut |event| events.push(event))
        .await
        .expect_err("401 stream");
    assert_eq!(stream_error.status(), Some(401));
    assert_eq!(server.records().len(), 2);
    match events.last() {
        Some(StreamEvent::Error {
            upstream_status,
            recoverable,
            ..
        }) => {
            assert_eq!(*upstream_status, Some(401));
            assert!(!recoverable);
        }
        other => panic!("unexpected event {other:?}"),
    }
}

#[tokio::test]
async fn bad_json_response_is_a_decode_error() {
    let server = FakeServer::start(vec![FakeResponse::status(
        200,
        "application/json",
        "not json",
    )])
    .await;
    let sleeper = Arc::new(RecordingSleeper::default());
    let transport = transport(openai_config(&server.base_url(), "gpt-5.5"), sleeper);
    let request = CompletionRequest {
        messages: vec![user_message("hi")],
        ..CompletionRequest::default()
    };
    match transport.complete(&request).await {
        Err(TransportError::Decode { label, .. }) => assert_eq!(label, "openai"),
        other => panic!("unexpected result: {other:?}"),
    }
}

#[tokio::test]
async fn request_timeout_surfaces_as_request_error() {
    let server = FakeServer::start(vec![
        FakeResponse::json(json!({"choices": []})).delayed(Duration::from_millis(300)),
    ])
    .await;
    let sleeper = Arc::new(RecordingSleeper::default());
    let mut config = openai_config(&server.base_url(), "gpt-5.5");
    config.timeout = Duration::from_millis(40);
    let transport = transport(config, sleeper);
    let request = CompletionRequest {
        messages: vec![user_message("hi")],
        ..CompletionRequest::default()
    };
    match transport.complete(&request).await {
        Err(TransportError::Request { source, .. }) => assert!(source.is_timeout()),
        other => panic!("unexpected result: {other:?}"),
    }
}

#[tokio::test]
async fn catalog_cost_is_used_when_provider_reports_none() {
    let server = FakeServer::start(vec![FakeResponse::json(json!({
        "choices": [{"finish_reason": "stop", "message": {"content": "ok"}}],
        "usage": {"prompt_tokens": 1_000_000, "completion_tokens": 500_000}
    }))])
    .await;
    let sleeper = Arc::new(RecordingSleeper::default());
    let mut config = openai_config(&server.base_url(), "gpt-5.5");
    let mut pricing = PricingTable::new();
    pricing.insert(
        "gpt-5.5",
        Pricing {
            input: 2.0,
            output: 8.0,
            cache_read: None,
            cache_creation: None,
        },
    );
    config.pricing = pricing;
    let transport = transport(config, sleeper);
    let request = CompletionRequest {
        messages: vec![user_message("hi")],
        ..CompletionRequest::default()
    };
    let completion = transport.complete(&request).await.expect("completion");
    assert!((completion.usage.cost_usd - 6.0).abs() < 1e-9);
}

#[tokio::test]
async fn extra_body_and_request_headers_merge_before_config() {
    let server = FakeServer::start(vec![FakeResponse::json(json!({
        "choices": [{"finish_reason": "stop", "message": {"content": "ok"}}]
    }))])
    .await;
    let sleeper = Arc::new(RecordingSleeper::default());
    let mut config = openai_config(&server.base_url(), "gpt-5.5");
    config.extra_body.insert("top_k".to_string(), json!(5));
    config
        .extra_headers
        .insert("X-Source".to_string(), "config".to_string());
    let transport = transport(config, sleeper);
    let mut request = CompletionRequest {
        messages: vec![user_message("hi")],
        ..CompletionRequest::default()
    };
    request.extra_body.insert("top_k".to_string(), json!(9));
    request
        .extra_headers
        .insert("X-Source".to_string(), "request".to_string());
    transport.complete(&request).await.expect("completion");

    let records = server.records();
    assert_eq!(records[0].body["top_k"], 9);
    assert_eq!(
        records[0].headers.get("x-source").map(String::as_str),
        Some("request")
    );
}

#[tokio::test]
async fn empty_stream_is_retried_then_succeeds() {
    let empty = FakeResponse::sse(
        "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n",
    );
    let full = FakeResponse::sse(concat!(
        "data: {\"choices\":[{\"delta\":{\"content\":\"recovered\"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
        "data: [DONE]\n\n"
    ));
    let server = FakeServer::start(vec![empty, full]).await;
    let sleeper = Arc::new(RecordingSleeper::default());
    let transport = transport(
        openai_config(&server.base_url(), "gpt-5.5"),
        sleeper.clone(),
    );
    let request = CompletionRequest {
        messages: vec![user_message("hi")],
        ..CompletionRequest::default()
    };
    let mut events = Vec::new();
    let completion = transport
        .stream(&request, &mut |event| events.push(event))
        .await
        .expect("stream");
    assert_eq!(completion.content, "recovered");
    assert_eq!(server.records().len(), 2);
    assert_eq!(sleeper.waits(), vec![Duration::from_secs(1)]);
    assert_eq!(
        event_types(&events),
        vec!["text_delta", "text_end", "finish"]
    );
}

#[tokio::test]
async fn transient_stream_status_is_retried() {
    let server = FakeServer::start(vec![
        FakeResponse::status(503, "text/plain", "unavailable"),
        FakeResponse::sse(concat!(
            "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
            "data: [DONE]\n\n"
        )),
    ])
    .await;
    let sleeper = Arc::new(RecordingSleeper::default());
    let transport = transport(
        openai_config(&server.base_url(), "gpt-5.5"),
        sleeper.clone(),
    );
    let request = CompletionRequest {
        messages: vec![user_message("hi")],
        ..CompletionRequest::default()
    };
    let mut events = Vec::new();
    let completion = transport
        .stream(&request, &mut |event| events.push(event))
        .await
        .expect("stream");
    assert_eq!(completion.content, "ok");
    assert_eq!(server.records().len(), 2);
    assert_eq!(sleeper.waits().len(), 1);
    assert_eq!(
        event_types(&events),
        vec!["text_delta", "text_end", "finish"]
    );
}
