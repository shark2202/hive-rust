//! Behaviour parity for the HuggingFace module (TOOL-04): Hub search and
//! detail actions, `whoami`, the Inference API (text generation + embeddings)
//! and the Inference Endpoints API.
//!
//! Every test drives the ported tool through `MockHttpClient`; no test touches
//! the public network (R-020). Assertions compare the complete returned JSON
//! object and the recorded request URL, query, headers and timeout.

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Map, Value, json};

use hive_integrations::RegisteredTool;
use hive_integrations::catalog::ToolContext;
use hive_integrations::credentials::EnvCredentials;
use hive_integrations::http::{HttpMethod, MockHttpClient};
use hive_integrations::tools::huggingface;

const HUB: &str = "https://huggingface.co/api";
const INFERENCE: &str = "https://api-inference.huggingface.co/models";
const ENDPOINTS: &str = "https://api.endpoints.huggingface.cloud";

fn tool(name: &str) -> RegisteredTool {
    huggingface::tools()
        .into_iter()
        .find(|registered| registered.definition.name == name)
        .unwrap_or_else(|| panic!("missing tool {name}"))
}

fn context(mock: Arc<MockHttpClient>, token: &str) -> ToolContext {
    let credentials = EnvCredentials::for_testing(&[("huggingface", token)]);
    ToolContext::new(mock, Arc::new(credentials))
}

/// Token-less context. The empty override keeps the auth-error tests hermetic
/// even when `HUGGINGFACE_TOKEN` is present in the process environment.
fn no_token_context(mock: Arc<MockHttpClient>) -> ToolContext {
    context(mock, "")
}

fn args(pairs: &[(&str, Value)]) -> Map<String, Value> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_string(), value.clone()))
        .collect()
}

fn auth_headers(token: &str) -> Vec<(String, String)> {
    vec![("Authorization".to_string(), format!("Bearer {token}"))]
}

fn post_headers(token: &str) -> Vec<(String, String)> {
    vec![
        ("Content-Type".to_string(), "application/json".to_string()),
        ("Authorization".to_string(), format!("Bearer {token}")),
    ]
}

fn auth_error() -> Value {
    json!({
        "error": "HUGGINGFACE_TOKEN not set",
        "help": "Get a token at https://huggingface.co/settings/tokens",
    })
}

// ------------------------------------------------------------------ models ---

