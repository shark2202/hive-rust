//! Behaviour parity for the Confluence module (TOOL-06).
//!
//! All requests go through `MockHttpClient` (R-020). Success cases assert the
//! complete returned JSON plus method, URL, query, Basic-auth headers, timeout
//! and body. Error cases cover credentials, required arguments, limit/version
//! validation, every status branch, empty-body handling and transport failures.

use std::sync::Arc;
use std::time::Duration;

use base64::Engine;
use serde_json::{Map, Value, json};

use hive_integrations::RegisteredTool;
use hive_integrations::catalog::ToolContext;
use hive_integrations::credentials::EnvCredentials;
use hive_integrations::http::{HttpMethod, MockHttpClient};
use hive_integrations::tools::confluence;

const DOMAIN: &str = "example.atlassian.net";
const EMAIL: &str = "me@example.com";
const TOKEN: &str = "confluence-secret";

fn tool(name: &str) -> RegisteredTool {
    confluence::tools()
        .into_iter()
        .find(|registered| registered.definition.name == name)
        .unwrap_or_else(|| panic!("missing tool {name}"))
}

fn context(mock: Arc<MockHttpClient>) -> ToolContext {
    let credentials = EnvCredentials::for_testing(&[
        ("confluence_domain", DOMAIN),
        ("confluence_email", EMAIL),
        ("confluence_token", TOKEN),
    ]);
    ToolContext::new(mock, Arc::new(credentials))
}

fn no_key_context(mock: Arc<MockHttpClient>) -> ToolContext {
    let credentials = EnvCredentials::for_testing(&[
        ("confluence_domain", ""),
        ("confluence_email", ""),
        ("confluence_token", ""),
    ]);
    ToolContext::new(mock, Arc::new(credentials))
}

fn args(pairs: &[(&str, Value)]) -> Map<String, Value> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_string(), value.clone()))
        .collect()
}

fn url(path: &str) -> String {
    format!("https://{DOMAIN}{path}")
}

fn expected_headers() -> Vec<(String, String)> {
    let encoded = base64::engine::general_purpose::STANDARD.encode(format!("{EMAIL}:{TOKEN}"));
    vec![
        ("Authorization".to_string(), format!("Basic {encoded}")),
        ("Content-Type".to_string(), "application/json".to_string()),
        ("Accept".to_string(), "application/json".to_string()),
    ]
}

fn body_of(request: &hive_integrations::http::RecordedRequest) -> Value {
    serde_json::from_str(request.body.as_deref().expect("body")).expect("json body")
}

#[tokio::test]
async fn confluence_list_spaces_projects_and_clamps_limit() {
    let body = json!({
        "results": [
            {"id": "1", "key": "DEV", "name": "Dev", "type": "global", "status": "current"}
        ]
    })
    .to_string();
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("/wiki/api/v2/spaces"),
        200,
        body,
    ));
    let ctx = context(mock.clone());

    let value = tool("confluence_list_spaces")
        .call(args(&[("limit", json!(999))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({
            "spaces": [{
                "id": "1",
                "key": "DEV",
                "name": "Dev",
                "type": "global",
                "status": "current",
            }],
            "count": 1,
        })
    );
    let requests = mock.requests();
    assert_eq!(requests[0].method, HttpMethod::Get);
    assert_eq!(requests[0].url, url("/wiki/api/v2/spaces"));
    assert_eq!(
        requests[0].query,
        vec![("limit".to_string(), "250".to_string())]
    );
    assert_eq!(requests[0].headers, expected_headers());
    assert_eq!(requests[0].timeout, Duration::from_secs(30));
}

#[tokio::test]
async fn confluence_list_pages_filters_by_space_and_title() {
    let body = json!({
        "results": [{
            "id": "p1",
            "title": "Page",
            "spaceId": "1",
            "status": "current",
            "version": {"number": 4},
            "createdAt": "2026-01-01"
        }]
    })
    .to_string();
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("/wiki/api/v2/spaces/1/pages"),
        200,
        body,
    ));
    let ctx = context(mock.clone());

    let value = tool("confluence_list_pages")
        .call(
            args(&[
                ("space_id", json!("1")),
                ("title", json!("Page")),
                ("limit", json!(2)),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({
            "pages": [{
                "id": "p1",
                "title": "Page",
                "space_id": "1",
                "status": "current",
                "version": 4,
                "created_at": "2026-01-01",
            }],
            "count": 1,
        })
    );
    assert_eq!(
        mock.requests()[0].query,
        vec![
            ("limit".to_string(), "2".to_string()),
            ("title".to_string(), "Page".to_string()),
        ]
    );
}

#[tokio::test]
async fn confluence_list_pages_without_space_uses_global_endpoint() {
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("/wiki/api/v2/pages"),
        200,
        json!({"results": []}).to_string(),
    ));
    let ctx = context(mock.clone());
    let value = tool("confluence_list_pages").call(args(&[]), &ctx).await;
    assert_eq!(value, json!({"pages": [], "count": 0}));
    assert_eq!(
        mock.requests()[0].query,
        vec![("limit".to_string(), "25".to_string())]
    );
}

