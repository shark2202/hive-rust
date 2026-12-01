//! Behaviour parity for the Google Docs module (TOOL-08).
//!
//! Every request goes through `MockHttpClient`; no test touches the public
//! network (R-020). Each action has a success case asserting the complete
//! JSON plus method, URL, query, headers, body and timeout, and an error path
//! (credential guard, status table, image-URI validation, JSON validation and
//! transport failures with token redaction R-018).

use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use serde_json::{Map, Value, json};

use hive_integrations::RegisteredTool;
use hive_integrations::catalog::ToolContext;
use hive_integrations::credentials::EnvCredentials;
use hive_integrations::http::{HttpMethod, MockHttpClient, RecordedRequest};
use hive_integrations::tools::google_docs::{self, DOCS_API_BASE, DRIVE_API_BASE};

const TOKEN: &str = "google-token";

fn tool(name: &str) -> RegisteredTool {
    google_docs::tools()
        .into_iter()
        .find(|registered| registered.definition.name == name)
        .unwrap_or_else(|| panic!("missing tool {name}"))
}

fn context(mock: Arc<MockHttpClient>) -> ToolContext {
    let credentials = EnvCredentials::for_testing(&[("google", TOKEN)]);
    ToolContext::new(mock, Arc::new(credentials))
}

fn no_key_context(mock: Arc<MockHttpClient>) -> ToolContext {
    let credentials = EnvCredentials::for_testing(&[("google", "")]);
    ToolContext::new(mock, Arc::new(credentials))
}

fn args(pairs: &[(&str, Value)]) -> Map<String, Value> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_string(), value.clone()))
        .collect()
}

fn headers() -> Vec<(String, String)> {
    vec![
        ("Authorization".to_string(), format!("Bearer {TOKEN}")),
        ("Content-Type".to_string(), "application/json".to_string()),
        ("Accept".to_string(), "application/json".to_string()),
    ]
}

fn q(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_string(), (*value).to_string()))
        .collect()
}

fn assert_request(
    request: &RecordedRequest,
    method: HttpMethod,
    target: &str,
    query: Vec<(String, String)>,
    body: Option<Value>,
    timeout: Duration,
) {
    assert_eq!(request.method, method, "method for {target}");
    assert_eq!(request.url, target, "url");
    assert_eq!(request.query, query, "query for {target}");
    assert_eq!(request.headers, headers(), "headers for {target}");
    assert_eq!(
        request.body,
        body.map(|value| value.to_string()),
        "body for {target}"
    );
    assert_eq!(request.timeout, timeout, "timeout for {target}");
    assert!(!request.follow_redirects);
}

fn required_args(registered: &RegisteredTool) -> Map<String, Value> {
    registered
        .definition
        .params
        .iter()
        .filter(|param| param.required)
        .map(|param| {
            let value = match param.json_type {
                "integer" => json!(1),
                "number" => json!(1.0),
                "boolean" => json!(true),
                "array" => json!([]),
                "object" => json!({}),
                _ => json!("x"),
            };
            (param.name.to_string(), value)
        })
        .collect()
}

#[test]
fn every_action_requires_credentials() {
    for registered in google_docs::tools() {
        let mock = Arc::new(MockHttpClient::new());
        let ctx = no_key_context(mock);
        let value = futures::executor::block_on(registered.call(required_args(&registered), &ctx));
        assert_eq!(
            value,
            json!({
                "error": "Google Docs credentials not configured",
                "help": "Set GOOGLE_ACCESS_TOKEN environment variable or configure 'google' via credential store",
            }),
            "credential guard for {}",
            registered.definition.name
        );
    }
}