#[tokio::test]
async fn search_models_projects_results_and_sends_upstream_query() {
    let body = json!([{
        "id": "meta-llama/Llama-3-8B",
        "author": "meta-llama",
        "downloads": 12345,
        "likes": 678,
        "pipeline_tag": "text-generation",
        "tags": ["a", "b", "c", "d", "e", "f", "g", "h", "i", "j", "k", "l"],
        "lastModified": "2026-11-30T00:00:00.000Z"
    }])
    .to_string();
    let mock = Arc::new(MockHttpClient::new().with_response(&format!("{HUB}/models"), 200, body));
    let ctx = context(mock.clone(), "hf-token");

    let value = tool("huggingface_search_models")
        .call(
            args(&[
                ("query", json!("llama")),
                ("author", json!("meta-llama")),
                ("limit", json!(500)),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({
            "models": [{
                "id": "meta-llama/Llama-3-8B",
                "author": "meta-llama",
                "downloads": 12345,
                "likes": 678,
                "pipeline_tag": "text-generation",
                "tags": ["a", "b", "c", "d", "e", "f", "g", "h", "i", "j"],
                "last_modified": "2026-11-30T00:00:00.000Z"
            }],
            "count": 1
        })
    );

    let requests = mock.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method, HttpMethod::Get);
    assert_eq!(requests[0].url, format!("{HUB}/models"));
    assert_eq!(
        requests[0].query,
        vec![
            ("sort".to_string(), "downloads".to_string()),
            ("direction".to_string(), "-1".to_string()),
            ("limit".to_string(), "100".to_string()),
            ("search".to_string(), "llama".to_string()),
            ("author".to_string(), "meta-llama".to_string()),
        ]
    );
    assert_eq!(requests[0].headers, auth_headers("hf-token"));
    assert_eq!(requests[0].timeout, Duration::from_secs(30));
}

#[tokio::test]
async fn search_models_defaults_missing_fields() {
    let mock = Arc::new(MockHttpClient::new().with_response(&format!("{HUB}/models"), 200, "[{}]"));
    let ctx = context(mock.clone(), "hf-token");
    let value = tool("huggingface_search_models")
        .call(args(&[]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({
            "models": [{
                "id": "",
                "author": "",
                "downloads": 0,
                "likes": 0,
                "pipeline_tag": "",
                "tags": [],
                "last_modified": ""
            }],
            "count": 1
        })
    );
    assert_eq!(
        mock.requests()[0].query,
        vec![
            ("sort".to_string(), "downloads".to_string()),
            ("direction".to_string(), "-1".to_string()),
            ("limit".to_string(), "20".to_string()),
        ]
    );
}

#[tokio::test]
async fn search_models_requires_a_token() {
    let mock = Arc::new(MockHttpClient::new());
    let ctx = no_token_context(mock.clone());
    let value = tool("huggingface_search_models")
        .call(args(&[]), &ctx)
        .await;
    assert_eq!(value, auth_error());
    assert!(mock.requests().is_empty());
}

#[tokio::test]
async fn search_models_status_errors_match_upstream_text() {
    let cases = [
        (
            401u16,
            json!({"error": "Unauthorized. Check your HUGGINGFACE_TOKEN."}),
        ),
        (404, json!({"error": "Not found: /models"})),
        (500, json!({"error": "HuggingFace API error 500: boom"})),
    ];
    for (status, expected) in cases {
        let mock =
            Arc::new(MockHttpClient::new().with_response(&format!("{HUB}/models"), status, "boom"));
        let ctx = context(mock, "hf-token");
        let value = tool("huggingface_search_models")
            .call(args(&[]), &ctx)
            .await;
        assert_eq!(value, expected, "status {status}");
    }
}

#[tokio::test]
async fn search_models_truncates_error_bodies_to_500_characters() {
    let body = "é".repeat(600);
    let mock = Arc::new(MockHttpClient::new().with_response(&format!("{HUB}/models"), 500, body));
    let ctx = context(mock, "hf-token");
    let value = tool("huggingface_search_models")
        .call(args(&[]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({"error": format!("HuggingFace API error 500: {}", "é".repeat(500))})
    );
}

#[tokio::test]
async fn search_models_maps_timeout_and_invalid_json() {
    let mock = Arc::new(MockHttpClient::new().with_timeout(&format!("{HUB}/models")));
    let ctx = context(mock, "hf-token");
    assert_eq!(
        tool("huggingface_search_models")
            .call(args(&[]), &ctx)
            .await,
        json!({"error": "Request to HuggingFace timed out"})
    );

    let mock =
        Arc::new(MockHttpClient::new().with_response(&format!("{HUB}/models"), 200, "not json"));
    let ctx = context(mock, "hf-token");
    let value = tool("huggingface_search_models")
        .call(args(&[]), &ctx)
        .await;
    assert!(
        value["error"]
            .as_str()
            .unwrap_or_default()
            .starts_with("HuggingFace request failed: "),
        "unexpected error payload: {value}"
    );
}

#[tokio::test]
async fn get_model_projects_every_field() {
    let body = json!({
        "id": "meta-llama/Llama-3-8B",
        "author": "meta-llama",
        "downloads": 100,
        "likes": 5,
        "pipeline_tag": "text-generation",
        "tags": ["text-generation", "llama"],
        "library_name": "transformers",
        "model-index": [{"name": "llama", "results": []}],
        "cardData": {"license": "llama3"},
        "private": true,
        "lastModified": "2026-11-30T00:00:00.000Z",
        "createdAt": "2026-11-01T00:00:00.000Z"
    })
    .to_string();
    let url = format!("{HUB}/models/meta-llama/Llama-3-8B");
    let mock = Arc::new(MockHttpClient::new().with_response(&url, 200, body));
    let ctx = context(mock.clone(), "hf-token");

    let value = tool("huggingface_get_model")
        .call(args(&[("model_id", json!("meta-llama/Llama-3-8B"))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({
            "id": "meta-llama/Llama-3-8B",
            "author": "meta-llama",
            "downloads": 100,
            "likes": 5,
            "pipeline_tag": "text-generation",
            "tags": ["text-generation", "llama"],
            "library_name": "transformers",
            "model_index": [{"name": "llama", "results": []}],
            "card_data": {"license": "llama3"},
            "private": true,
            "last_modified": "2026-11-30T00:00:00.000Z",
            "created_at": "2026-11-01T00:00:00.000Z"
        })
    );

    let requests = mock.requests();
    assert_eq!(requests[0].url, url);
    assert!(requests[0].query.is_empty());
    assert_eq!(requests[0].headers, auth_headers("hf-token"));
    assert_eq!(requests[0].timeout, Duration::from_secs(30));
}

#[tokio::test]
async fn get_model_defaults_absent_fields_to_null() {
    let url = format!("{HUB}/models/gpt2");
    let mock = Arc::new(MockHttpClient::new().with_response(&url, 200, "{}"));
    let ctx = context(mock, "hf-token");
    let value = tool("huggingface_get_model")
        .call(args(&[("model_id", json!("gpt2"))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({
            "id": "",
            "author": "",
            "downloads": 0,
            "likes": 0,
            "pipeline_tag": "",
            "tags": [],
            "library_name": "",
            "model_index": null,
            "card_data": null,
            "private": false,
            "last_modified": "",
            "created_at": ""
        })
    );
}

#[tokio::test]
async fn get_model_validates_and_maps_not_found() {
    let mock = Arc::new(MockHttpClient::new());
    let ctx = context(mock.clone(), "hf-token");
    let value = tool("huggingface_get_model")
        .call(args(&[("model_id", json!(""))]), &ctx)
        .await;
    assert_eq!(value, json!({"error": "model_id is required"}));
    assert!(mock.requests().is_empty());

    let url = format!("{HUB}/models/missing/model");
    let mock = Arc::new(MockHttpClient::new().with_response(&url, 404, ""));
    let ctx = context(mock, "hf-token");
    let value = tool("huggingface_get_model")
        .call(args(&[("model_id", json!("missing/model"))]), &ctx)
        .await;
    assert_eq!(value, json!({"error": "Not found: /models/missing/model"}));
}

// ---------------------------------------------------------------- datasets ---

#[tokio::test]
async fn search_datasets_projects_results_and_defaults_sort() {
    let body = json!([{
        "id": "openai/gsm8k",
        "author": "openai",
        "downloads": 42,
        "likes": 7,
        "tags": ["math", "qa"],
        "lastModified": "2026-11-30T00:00:00.000Z"
    }])
    .to_string();
    let mock = Arc::new(MockHttpClient::new().with_response(&format!("{HUB}/datasets"), 200, body));
    let ctx = context(mock.clone(), "hf-token");

    let value = tool("huggingface_search_datasets")
        .call(
            args(&[("query", json!("gsm8k")), ("limit", json!(0))]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({
            "datasets": [{
                "id": "openai/gsm8k",
                "author": "openai",
                "downloads": 42,
                "likes": 7,
                "tags": ["math", "qa"],
                "last_modified": "2026-11-30T00:00:00.000Z"
            }],
            "count": 1
        })
    );
    assert_eq!(
        mock.requests()[0].query,
        vec![
            ("sort".to_string(), "downloads".to_string()),
            ("direction".to_string(), "-1".to_string()),
            ("limit".to_string(), "1".to_string()),
            ("search".to_string(), "gsm8k".to_string()),
        ]
    );
}

#[tokio::test]
async fn search_datasets_status_error_and_token_guard() {
    let mock = Arc::new(MockHttpClient::new().with_response(&format!("{HUB}/datasets"), 401, ""));
    let ctx = context(mock, "hf-token");
    assert_eq!(
        tool("huggingface_search_datasets")
            .call(args(&[]), &ctx)
            .await,
        json!({"error": "Unauthorized. Check your HUGGINGFACE_TOKEN."})
    );

    let mock = Arc::new(MockHttpClient::new());
    let ctx = no_token_context(mock);
    assert_eq!(
        tool("huggingface_search_datasets")
            .call(args(&[]), &ctx)
            .await,
        auth_error()
    );
}

#[tokio::test]
async fn get_dataset_projects_every_field() {
    let body = json!({
        "id": "squad",
        "author": "rajpurkar",
        "downloads": 99,
        "likes": 3,
        "tags": ["question-answering"],
        "cardData": {"task_categories": ["question-answering"]},
        "private": false,
        "lastModified": "2026-11-30T00:00:00.000Z",
        "createdAt": "2026-10-01T00:00:00.000Z"
    })
    .to_string();
    let url = format!("{HUB}/datasets/squad");
    let mock = Arc::new(MockHttpClient::new().with_response(&url, 200, body));
    let ctx = context(mock.clone(), "hf-token");

    let value = tool("huggingface_get_dataset")
        .call(args(&[("dataset_id", json!("squad"))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({
            "id": "squad",
            "author": "rajpurkar",
            "downloads": 99,
            "likes": 3,
            "tags": ["question-answering"],
            "card_data": {"task_categories": ["question-answering"]},
            "private": false,
            "last_modified": "2026-11-30T00:00:00.000Z",
            "created_at": "2026-10-01T00:00:00.000Z"
        })
    );
    assert_eq!(mock.requests()[0].url, url);
    assert_eq!(mock.requests()[0].timeout, Duration::from_secs(30));
}

#[tokio::test]
async fn get_dataset_validates_and_maps_not_found() {
    let mock = Arc::new(MockHttpClient::new());
    let ctx = context(mock.clone(), "hf-token");
    assert_eq!(
        tool("huggingface_get_dataset")
            .call(args(&[("dataset_id", json!(""))]), &ctx)
            .await,
        json!({"error": "dataset_id is required"})
    );
    assert!(mock.requests().is_empty());

    let url = format!("{HUB}/datasets/missing");
    let mock = Arc::new(MockHttpClient::new().with_response(&url, 404, ""));
    let ctx = context(mock, "hf-token");
    assert_eq!(
        tool("huggingface_get_dataset")
            .call(args(&[("dataset_id", json!("missing"))]), &ctx)
            .await,
        json!({"error": "Not found: /datasets/missing"})
    );
}

// ------------------------------------------------------------------ spaces ---

#[tokio::test]
async fn search_spaces_projects_results_with_likes_default_sort() {
    let body = json!([{
        "id": "gradio/hello",
        "author": "gradio",
        "likes": 11,
        "sdk": "gradio",
        "tags": ["chat", "demo"],
        "lastModified": "2026-11-30T00:00:00.000Z"
    }])
    .to_string();
    let mock = Arc::new(MockHttpClient::new().with_response(&format!("{HUB}/spaces"), 200, body));
    let ctx = context(mock.clone(), "hf-token");

    let value = tool("huggingface_search_spaces")
        .call(args(&[("author", json!("gradio"))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({
            "spaces": [{
                "id": "gradio/hello",
                "author": "gradio",
                "likes": 11,
                "sdk": "gradio",
                "tags": ["chat", "demo"],
                "last_modified": "2026-11-30T00:00:00.000Z"
            }],
            "count": 1
        })
    );
    assert_eq!(
        mock.requests()[0].query,
        vec![
            ("sort".to_string(), "likes".to_string()),
            ("direction".to_string(), "-1".to_string()),
            ("limit".to_string(), "20".to_string()),
            ("author".to_string(), "gradio".to_string()),
        ]
    );
}

#[tokio::test]
async fn search_spaces_status_error_and_token_guard() {
    let mock = Arc::new(MockHttpClient::new().with_response(&format!("{HUB}/spaces"), 404, ""));
    let ctx = context(mock, "hf-token");
    assert_eq!(
        tool("huggingface_search_spaces")
            .call(args(&[]), &ctx)
            .await,
        json!({"error": "Not found: /spaces"})
    );

    let mock = Arc::new(MockHttpClient::new());
    let ctx = no_token_context(mock);
    assert_eq!(
        tool("huggingface_search_spaces")
            .call(args(&[]), &ctx)
            .await,
        auth_error()
    );
}

// ------------------------------------------------------------------ whoami ---

#[tokio::test]
async fn whoami_projects_user_and_orgs() {
    let body = json!({
        "name": "shark",
        "fullname": "Shark Example",
        "email": "shark@example.com",
        "avatarUrl": "https://cdn.example.com/a.png",
        "type": "user",
        "orgs": [{"name": "hive", "roleInOrg": "admin"}]
    })
    .to_string();
    let url = format!("{HUB}/whoami-v2");
    let mock = Arc::new(MockHttpClient::new().with_response(&url, 200, body));
    let ctx = context(mock.clone(), "hf-token");

    let value = tool("huggingface_whoami").call(args(&[]), &ctx).await;
    assert_eq!(
        value,
        json!({
            "name": "shark",
            "fullname": "Shark Example",
            "email": "shark@example.com",
            "avatar_url": "https://cdn.example.com/a.png",
            "orgs": [{"name": "hive", "role": "admin"}],
            "type": "user"
        })
    );
    assert_eq!(mock.requests()[0].url, url);
    assert_eq!(mock.requests()[0].headers, auth_headers("hf-token"));
    assert_eq!(mock.requests()[0].timeout, Duration::from_secs(30));
}

#[tokio::test]
async fn whoami_status_error_and_token_guard() {
    let mock = Arc::new(MockHttpClient::new().with_response(&format!("{HUB}/whoami-v2"), 401, ""));
    let ctx = context(mock, "hf-token");
    assert_eq!(
        tool("huggingface_whoami").call(args(&[]), &ctx).await,
        json!({"error": "Unauthorized. Check your HUGGINGFACE_TOKEN."})
    );

    let mock = Arc::new(MockHttpClient::new());
    let ctx = no_token_context(mock);
    assert_eq!(
        tool("huggingface_whoami").call(args(&[]), &ctx).await,
        auth_error()
    );
}

// --------------------------------------------------------------- inference ---

#[tokio::test]
async fn run_inference_posts_payload_and_wraps_output() {
    let url = format!("{INFERENCE}/gpt2");
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &url,
        200,
        r#"[{"generated_text":"hello world"}]"#,
    ));
    let ctx = context(mock.clone(), "hf-token");

    let value = tool("huggingface_run_inference")
        .call(
            args(&[
                ("model_id", json!("gpt2")),
                ("inputs", json!("hello")),
                ("parameters", json!(r#"{"max_new_tokens": 10}"#)),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({
            "model_id": "gpt2",
            "task": "auto",
            "output": [{"generated_text": "hello world"}]
        })
    );

    let requests = mock.requests();
    assert_eq!(requests[0].method, HttpMethod::Post);
    assert_eq!(requests[0].url, url);
    assert!(requests[0].query.is_empty());
    assert_eq!(requests[0].headers, post_headers("hf-token"));
    assert_eq!(requests[0].timeout, Duration::from_secs(120));
}

#[tokio::test]
async fn run_inference_echoes_explicit_task() {
    let url = format!("{INFERENCE}/facebook/bart-large-cnn");
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &url,
        200,
        r#"[{"summary_text":"short"}]"#,
    ));
    let ctx = context(mock, "hf-token");
    let value = tool("huggingface_run_inference")
        .call(
            args(&[
                ("model_id", json!("facebook/bart-large-cnn")),
                ("inputs", json!("long text")),
                ("task", json!("summarization")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(value["task"], "summarization");
    assert_eq!(value["output"], json!([{"summary_text": "short"}]));
}

#[tokio::test]
async fn run_inference_validates_parameters_and_inputs() {
    let mock = Arc::new(MockHttpClient::new());
    let ctx = context(mock.clone(), "hf-token");
    assert_eq!(
        tool("huggingface_run_inference")
            .call(
                args(&[
                    ("model_id", json!("gpt2")),
                    ("inputs", json!("hello")),
                    ("parameters", json!("not json")),
                ]),
                &ctx,
            )
            .await,
        json!({"error": "parameters must be a valid JSON string"})
    );
    assert_eq!(
        tool("huggingface_run_inference")
            .call(
                args(&[("model_id", json!("gpt2")), ("inputs", json!(""))]),
                &ctx,
            )
            .await,
        json!({"error": "inputs is required"})
    );
    assert_eq!(
        tool("huggingface_run_inference")
            .call(
                args(&[("model_id", json!("")), ("inputs", json!("hello"))]),
                &ctx,
            )
            .await,
        json!({"error": "model_id is required"})
    );
    assert!(mock.requests().is_empty());
}

#[tokio::test]
async fn run_inference_reports_model_loading_on_503() {
    let url = format!("{INFERENCE}/gpt2");
    let mock = Arc::new(MockHttpClient::new().with_response_headers(
        HttpMethod::Post,
        &url,
        503,
        vec![("content-type".to_string(), "application/json".to_string())],
        r#"{"estimated_time": 12.5}"#,
    ));
    let ctx = context(mock, "hf-token");
    assert_eq!(
        tool("huggingface_run_inference")
            .call(
                args(&[("model_id", json!("gpt2")), ("inputs", json!("hi"))]),
                &ctx,
            )
            .await,
        json!({
            "error": "Model is loading",
            "estimated_time": 12.5,
            "help": "The model is being loaded. Retry after the estimated time."
        })
    );

    // Non-JSON 503 bodies fall back to `estimated_time: "unknown"`.
    let mock = Arc::new(MockHttpClient::new().with_response_headers(
        HttpMethod::Post,
        &url,
        503,
        vec![("content-type".to_string(), "text/html".to_string())],
        "loading",
    ));
    let ctx = context(mock, "hf-token");
    assert_eq!(
        tool("huggingface_run_inference")
            .call(
                args(&[("model_id", json!("gpt2")), ("inputs", json!("hi"))]),
                &ctx,
            )
            .await,
        json!({
            "error": "Model is loading",
            "estimated_time": "unknown",
            "help": "The model is being loaded. Retry after the estimated time."
        })
    );
}

#[tokio::test]
async fn run_inference_maps_auth_not_found_and_timeout() {
    let url = format!("{INFERENCE}/gpt2");
    let mock = Arc::new(MockHttpClient::new().with_response_for(HttpMethod::Post, &url, 401, ""));
    let ctx = context(mock, "hf-token");
    assert_eq!(
        tool("huggingface_run_inference")
            .call(
                args(&[("model_id", json!("gpt2")), ("inputs", json!("hi"))]),
                &ctx,
            )
            .await,
        json!({"error": "Unauthorized. Check your HUGGINGFACE_TOKEN."})
    );

    let mock = Arc::new(MockHttpClient::new().with_response_for(HttpMethod::Post, &url, 404, ""));
    let ctx = context(mock, "hf-token");
    assert_eq!(
        tool("huggingface_run_inference")
            .call(
                args(&[("model_id", json!("gpt2")), ("inputs", json!("hi"))]),
                &ctx,
            )
            .await,
        json!({"error": format!("Model not found: {url}")})
    );

    let mock = Arc::new(MockHttpClient::new().with_timeout_for(HttpMethod::Post, &url));
    let ctx = context(mock, "hf-token");
    assert_eq!(
        tool("huggingface_run_inference")
            .call(
                args(&[("model_id", json!("gpt2")), ("inputs", json!("hi"))]),
                &ctx,
            )
            .await,
        json!({
            "error": "Inference request timed out. Try a smaller input or a faster model."
        })
    );
}

#[tokio::test]
async fn run_inference_status_error_truncates_body() {
    let url = format!("{INFERENCE}/gpt2");
    let mock =
        Arc::new(MockHttpClient::new().with_response_for(HttpMethod::Post, &url, 500, "boom"));
    let ctx = context(mock, "hf-token");
    assert_eq!(
        tool("huggingface_run_inference")
            .call(
                args(&[("model_id", json!("gpt2")), ("inputs", json!("hi"))]),
                &ctx,
            )
            .await,
        json!({"error": "HuggingFace Inference API error 500: boom"})
    );
}

#[tokio::test]
async fn run_embedding_returns_vector_and_dimensions() {
    let url = format!("{INFERENCE}/BAAI/bge-small-en-v1.5");
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &url,
        200,
        "[0.1, 0.2, 0.3]",
    ));
    let ctx = context(mock.clone(), "hf-token");

    let value = tool("huggingface_run_embedding")
        .call(
            args(&[
                ("model_id", json!("BAAI/bge-small-en-v1.5")),
                ("inputs", json!("embed me")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({
            "model_id": "BAAI/bge-small-en-v1.5",
            "embedding": [0.1, 0.2, 0.3],
            "dimensions": 3
        })
    );

    let requests = mock.requests();
    assert_eq!(requests[0].method, HttpMethod::Post);
    assert_eq!(requests[0].url, url);
    assert_eq!(requests[0].headers, post_headers("hf-token"));
    assert_eq!(requests[0].timeout, Duration::from_secs(120));
}

#[tokio::test]
async fn run_embedding_batched_output_has_zero_dimensions() {
    let url = format!("{INFERENCE}/model");
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &url,
        200,
        "[[0.1, 0.2], [0.3, 0.4]]",
    ));
    let ctx = context(mock, "hf-token");
    let value = tool("huggingface_run_embedding")
        .call(
            args(&[("model_id", json!("model")), ("inputs", json!("two texts"))]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({
            "model_id": "model",
            "embedding": [[0.1, 0.2], [0.3, 0.4]],
            "dimensions": 0
        })
    );
}

#[tokio::test]
async fn run_embedding_validates_and_maps_errors() {
    let mock = Arc::new(MockHttpClient::new());
    let ctx = context(mock.clone(), "hf-token");
    assert_eq!(
        tool("huggingface_run_embedding")
            .call(
                args(&[("model_id", json!("model")), ("inputs", json!(""))]),
                &ctx,
            )
            .await,
        json!({"error": "inputs is required"})
    );
    assert!(mock.requests().is_empty());

    let url = format!("{INFERENCE}/model");
    let mock = Arc::new(MockHttpClient::new().with_response_for(HttpMethod::Post, &url, 401, ""));
    let ctx = context(mock, "hf-token");
    assert_eq!(
        tool("huggingface_run_embedding")
            .call(
                args(&[("model_id", json!("model")), ("inputs", json!("text"))]),
                &ctx,
            )
            .await,
        json!({"error": "Unauthorized. Check your HUGGINGFACE_TOKEN."})
    );
}

// --------------------------------------------------------------- endpoints ---

#[tokio::test]
async fn list_inference_endpoints_projects_nested_fields() {
    let body = json!({
        "items": [
            {
                "name": "ep-1",
                "model": {"repository": "meta-llama/Llama-3-8B"},
                "status": {"state": "running", "url": "https://ep-1.example.com"},
                "type": "protected",
                "provider": {"vendor": "aws", "region": "us-east-1"}
            },
            {
                "name": "ep-2",
                "model": "gpt2",
                "status": "paused",
                "type": "public"
            }
        ]
    })
    .to_string();
    let url = format!("{ENDPOINTS}/api/endpoints/my-org");
    let mock = Arc::new(MockHttpClient::new().with_response(&url, 200, body));
    let ctx = context(mock.clone(), "hf-token");

    let value = tool("huggingface_list_inference_endpoints")
        .call(args(&[("namespace", json!("my-org"))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({
            "endpoints": [
                {
                    "name": "ep-1",
                    "model": "meta-llama/Llama-3-8B",
                    "status": "running",
                    "url": "https://ep-1.example.com",
                    "type": "protected",
                    "provider": "aws",
                    "region": "us-east-1"
                },
                {
                    "name": "ep-2",
                    "model": "gpt2",
                    "status": "paused",
                    "url": "",
                    "type": "public",
                    "provider": "",
                    "region": ""
                }
            ],
            "count": 2
        })
    );

    let requests = mock.requests();
    assert_eq!(requests[0].method, HttpMethod::Get);
    assert_eq!(requests[0].url, url);
    assert!(requests[0].query.is_empty());
    assert_eq!(requests[0].headers, auth_headers("hf-token"));
    assert_eq!(requests[0].timeout, Duration::from_secs(30));
}

#[tokio::test]
async fn list_inference_endpoints_defaults_to_authenticated_user() {
    let url = format!("{ENDPOINTS}/api/endpoints");
    let mock = Arc::new(MockHttpClient::new().with_response(&url, 200, "[]"));
    let ctx = context(mock.clone(), "hf-token");
    let value = tool("huggingface_list_inference_endpoints")
        .call(args(&[]), &ctx)
        .await;
    assert_eq!(value, json!({"endpoints": [], "count": 0}));
    assert_eq!(mock.requests()[0].url, url);
}

#[tokio::test]
async fn list_inference_endpoints_maps_errors() {
    let url = format!("{ENDPOINTS}/api/endpoints");
    let mock = Arc::new(MockHttpClient::new().with_response(&url, 401, ""));
    let ctx = context(mock, "hf-token");
    assert_eq!(
        tool("huggingface_list_inference_endpoints")
            .call(args(&[]), &ctx)
            .await,
        json!({"error": "Unauthorized. Check your HUGGINGFACE_TOKEN."})
    );

    let mock = Arc::new(MockHttpClient::new().with_response(&url, 500, "boom"));
    let ctx = context(mock, "hf-token");
    assert_eq!(
        tool("huggingface_list_inference_endpoints")
            .call(args(&[]), &ctx)
            .await,
        json!({"error": "Failed to list endpoints (HTTP 500): boom"})
    );

    let mock = Arc::new(MockHttpClient::new().with_timeout(&url));
    let ctx = context(mock, "hf-token");
    assert_eq!(
        tool("huggingface_list_inference_endpoints")
            .call(args(&[]), &ctx)
            .await,
        json!({"error": "Request to HuggingFace Endpoints API timed out"})
    );
}

#[tokio::test]
async fn list_inference_endpoints_requires_a_token() {
    let mock = Arc::new(MockHttpClient::new());
    let ctx = no_token_context(mock.clone());
    assert_eq!(
        tool("huggingface_list_inference_endpoints")
            .call(args(&[("namespace", json!("org"))]), &ctx)
            .await,
        auth_error()
    );
    assert!(mock.requests().is_empty());
}