#[tokio::test]
async fn confluence_get_page_extracts_requested_body_format() {
    let body = json!({
        "id": "p1",
        "title": "Page",
        "spaceId": "1",
        "status": "current",
        "version": {"number": 4},
        "createdAt": "2026-01-01",
        "body": {
            "view": {"value": "<p>view</p>"},
            "storage": {"value": "<p>storage</p>"}
        }
    })
    .to_string();
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("/wiki/api/v2/pages/p1"),
        200,
        body,
    ));
    let ctx = context(mock.clone());

    let value = tool("confluence_get_page")
        .call(
            args(&[("page_id", json!("p1")), ("body_format", json!("view"))]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({
            "id": "p1",
            "title": "Page",
            "space_id": "1",
            "status": "current",
            "version": 4,
            "body": "<p>view</p>",
            "created_at": "2026-01-01",
        })
    );
    assert_eq!(
        mock.requests()[0].query,
        vec![("body-format".to_string(), "view".to_string())]
    );
}

#[tokio::test]
async fn confluence_get_page_falls_back_and_truncates() {
    let long = "x".repeat(5001);
    let body = json!({
        "id": "p1",
        "title": "Page",
        "body": {"storage": {"value": long}}
    })
    .to_string();
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("/wiki/api/v2/pages/p1"),
        200,
        body,
    ));
    let ctx = context(mock.clone());

    let value = tool("confluence_get_page")
        .call(
            args(&[
                ("page_id", json!("p1")),
                ("body_format", json!("atlas_doc_format")),
            ]),
            &ctx,
        )
        .await;
    let body = value["body"].as_str().expect("body");
    assert_eq!(body.chars().count(), 5000 + "... (truncated)".len());
    assert!(body.ends_with("... (truncated)"));
    assert_eq!(value["version"], json!(0));
}