#[tokio::test]
async fn create_document_success_projects_metadata() {
    let response = json!({"documentId": "doc1", "title": "Spec"});
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &format!("{DOCS_API_BASE}/documents"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("google_docs_create_document")
        .call(args(&[("title", json!("Spec"))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({
            "document_id": "doc1",
            "title": "Spec",
            "document_url": "https://docs.google.com/document/d/doc1/edit",
        })
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Post,
        &format!("{DOCS_API_BASE}/documents"),
        Vec::new(),
        Some(json!({"title": "Spec"})),
        Duration::from_secs(30),
    );
}

#[tokio::test]
async fn get_document_success_returns_response() {
    let response = json!({"documentId": "doc1", "body": {"content": []}});
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &format!("{DOCS_API_BASE}/documents/doc1"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("google_docs_get_document")
        .call(args(&[("document_id", json!("doc1"))]), &ctx)
        .await;
    assert_eq!(value, response);
    assert_request(
        &mock.requests()[0],
        HttpMethod::Get,
        &format!("{DOCS_API_BASE}/documents/doc1"),
        Vec::new(),
        None,
        Duration::from_secs(30),
    );
}

#[tokio::test]
async fn insert_text_with_index_batches_one_request() {
    let response = json!({"replies": [{}]});
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &format!("{DOCS_API_BASE}/documents/doc1:batchUpdate"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("google_docs_insert_text")
        .call(
            args(&[
                ("document_id", json!("doc1")),
                ("text", json!("hi")),
                ("index", json!(3)),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(value, response);
    assert_request(
        &mock.requests()[0],
        HttpMethod::Post,
        &format!("{DOCS_API_BASE}/documents/doc1:batchUpdate"),
        Vec::new(),
        Some(json!({
            "requests": [{"insertText": {"location": {"index": 3}, "text": "hi"}}],
        })),
        Duration::from_secs(60),
    );
}

#[tokio::test]
async fn insert_text_without_index_reads_document_end() {
    let doc = json!({"body": {"content": [{"endIndex": 10}]}});
    let response = json!({"replies": [{}]});
    let mock = Arc::new(
        MockHttpClient::new()
            .with_response_for(
                HttpMethod::Get,
                &format!("{DOCS_API_BASE}/documents/doc1"),
                200,
                doc.to_string(),
            )
            .with_response_for(
                HttpMethod::Post,
                &format!("{DOCS_API_BASE}/documents/doc1:batchUpdate"),
                200,
                response.to_string(),
            ),
    );
    let ctx = context(mock.clone());

    let value = tool("google_docs_insert_text")
        .call(
            args(&[("document_id", json!("doc1")), ("text", json!("bye"))]),
            &ctx,
        )
        .await;
    assert_eq!(value, response);
    let requests = mock.requests();
    assert_eq!(requests.len(), 2);
    assert_request(
        &requests[0],
        HttpMethod::Get,
        &format!("{DOCS_API_BASE}/documents/doc1"),
        Vec::new(),
        None,
        Duration::from_secs(30),
    );
    assert_request(
        &requests[1],
        HttpMethod::Post,
        &format!("{DOCS_API_BASE}/documents/doc1:batchUpdate"),
        Vec::new(),
        Some(json!({
            "requests": [{"insertText": {"location": {"index": 9}, "text": "bye"}}],
        })),
        Duration::from_secs(60),
    );
}

#[tokio::test]
async fn replace_all_text_sums_occurrences() {
    let response = json!({
        "replies": [
            {"replaceAllText": {"occurrencesChanged": 2}},
            {"replaceAllText": {"occurrencesChanged": 1}},
            {},
        ]
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &format!("{DOCS_API_BASE}/documents/doc1:batchUpdate"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("google_docs_replace_all_text")
        .call(
            args(&[
                ("document_id", json!("doc1")),
                ("find_text", json!("{{Name}}")),
                ("replace_text", json!("Ada")),
                ("match_case", json!(false)),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({
            "document_id": "doc1",
            "find_text": "{{Name}}",
            "replace_text": "Ada",
            "occurrences_replaced": 3,
        })
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Post,
        &format!("{DOCS_API_BASE}/documents/doc1:batchUpdate"),
        Vec::new(),
        Some(json!({
            "requests": [{
                "replaceAllText": {
                    "containsText": {"text": "{{Name}}", "matchCase": false},
                    "replaceText": "Ada",
                }
            }],
        })),
        Duration::from_secs(60),
    );
}

#[tokio::test]
async fn insert_image_success_builds_object_size() {
    let response = json!({"replies": [{}]});
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &format!("{DOCS_API_BASE}/documents/doc1:batchUpdate"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("google_docs_insert_image")
        .call(
            args(&[
                ("document_id", json!("doc1")),
                ("image_uri", json!("https://example.com/a.png")),
                ("index", json!(2)),
                ("width_pt", json!(10.5)),
                ("height_pt", json!(20.0)),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(value, response);
    assert_request(
        &mock.requests()[0],
        HttpMethod::Post,
        &format!("{DOCS_API_BASE}/documents/doc1:batchUpdate"),
        Vec::new(),
        Some(json!({
            "requests": [{
                "insertInlineImage": {
                    "location": {"index": 2},
                    "uri": "https://example.com/a.png",
                    "objectSize": {
                        "width": {"magnitude": 10.5, "unit": "PT"},
                        "height": {"magnitude": 20.0, "unit": "PT"},
                    },
                }
            }],
        })),
        Duration::from_secs(60),
    );
}

#[tokio::test]
async fn format_text_success_builds_fields_in_order() {
    let response = json!({"replies": [{}]});
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &format!("{DOCS_API_BASE}/documents/doc1:batchUpdate"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("google_docs_format_text")
        .call(
            args(&[
                ("document_id", json!("doc1")),
                ("start_index", json!(1)),
                ("end_index", json!(5)),
                ("bold", json!(false)),
                ("font_size_pt", json!(12.0)),
                ("foreground_color_red", json!(1.0)),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(value, response);
    assert_request(
        &mock.requests()[0],
        HttpMethod::Post,
        &format!("{DOCS_API_BASE}/documents/doc1:batchUpdate"),
        Vec::new(),
        Some(json!({
            "requests": [{
                "updateTextStyle": {
                    "range": {"startIndex": 1, "endIndex": 5},
                    "textStyle": {
                        "bold": false,
                        "fontSize": {"magnitude": 12.0, "unit": "PT"},
                        "foregroundColor": {
                            "color": {"rgbColor": {"red": 1.0, "green": 0.0, "blue": 0.0}}
                        },
                    },
                    "fields": "bold,fontSize,foregroundColor",
                }
            }],
        })),
        Duration::from_secs(60),
    );
}

#[tokio::test]
async fn batch_update_success_parses_requests_json() {
    let response = json!({"replies": [{}]});
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &format!("{DOCS_API_BASE}/documents/doc1:batchUpdate"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());
    let requests = json!([{"deleteContentRange": {"range": {"startIndex": 1, "endIndex": 2}}}]);

    let value = tool("google_docs_batch_update")
        .call(
            args(&[
                ("document_id", json!("doc1")),
                ("requests_json", json!(requests.to_string())),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(value, response);
    assert_request(
        &mock.requests()[0],
        HttpMethod::Post,
        &format!("{DOCS_API_BASE}/documents/doc1:batchUpdate"),
        Vec::new(),
        Some(json!({"requests": requests})),
        Duration::from_secs(60),
    );
}

#[tokio::test]
async fn create_list_success_maps_numbered_preset() {
    let response = json!({"replies": [{}]});
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &format!("{DOCS_API_BASE}/documents/doc1:batchUpdate"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("google_docs_create_list")
        .call(
            args(&[
                ("document_id", json!("doc1")),
                ("start_index", json!(1)),
                ("end_index", json!(4)),
                ("list_type", json!("Numbered")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(value, response);
    assert_request(
        &mock.requests()[0],
        HttpMethod::Post,
        &format!("{DOCS_API_BASE}/documents/doc1:batchUpdate"),
        Vec::new(),
        Some(json!({
            "requests": [{
                "createParagraphBullets": {
                    "range": {"startIndex": 1, "endIndex": 4},
                    "bulletPreset": "NUMBERED_DECIMAL_ALPHA_ROMAN",
                }
            }],
        })),
        Duration::from_secs(60),
    );
}

#[tokio::test]
async fn add_comment_success_uses_drive_fields_query() {
    let response = json!({"id": "c1", "content": "note"});
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &format!("{DRIVE_API_BASE}/files/doc1/comments"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("google_docs_add_comment")
        .call(
            args(&[
                ("document_id", json!("doc1")),
                ("content", json!("note")),
                ("quoted_text", json!("quote")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(value, response);
    assert_request(
        &mock.requests()[0],
        HttpMethod::Post,
        &format!("{DRIVE_API_BASE}/files/doc1/comments"),
        q(&[("fields", "*")]),
        Some(json!({"content": "note", "quotedFileContent": {"value": "quote"}})),
        Duration::from_secs(30),
    );
}

#[tokio::test]
async fn list_comments_success_clamps_and_projects() {
    let response = json!({"comments": [{"id": "c1"}], "nextPageToken": "n2"});
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &format!("{DRIVE_API_BASE}/files/doc1/comments"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("google_docs_list_comments")
        .call(
            args(&[
                ("document_id", json!("doc1")),
                ("page_size", json!(500)),
                ("page_token", json!("tok")),
                ("include_deleted", json!(true)),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({
            "document_id": "doc1",
            "comments": [{"id": "c1"}],
            "next_page_token": "n2",
        })
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Get,
        &format!("{DRIVE_API_BASE}/files/doc1/comments"),
        q(&[
            ("fields", "comments(*),nextPageToken"),
            ("pageSize", "100"),
            ("includeDeleted", "true"),
            ("pageToken", "tok"),
        ]),
        None,
        Duration::from_secs(30),
    );
}

#[tokio::test]
async fn export_content_success_base64_encodes_bytes() {
    let body = "PDFBYTES";
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &format!("{DRIVE_API_BASE}/files/doc1/export"),
        200,
        body,
    ));
    let ctx = context(mock.clone());

    let value = tool("google_docs_export_content")
        .call(
            args(&[("document_id", json!("doc1")), ("format", json!("docx"))]),
            &ctx,
        )
        .await;
    let expected = base64::engine::general_purpose::STANDARD.encode(body.as_bytes());
    assert_eq!(
        value,
        json!({
            "document_id": "doc1",
            "mime_type": "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
            "content_base64": expected,
            "size_bytes": body.len(),
        })
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Get,
        &format!("{DRIVE_API_BASE}/files/doc1/export"),
        q(&[(
            "mimeType",
            "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        )]),
        None,
        Duration::from_secs(60),
    );
}

#[tokio::test]
async fn status_table_matches_upstream() {
    async fn call(status: u16, body: &str) -> Value {
        let mock = Arc::new(MockHttpClient::new().with_response_for(
            HttpMethod::Get,
            &format!("{DOCS_API_BASE}/documents/doc1"),
            status,
            body,
        ));
        let ctx = context(mock);
        tool("google_docs_get_document")
            .call(args(&[("document_id", json!("doc1"))]), &ctx)
            .await
    }

    assert_eq!(
        call(401, "{}").await,
        json!({"error": "Invalid or expired Google access token"})
    );
    assert_eq!(
        call(403, "{}").await,
        json!({
            "error": "Insufficient permissions. Check your Google API scopes. Required scopes: https://www.googleapis.com/auth/documents"
        })
    );
    assert_eq!(
        call(404, "{}").await,
        json!({"error": "Document not found"})
    );
    assert_eq!(
        call(429, "{}").await,
        json!({"error": "Google API rate limit exceeded. Try again later."})
    );
    assert_eq!(
        call(500, r#"{"error": {"message": "boom"}}"#).await,
        json!({"error": "Google Docs API error (HTTP 500): boom"})
    );
    assert_eq!(
        call(500, "plain body").await,
        json!({"error": "Google Docs API error (HTTP 500): plain body"})
    );
    assert_eq!(
        call(200, "not json").await,
        json!({"error": "Invalid JSON response: not json"})
    );
}

#[tokio::test]
async fn image_uri_validation_matches_upstream() {
    async fn call(uri: &str) -> Value {
        let mock = Arc::new(MockHttpClient::new());
        let ctx = context(mock.clone());
        let value = tool("google_docs_insert_image")
            .call(
                args(&[
                    ("document_id", json!("doc1")),
                    ("image_uri", json!(uri)),
                    ("index", json!(1)),
                ]),
                &ctx,
            )
            .await;
        assert!(mock.requests().is_empty(), "no request for {uri}");
        value
    }

    assert_eq!(
        call("   ").await,
        json!({"error": "Image URI cannot be empty"})
    );
    assert_eq!(
        call("example.com/a.png").await,
        json!({"error": "Invalid image URI: missing scheme. Use https:// or http://"})
    );
    assert_eq!(
        call("ftp://example.com/a.png").await,
        json!({"error": "Invalid image URI scheme: 'ftp'. Only https, http are allowed."})
    );
    assert_eq!(
        call("https://exa mple.com/a.png").await,
        json!({"error": "Invalid image URI format: 'https://exa mple.com/a.png'"})
    );
}

#[tokio::test]
async fn validation_errors_make_no_request() {
    let mock = Arc::new(MockHttpClient::new());
    let ctx = context(mock.clone());

    let value = tool("google_docs_replace_all_text")
        .call(
            args(&[
                ("document_id", json!("doc1")),
                ("find_text", json!("")),
                ("replace_text", json!("x")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(value, json!({"error": "find_text cannot be empty"}));

    let value = tool("google_docs_format_text")
        .call(
            args(&[
                ("document_id", json!("doc1")),
                ("start_index", json!(1)),
                ("end_index", json!(2)),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(value, json!({"error": "No formatting options specified"}));

    let value = tool("google_docs_batch_update")
        .call(
            args(&[
                ("document_id", json!("doc1")),
                ("requests_json", json!("{")),
            ]),
            &ctx,
        )
        .await;
    let message = value["error"].as_str().expect("error string");
    assert!(
        message.starts_with("Invalid JSON: "),
        "unexpected message: {message}"
    );

    let value = tool("google_docs_batch_update")
        .call(
            args(&[
                ("document_id", json!("doc1")),
                ("requests_json", json!("{}")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({"error": "requests_json must be a JSON array of request objects"})
    );
    assert!(mock.requests().is_empty());
}

#[tokio::test]
async fn transport_failures_redact_the_token() {
    let mock = Arc::new(
        MockHttpClient::new()
            .with_timeout_for(HttpMethod::Get, &format!("{DOCS_API_BASE}/documents/doc1")),
    );
    let ctx = context(mock);
    let value = tool("google_docs_get_document")
        .call(args(&[("document_id", json!("doc1"))]), &ctx)
        .await;
    assert_eq!(value, json!({"error": "Request timed out"}));

    let message = format!("dns failure for {TOKEN}");
    let mock = Arc::new(MockHttpClient::new().with_network_error_for(
        HttpMethod::Get,
        &format!("{DOCS_API_BASE}/documents/doc1"),
        &message,
    ));
    let ctx = context(mock);
    let value = tool("google_docs_get_document")
        .call(args(&[("document_id", json!("doc1"))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({"error": "Network error: dns failure for [REDACTED]"})
    );
}

#[tokio::test]
async fn export_non_200_uses_the_shared_error_table() {
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &format!("{DRIVE_API_BASE}/files/doc1/export"),
        404,
        "{}",
    ));
    let ctx = context(mock);
    let value = tool("google_docs_export_content")
        .call(args(&[("document_id", json!("doc1"))]), &ctx)
        .await;
    assert_eq!(value, json!({"error": "Document not found"}));
}

#[tokio::test]
async fn append_failure_propagates_before_batch_update() {
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &format!("{DOCS_API_BASE}/documents/doc1"),
        404,
        "{}",
    ));
    let ctx = context(mock.clone());
    let value = tool("google_docs_insert_text")
        .call(
            args(&[("document_id", json!("doc1")), ("text", json!("x"))]),
            &ctx,
        )
        .await;
    assert_eq!(value, json!({"error": "Document not found"}));
    assert_eq!(mock.requests().len(), 1);
}
