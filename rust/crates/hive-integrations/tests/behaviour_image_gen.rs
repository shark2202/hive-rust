//! Behaviour parity for `image_generate` (TOOL-06): request shape, input
//! clamping, reference loading, base64/URL artifact writing and every upstream
//! error payload. No test touches the public network (R-020): the HTTP client
//! is mocked and artifacts are written to a temp directory under `~/.hive`.

use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use serde_json::{Map, Value, json};

use hive_integrations::catalog::ToolContext;
use hive_integrations::credentials::EnvCredentials;
use hive_integrations::http::{HttpMethod, MockHttpClient};
use hive_integrations::security::home_dir;
use hive_integrations::tools::image_gen;

const TOKEN: &str = "hive-test-token";

fn workspace() -> tempfile::TempDir {
    let hive = home_dir().join(".hive");
    std::fs::create_dir_all(&hive).expect("create ~/.hive");
    tempfile::tempdir_in(&hive).expect("temp dir under ~/.hive")
}

fn proxy_url() -> String {
    let base = std::env::var("HIVE_LLM_BASE_URL")
        .unwrap_or_else(|_| image_gen::DEFAULT_PROXY_BASE.to_string());
    format!("{}{}", base.trim_end_matches('/'), image_gen::IMAGES_PATH)
}

fn context(mock: Arc<MockHttpClient>, token: &str) -> ToolContext {
    let credentials = EnvCredentials::for_testing(&[("HIVE_API_KEY", token)]);
    ToolContext::new(mock, Arc::new(credentials))
}

fn args(pairs: &[(&str, Value)]) -> Map<String, Value> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_string(), value.clone()))
        .collect()
}

fn error_payload(value: &Value) -> Value {
    let blocks = value.as_array().expect("content list");
    assert_eq!(blocks.len(), 1, "error result has one block");
    assert_eq!(blocks[0]["type"], "text");
    serde_json::from_str(blocks[0]["text"].as_str().expect("error text"))
        .expect("error payload is JSON")
}

fn summary(value: &Value) -> Value {
    let blocks = value.as_array().expect("content list");
    assert_eq!(blocks[0]["type"], "text");
    serde_json::from_str(blocks[0]["text"].as_str().expect("summary text"))
        .expect("summary is JSON")
}

fn png(request: &str) -> String {
    base64::engine::general_purpose::STANDARD.encode(request)
}

#[tokio::test]
async fn success_saves_base64_image_and_sends_upstream_request() {
    let dir = workspace();
    let payload = png("PNGDATA");
    let response = json!({
        "data": [{"b64_json": payload}],
        "usage": {"total_tokens": 12},
    })
    .to_string();
    let url = proxy_url();
    let mock =
        Arc::new(MockHttpClient::new().with_response_for(HttpMethod::Post, &url, 200, response));
    let ctx = context(mock.clone(), TOKEN);

    let result =
        image_gen::generate(&args(&[("prompt", json!("a red fox"))]), &ctx, dir.path()).await;

    let blocks = result.as_array().expect("content list");
    assert_eq!(blocks.len(), 2, "summary + inline preview");

    let summary = summary(&result);
    assert_eq!(summary["model"], "gpt-image-2");
    assert_eq!(summary["n"], 1);
    assert_eq!(summary["usage"], json!({"total_tokens": 12}));
    assert_eq!(
        summary["next_step"],
        "Call attach_file(path) on an image path to show the user a downloadable chip."
    );
    let images = summary["images"].as_array().expect("images");
    assert_eq!(images.len(), 1);
    assert_eq!(images[0]["size"], "1024x1024");
    assert_eq!(images[0]["quality"], "low");
    assert_eq!(images[0]["format"], "png");
    assert_eq!(images[0]["bytes"], 7);
    let path = images[0]["path"].as_str().expect("saved path");
    let canonical_dir = dir.path().canonicalize().expect("canonical");
    assert!(path.starts_with(canonical_dir.to_string_lossy().as_ref()));
    assert!(path.ends_with("_0.png"), "unexpected filename: {path}");
    assert_eq!(std::fs::read(path).expect("read saved image"), b"PNGDATA");

    assert_eq!(
        blocks[1],
        json!({"type": "image", "data": payload, "mimeType": "image/png"})
    );

    let requests = mock.requests();
    assert_eq!(requests.len(), 1);
    let request = &requests[0];
    assert_eq!(request.method, HttpMethod::Post);
    assert_eq!(request.url, url);
    assert_eq!(
        request.headers,
        vec![
            ("Authorization".to_string(), format!("Bearer {TOKEN}")),
            ("Content-Type".to_string(), "application/json".to_string()),
        ]
    );
    assert_eq!(request.timeout, Duration::from_secs(225));
    assert_eq!(
        request.body.as_deref(),
        Some(
            "{\"model\":\"gpt-image-2\",\"prompt\":\"a red fox\",\"size\":\"1024x1024\",\"quality\":\"low\",\"n\":1,\"output_format\":\"png\"}"
        )
    );
}