#[tokio::test]
async fn confluence_create_page_sends_payload() {
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &url("/wiki/api/v2/pages"),
        200,
        json!({"id": "p2", "title": "New"}).to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("confluence_create_page")
        .call(
            args(&[
                ("space_id", json!("1")),
                ("title", json!("New")),
                ("body", json!("<p>hi</p>")),
                ("parent_id", json!("p1")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({"id": "p2", "title": "New", "status": "created"})
    );
    assert_eq!(
        body_of(&mock.requests()[0]),
        json!({
            "spaceId": "1",
            "status": "current",
            "title": "New",
            "body": {"representation": "storage", "value": "<p>hi</p>"},
            "parentId": "p1",
        })
    );
}

#[tokio::test]
async fn confluence_search_builds_cql_and_truncates_excerpt() {
    let excerpt = "e".repeat(400);
    let body = json!({
        "results": [{
            "title": "Hit",
            "excerpt": excerpt,
            "content": {"id": "p1", "space": {"key": "DEV", "name": "Dev"}},
            "lastModified": "2026-01-01"
        }]
    })
    .to_string();
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("/wiki/rest/api/search"),
        200,
        body,
    ));
    let ctx = context(mock.clone());

    let value = tool("confluence_search")
        .call(
            args(&[
                ("query", json!("deploy")),
                ("space_key", json!("DEV")),
                ("limit", json!(100)),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(value["count"], json!(1));
    assert_eq!(value["results"][0]["title"], json!("Hit"));
    assert_eq!(value["results"][0]["page_id"], json!("p1"));
    assert_eq!(value["results"][0]["space_key"], json!("DEV"));
    assert_eq!(
        value["results"][0]["excerpt"]
            .as_str()
            .expect("excerpt")
            .len(),
        300
    );
    assert_eq!(
        mock.requests()[0].query,
        vec![
            (
                "cql".to_string(),
                "type = page AND text ~ \"deploy\" AND space = \"DEV\" ORDER BY lastModified desc"
                    .to_string()
            ),
            ("limit".to_string(), "50".to_string()),
        ]
    );
}

#[tokio::test]
async fn confluence_update_page_puts_versioned_payload() {
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Put,
        &url("/wiki/api/v2/pages/p1"),
        200,
        json!({"id": "p1", "title": "New", "version": {"number": 5}}).to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("confluence_update_page")
        .call(
            args(&[
                ("page_id", json!("p1")),
                ("title", json!("New")),
                ("body", json!("<p>new</p>")),
                ("version_number", json!(5)),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({"id": "p1", "title": "New", "version": 5, "status": "updated"})
    );
    let requests = mock.requests();
    assert_eq!(requests[0].method, HttpMethod::Put);
    assert_eq!(requests[0].url, url("/wiki/api/v2/pages/p1"));
    assert_eq!(
        body_of(&requests[0]),
        json!({
            "id": "p1",
            "status": "current",
            "title": "New",
            "body": {"representation": "storage", "value": "<p>new</p>"},
            "version": {"number": 5, "message": "Updated via API"},
        })
    );
}

#[tokio::test]
async fn confluence_delete_page_and_children() {
    let mock = Arc::new(
        MockHttpClient::new()
            .with_response_for(HttpMethod::Delete, &url("/wiki/api/v2/pages/p1"), 204, "")
            .with_response_for(
                HttpMethod::Get,
                &url("/wiki/api/v2/pages/p1/children"),
                200,
                json!({"results": [{"id": "c1", "title": "Child", "status": "current", "version": {"number": 2}}]}).to_string(),
            ),
    );
    let ctx = context(mock.clone());

    let deleted = tool("confluence_delete_page")
        .call(args(&[("page_id", json!("p1"))]), &ctx)
        .await;
    assert_eq!(deleted, json!({"page_id": "p1", "status": "deleted"}));

    let children = tool("confluence_get_page_children")
        .call(args(&[("page_id", json!("p1")), ("limit", json!(0))]), &ctx)
        .await;
    assert_eq!(
        children,
        json!({
            "children": [{
                "id": "c1",
                "title": "Child",
                "status": "current",
                "version": 2,
            }],
            "count": 1,
        })
    );
    assert_eq!(
        mock.requests()[1].query,
        vec![("limit".to_string(), "1".to_string())]
    );
}

#[tokio::test]
async fn confluence_empty_success_body_maps_to_status_ok() {
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Delete,
        &url("/wiki/api/v2/pages/p1"),
        200,
        "",
    ));
    let ctx = context(mock.clone());
    let value = tool("confluence_delete_page")
        .call(args(&[("page_id", json!("p1"))]), &ctx)
        .await;
    assert_eq!(value, json!({"page_id": "p1", "status": "deleted"}));
}

#[tokio::test]
async fn confluence_base_url_keeps_explicit_scheme() {
    assert_eq!(
        confluence::base_url("example.atlassian.net"),
        "https://example.atlassian.net"
    );
    assert_eq!(
        confluence::base_url("https://example.atlassian.net/"),
        "https://example.atlassian.net"
    );
}

#[tokio::test]
async fn confluence_requires_credentials_without_request() {
    let mock = Arc::new(MockHttpClient::new());
    let ctx = no_key_context(mock.clone());
    assert_eq!(
        tool("confluence_list_spaces").call(Map::new(), &ctx).await,
        json!({
            "error": "CONFLUENCE_DOMAIN, CONFLUENCE_EMAIL, and CONFLUENCE_API_TOKEN not set",
            "help": "Generate an API token at https://id.atlassian.com/manage/api-tokens",
        })
    );
    assert!(mock.requests().is_empty());
}

#[tokio::test]
async fn confluence_validates_required_arguments() {
    let mock = Arc::new(MockHttpClient::new());
    let ctx = context(mock.clone());

    assert_eq!(
        tool("confluence_get_page").call(Map::new(), &ctx).await,
        json!({"error": "page_id is required"})
    );
    assert_eq!(
        tool("confluence_create_page")
            .call(args(&[("space_id", json!("1"))]), &ctx)
            .await,
        json!({"error": "space_id, title, and body are required"})
    );
    assert_eq!(
        tool("confluence_search").call(Map::new(), &ctx).await,
        json!({"error": "query is required"})
    );
    assert_eq!(
        tool("confluence_update_page")
            .call(
                args(&[
                    ("page_id", json!("p1")),
                    ("title", json!("T")),
                    ("body", json!("b")),
                ]),
                &ctx,
            )
            .await,
        json!({"error": "version_number is required"})
    );
    assert_eq!(
        tool("confluence_update_page")
            .call(
                args(&[
                    ("page_id", json!("p1")),
                    ("title", json!("T")),
                    ("body", json!("b")),
                    ("version_number", json!(0)),
                ]),
                &ctx,
            )
            .await,
        json!({"error": "version_number must be >= 1"})
    );
    assert_eq!(
        tool("confluence_delete_page").call(Map::new(), &ctx).await,
        json!({"error": "page_id is required"})
    );
    assert_eq!(
        tool("confluence_get_page_children")
            .call(Map::new(), &ctx)
            .await,
        json!({"error": "page_id is required"})
    );
    assert!(mock.requests().is_empty());
}

#[tokio::test]
async fn confluence_status_and_transport_errors() {
    let target = url("/wiki/api/v2/pages/p1");
    for (status, message) in [
        (401, "Unauthorized. Check your Confluence credentials."),
        (404, "Not found"),
    ] {
        let ctx = context(Arc::new(MockHttpClient::new().with_response_for(
            HttpMethod::Get,
            &target,
            status,
            "ignored",
        )));
        assert_eq!(
            tool("confluence_get_page")
                .call(args(&[("page_id", json!("p1"))]), &ctx)
                .await,
            json!({"error": message})
        );
    }

    let ctx = context(Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &target,
        500,
        "boom",
    )));
    assert_eq!(
        tool("confluence_get_page")
            .call(args(&[("page_id", json!("p1"))]), &ctx)
            .await,
        json!({"error": "Confluence API error 500: boom"})
    );

    let ctx = context(Arc::new(
        MockHttpClient::new().with_timeout_for(HttpMethod::Get, &target),
    ));
    assert_eq!(
        tool("confluence_get_page")
            .call(args(&[("page_id", json!("p1"))]), &ctx)
            .await,
        json!({"error": "Request to Confluence timed out"})
    );

    let ctx = context(Arc::new(MockHttpClient::new().with_network_error_for(
        HttpMethod::Get,
        &target,
        "reset",
    )));
    assert_eq!(
        tool("confluence_get_page")
            .call(args(&[("page_id", json!("p1"))]), &ctx)
            .await,
        json!({"error": "Confluence request failed: reset"})
    );
}

#[tokio::test]
async fn confluence_invalid_success_body_reports_request_failed() {
    let ctx = context(Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("/wiki/api/v2/pages/p1"),
        200,
        "not json",
    )));
    let value = tool("confluence_get_page")
        .call(args(&[("page_id", json!("p1"))]), &ctx)
        .await;
    assert!(
        value["error"]
            .as_str()
            .expect("error")
            .starts_with("Confluence request failed: "),
        "unexpected: {value}"
    );
}