#[tokio::test]
async fn clamps_n_quality_and_format_and_notes_multiple_images() {
    let dir = workspace();
    let response = json!({
        "data": [{"b64_json": png("one")}, {"b64_json": png("two")}],
    })
    .to_string();
    let url = proxy_url();
    let mock =
        Arc::new(MockHttpClient::new().with_response_for(HttpMethod::Post, &url, 200, response));
    let ctx = context(mock.clone(), TOKEN);

    let result = image_gen::generate(
        &args(&[
            ("prompt", json!("two images")),
            ("n", json!(9)),
            ("quality", json!("high")),
            ("output_format", json!("gif")),
            ("size", json!("1536x1024")),
            ("model", json!("gpt-image-2")),
        ]),
        &ctx,
        dir.path(),
    )
    .await;

    let summary = summary(&result);
    assert_eq!(summary["n"], 2);
    assert_eq!(
        summary["note"],
        "Only the first image is previewed inline; the rest are on disk — attach_file them to show the user."
    );
    let images = summary["images"].as_array().expect("images");
    assert_eq!(images.len(), 2);
    assert_eq!(images[0]["format"], "png");
    assert_eq!(images[0]["quality"], "low");
    let blocks = result.as_array().expect("content list");
    assert_eq!(blocks.len(), 2, "only the first image is previewed");

    let requests = mock.requests();
    assert_eq!(
        requests[0].body.as_deref(),
        Some(
            "{\"model\":\"gpt-image-2\",\"prompt\":\"two images\",\"size\":\"1536x1024\",\"quality\":\"low\",\"n\":4,\"output_format\":\"png\"}"
        )
    );
}

#[tokio::test]
async fn local_reference_images_are_encoded_into_the_body() {
    let dir = workspace();
    let reference = dir.path().join("reference.png");
    std::fs::write(&reference, [1_u8, 2, 3]).expect("write reference");
    let url = proxy_url();
    let response = json!({"data": [{"b64_json": png("out")}]}).to_string();
    let mock =
        Arc::new(MockHttpClient::new().with_response_for(HttpMethod::Post, &url, 200, response));
    let ctx = context(mock.clone(), TOKEN);

    let result = image_gen::generate(
        &args(&[
            ("prompt", json!("edit this")),
            ("reference_images", json!([reference.to_string_lossy()])),
        ]),
        &ctx,
        dir.path(),
    )
    .await;

    assert_eq!(summary(&result)["n"], 1);
    let body: Value =
        serde_json::from_str(mock.requests()[0].body.as_deref().expect("request body"))
            .expect("body JSON");
    assert_eq!(body["image"], json!(["AQID"]));
}

#[tokio::test]
async fn public_reference_url_is_downloaded_and_encoded() {
    let dir = workspace();
    let source = "http://93.184.216.34/reference.png";
    let url = proxy_url();
    let response = json!({"data": [{"b64_json": png("out")}]}).to_string();
    let mock = Arc::new(
        MockHttpClient::new()
            .with_bytes_response(
                source,
                200,
                vec![("Content-Type".to_string(), "image/png".to_string())],
                vec![9_u8, 9],
            )
            .with_response_for(HttpMethod::Post, &url, 200, response),
    );
    let ctx = context(mock.clone(), TOKEN);

    let result = image_gen::generate(
        &args(&[
            ("prompt", json!("compose")),
            ("reference_images", json!([source])),
        ]),
        &ctx,
        dir.path(),
    )
    .await;

    assert_eq!(summary(&result)["n"], 1);
    let requests = mock.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].method, HttpMethod::Get);
    assert_eq!(requests[0].url, source);
    assert!(requests[0].follow_redirects);
    assert_eq!(requests[0].timeout, Duration::from_secs(30));
    let body: Value = serde_json::from_str(requests[1].body.as_deref().expect("request body"))
        .expect("body JSON");
    assert_eq!(body["image"], json!(["CQk="]));
}

#[tokio::test]
async fn url_only_response_is_downloaded_to_the_artifact_directory() {
    let dir = workspace();
    let source = "https://images.example/generated.png";
    let url = proxy_url();
    let response = json!({"data": [{"url": source}]}).to_string();
    let mock = Arc::new(
        MockHttpClient::new()
            .with_bytes_response(source, 200, Vec::new(), vec![7_u8, 7, 7])
            .with_response_for(HttpMethod::Post, &url, 200, response),
    );
    let ctx = context(mock.clone(), TOKEN);

    let result = image_gen::generate(
        &args(&[("prompt", json!("url response"))]),
        &ctx,
        dir.path(),
    )
    .await;

    let summary = summary(&result);
    let saved = summary["images"][0]["path"].as_str().expect("saved path");
    assert_eq!(std::fs::read(saved).expect("read saved"), vec![7_u8, 7, 7]);
    assert_eq!(summary["images"][0]["bytes"], 3);
    let blocks = result.as_array().expect("content list");
    assert_eq!(
        blocks[1],
        json!({
            "type": "image",
            "data": base64::engine::general_purpose::STANDARD.encode([7_u8, 7, 7]),
            "mimeType": "image/png",
        })
    );

    let requests = mock.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].method, HttpMethod::Post);
    assert_eq!(requests[1].url, source);
    assert_eq!(requests[1].method, HttpMethod::Get);
}

#[tokio::test]
async fn reference_validation_errors_match_upstream() {
    let dir = workspace();
    let url = proxy_url();
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &url,
        200,
        json!({"data": [{"b64_json": png("out")}]}).to_string(),
    ));
    let ctx = context(mock.clone(), TOKEN);

    let too_many = image_gen::generate(
        &args(&[
            ("prompt", json!("x")),
            (
                "reference_images",
                json!((0..11).map(|i| format!("r{i}.png")).collect::<Vec<_>>()),
            ),
        ]),
        &ctx,
        dir.path(),
    )
    .await;
    assert_eq!(
        error_payload(&too_many),
        json!({"error": "Too many reference images: 11 (max 10)."})
    );

    let missing = image_gen::generate(
        &args(&[
            ("prompt", json!("x")),
            ("reference_images", json!(["/no/such/reference.png"])),
        ]),
        &ctx,
        dir.path(),
    )
    .await;
    assert_eq!(
        error_payload(&missing),
        json!({"error": "Reference image not found: /no/such/reference.png"})
    );

    let blocked = image_gen::generate(
        &args(&[
            ("prompt", json!("x")),
            ("reference_images", json!(["http://127.0.0.1/ref.png"])),
        ]),
        &ctx,
        dir.path(),
    )
    .await;
    assert_eq!(
        error_payload(&blocked),
        json!({"error": "Blocked non-public or unresolvable image URL: http://127.0.0.1/ref.png"})
    );
    assert!(
        mock.requests().is_empty(),
        "blocked URL must not be fetched"
    );
}

#[tokio::test]
async fn reference_url_errors_match_upstream() {
    let dir = workspace();
    let url = proxy_url();
    let source = "http://93.184.216.34/bad.txt";
    let mock = Arc::new(
        MockHttpClient::new()
            .with_bytes_response(
                source,
                200,
                vec![("Content-Type".to_string(), "text/plain".to_string())],
                b"not an image".to_vec(),
            )
            .with_response_for(
                HttpMethod::Post,
                &url,
                200,
                json!({"data": [{"b64_json": png("out")}]}).to_string(),
            ),
    );
    let ctx = context(mock, TOKEN);
    let result = image_gen::generate(
        &args(&[
            ("prompt", json!("x")),
            ("reference_images", json!([source])),
        ]),
        &ctx,
        dir.path(),
    )
    .await;
    assert_eq!(
        error_payload(&result),
        json!({"error": "Reference URL is not an image (content-type text/plain): http://93.184.216.34/bad.txt"})
    );

    let timeout_url = "http://93.184.216.34/slow.png";
    let mock = Arc::new(
        MockHttpClient::new()
            .with_timeout_for(HttpMethod::Get, timeout_url)
            .with_response_for(
                HttpMethod::Post,
                &url,
                200,
                json!({"data": [{"b64_json": png("out")}]}).to_string(),
            ),
    );
    let ctx = context(mock, TOKEN);
    let result = image_gen::generate(
        &args(&[
            ("prompt", json!("x")),
            ("reference_images", json!([timeout_url])),
        ]),
        &ctx,
        dir.path(),
    )
    .await;
    assert_eq!(
        error_payload(&result),
        json!({"error": "Reference image download timed out: http://93.184.216.34/slow.png"})
    );
}

#[tokio::test]
async fn missing_token_and_transport_errors() {
    let dir = workspace();
    let no_token = context(Arc::new(MockHttpClient::new()), "");
    let result = image_gen::generate(&args(&[("prompt", json!("x"))]), &no_token, dir.path()).await;
    assert_eq!(
        error_payload(&result),
        json!({"error": "Image generation unavailable: missing Hive proxy token. Sign in to refresh credentials, then retry."})
    );

    let url = proxy_url();
    let timeout_mock = Arc::new(MockHttpClient::new().with_timeout_for(HttpMethod::Post, &url));
    let ctx = context(timeout_mock, TOKEN);
    let result = image_gen::generate(&args(&[("prompt", json!("x"))]), &ctx, dir.path()).await;
    assert_eq!(
        error_payload(&result),
        json!({"error": "Image generation timed out. Try again; do not retry repeatedly."})
    );

    let network_mock = Arc::new(MockHttpClient::new().with_network_error_for(
        HttpMethod::Post,
        &url,
        "connection refused",
    ));
    let ctx = context(network_mock, TOKEN);
    let result = image_gen::generate(&args(&[("prompt", json!("x"))]), &ctx, dir.path()).await;
    assert_eq!(
        error_payload(&result),
        json!({"error": "Network error reaching image service: connection refused"})
    );
}

#[tokio::test]
async fn http_status_errors_match_upstream_payloads() {
    let dir = workspace();
    let url = proxy_url();

    let cases = [
        (
            402,
            r#"{"error":{"message":"no funds"}}"#,
            json!({"error": "Out of Hive credits (or subscription inactive): no funds", "status": 402}),
        ),
        (
            401,
            "denied",
            json!({"error": "Authentication failed reaching the image service (proxy token rejected).", "status": 401}),
        ),
        (
            403,
            r#"{"error":{"type":"forbidden"}}"#,
            json!({"error": "Image model unavailable (provider access / org verification): forbidden", "status": 403}),
        ),
        (
            429,
            "slow down",
            json!({"error": "Image service rate-limited. Wait a moment, then retry once.", "status": 429}),
        ),
        (
            400,
            r#"{"error":{"message":"bad prompt"}}"#,
            json!({"error": "Image request rejected: bad prompt. Rephrase the prompt if it was moderated.", "status": 400}),
        ),
        (
            500,
            "boom",
            json!({"error": "Image service error (HTTP 500): boom", "status": 500}),
        ),
    ];

    for (status, body, expected) in cases {
        let mock =
            Arc::new(MockHttpClient::new().with_response_for(HttpMethod::Post, &url, status, body));
        let ctx = context(mock, TOKEN);
        let result = image_gen::generate(&args(&[("prompt", json!("x"))]), &ctx, dir.path()).await;
        assert_eq!(error_payload(&result), expected, "status {status}");
    }
}

#[tokio::test]
async fn response_shape_errors_match_upstream() {
    let dir = workspace();
    let url = proxy_url();

    let non_json =
        Arc::new(MockHttpClient::new().with_response_for(HttpMethod::Post, &url, 200, "not json"));
    let result = image_gen::generate(
        &args(&[("prompt", json!("x"))]),
        &context(non_json, TOKEN),
        dir.path(),
    )
    .await;
    assert_eq!(
        error_payload(&result),
        json!({"error": "Image service returned a non-JSON response."})
    );

    let no_data = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &url,
        200,
        json!({"data": []}).to_string(),
    ));
    let result = image_gen::generate(
        &args(&[("prompt", json!("x"))]),
        &context(no_data, TOKEN),
        dir.path(),
    )
    .await;
    assert_eq!(
        error_payload(&result),
        json!({"error": "Image service returned no image data."})
    );

    let undecodable = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &url,
        200,
        json!({"data": [{"b64_json": "abc"}]}).to_string(),
    ));
    let result = image_gen::generate(
        &args(&[("prompt", json!("x"))]),
        &context(undecodable, TOKEN),
        dir.path(),
    )
    .await;
    assert_eq!(
        error_payload(&result),
        json!({"error": "Image service returned data but no decodable image."})
    );
}

#[tokio::test]
async fn artifact_directory_failure_is_reported() {
    let dir = workspace();
    let blocker = dir.path().join("not-a-directory");
    std::fs::write(&blocker, "file").expect("write blocker");
    let url = proxy_url();
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &url,
        200,
        json!({"data": [{"b64_json": png("out")}]}).to_string(),
    ));
    let ctx = context(mock, TOKEN);

    let result = image_gen::generate(&args(&[("prompt", json!("x"))]), &ctx, &blocker).await;
    let payload = error_payload(&result);
    assert!(
        payload["error"]
            .as_str()
            .unwrap_or_default()
            .starts_with("Failed to create output directory:"),
        "unexpected error: {payload}"
    );
}
