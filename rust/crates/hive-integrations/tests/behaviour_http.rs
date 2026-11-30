//! Behaviour parity for the HTTP batch (TOOL-03/TOOL-04): Docker Hub tools,
//! the security-headers scanner, and the transport features they need
//! (DELETE, response headers, redirect policy).

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Map, Value, json};

use hive_integrations::catalog::ToolContext;
use hive_integrations::credentials::{CredentialAdapter, EnvCredentials, NoCredentials};
use hive_integrations::http::{HttpMethod, MockHttpClient};
use hive_integrations::tools::{docker_hub, http_headers};

const HUB_SEARCH: &str = "https://hub.docker.com/v2/search/repositories";
const HUB_REPOS: &str = "https://hub.docker.com/v2/repositories/library";
const HUB_TAGS: &str = "https://hub.docker.com/v2/repositories/library/nginx/tags";
const HUB_REPO: &str = "https://hub.docker.com/v2/repositories/library/nginx";
const HUB_TAG: &str = "https://hub.docker.com/v2/repositories/library/nginx/tags/latest";

fn context(mock: impl Into<Arc<MockHttpClient>>) -> ToolContext {
    ToolContext::new(mock.into(), Arc::new(NoCredentials))
}

fn context_with_token(mock: impl Into<Arc<MockHttpClient>>, token: &str) -> ToolContext {
    let credentials = EnvCredentials::for_testing(&[("docker_hub", token)]);
    ToolContext::new(mock.into(), Arc::new(credentials))
}

fn args(pairs: &[(&str, Value)]) -> Map<String, Value> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_string(), value.clone()))
        .collect()
}

fn auth_headers(token: &str) -> Vec<(String, String)> {
    vec![
        ("Authorization".to_string(), format!("Bearer {token}")),
        ("Content-Type".to_string(), "application/json".to_string()),
    ]
}

#[tokio::test]
async fn docker_hub_search_projects_results_and_sends_upstream_headers() {
    let body = json!({
        "results": [{
            "repo_name": "nginx",
            "short_description": "Official build of Nginx.",
            "star_count": 20000,
            "is_official": true,
            "is_automated": false,
            "pull_count": 1_000_000_000u64
        }]
    })
    .to_string();
    let mock = Arc::new(MockHttpClient::new().with_response(HUB_SEARCH, 200, body));
    let ctx = context_with_token(mock.clone(), "tok");

    let value = docker_hub::tools()[0]
        .call(
            args(&[("query", json!("nginx")), ("max_results", json!(500))]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({
            "query": "nginx",
            "results": [{
                "repo_name": "nginx",
                "short_description": "Official build of Nginx.",
                "star_count": 20000,
                "is_official": true,
                "is_automated": false,
                "pull_count": 1_000_000_000u64
            }]
        })
    );

    let requests = mock.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method, HttpMethod::Get);
    assert_eq!(
        requests[0].query,
        vec![
            ("query".to_string(), "nginx".to_string()),
            ("page_size".to_string(), "100".to_string()),
        ]
    );
    assert_eq!(requests[0].headers, auth_headers("tok"));
    assert_eq!(requests[0].timeout, Duration::from_secs(30));
}

#[tokio::test]
async fn docker_hub_requires_a_token() {
    let ctx = context(MockHttpClient::new());
    let value = docker_hub::tools()[0]
        .call(args(&[("query", json!("nginx"))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({
            "error": "DOCKER_HUB_TOKEN not set",
            "help": "Create a PAT at https://hub.docker.com/settings/security",
        })
    );
}

#[tokio::test]
async fn docker_hub_status_errors_match_upstream_text() {
    let cases = [
        (
            401u16,
            json!({"error": "Unauthorized. Check your DOCKER_HUB_TOKEN."}),
        ),
        (404, json!({"error": "Not found"})),
        (500, json!({"error": "Docker Hub API error 500: boom"})),
    ];
    for (status, expected) in cases {
        let ctx = context_with_token(
            MockHttpClient::new().with_response(HUB_SEARCH, status, "boom"),
            "tok",
        );
        let value = docker_hub::tools()[0]
            .call(args(&[("query", json!("nginx"))]), &ctx)
            .await;
        assert_eq!(value, expected, "status {status}");
    }
}

#[tokio::test]
async fn docker_hub_list_repos_requires_namespace() {
    let ctx = context_with_token(MockHttpClient::new(), "tok");
    let value = docker_hub::tools()[1]
        .call(args(&[("namespace", json!(""))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({"error": "namespace is required (or set DOCKER_HUB_USERNAME)"})
    );
}

#[tokio::test]
async fn docker_hub_list_repos_projects_fields() {
    let body = json!({
        "results": [{
            "name": "nginx",
            "namespace": "library",
            "description": "Official build",
            "star_count": 1,
            "pull_count": 2,
            "last_updated": "2026-11-30T00:00:00Z",
            "is_private": false
        }]
    })
    .to_string();
    let ctx = context_with_token(
        MockHttpClient::new().with_response(HUB_REPOS, 200, body),
        "tok",
    );
    let value = docker_hub::tools()[1]
        .call(args(&[("namespace", json!("library"))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({
            "namespace": "library",
            "repos": [{
                "name": "nginx",
                "namespace": "library",
                "description": "Official build",
                "star_count": 1,
                "pull_count": 2,
                "last_updated": "2026-11-30T00:00:00Z",
                "is_private": false
            }]
        })
    );
}

#[tokio::test]
async fn docker_hub_list_tags_uses_first_image_digest() {
    let body = json!({
        "results": [{
            "name": "latest",
            "full_size": 123,
            "last_updated": "2026-11-30T00:00:00Z",
            "images": [{"digest": "sha256:abc"}, {"digest": "sha256:def"}]
        }, {
            "name": "1.0",
            "full_size": 100,
            "last_updated": "2026-11-29T00:00:00Z",
            "images": []
        }]
    })
    .to_string();
    let mock = Arc::new(MockHttpClient::new().with_response(HUB_TAGS, 200, body));
    let ctx = context_with_token(mock.clone(), "tok");
    let value = docker_hub::tools()[2]
        .call(args(&[("repository", json!("library/nginx"))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({
            "repository": "library/nginx",
            "tags": [
                {
                    "name": "latest",
                    "full_size": 123,
                    "last_updated": "2026-11-30T00:00:00Z",
                    "digest": "sha256:abc"
                },
                {
                    "name": "1.0",
                    "full_size": 100,
                    "last_updated": "2026-11-29T00:00:00Z",
                    "digest": ""
                }
            ]
        })
    );
    assert_eq!(
        mock.requests()[0].query,
        vec![
            ("page_size".to_string(), "25".to_string()),
            ("ordering".to_string(), "-last_updated".to_string()),
        ]
    );
}

#[tokio::test]
async fn docker_hub_get_repo_truncates_full_description() {
    let long = "x".repeat(2500);
    let body = json!({
        "name": "nginx",
        "namespace": "library",
        "full_description": long,
    })
    .to_string();
    let ctx = context_with_token(
        MockHttpClient::new().with_response(HUB_REPO, 200, body),
        "tok",
    );
    let value = docker_hub::tools()[3]
        .call(args(&[("repository", json!("library/nginx"))]), &ctx)
        .await;
    let description = value["full_description"].as_str().expect("description");
    assert_eq!(description.chars().count(), 2003);
    assert!(description.ends_with("..."));
}

#[tokio::test]
async fn docker_hub_get_tag_detail_projects_images() {
    let body = json!({
        "name": "latest",
        "full_size": 10,
        "last_updated": "2026-11-30T00:00:00Z",
        "last_updater_username": "bot",
        "images": [{
            "architecture": "amd64",
            "os": "linux",
            "size": 100,
            "digest": "sha256:abc",
            "status": "active",
            "last_pushed": "2026-11-30T00:00:00Z"
        }]
    })
    .to_string();
    let ctx = context_with_token(
        MockHttpClient::new().with_response(HUB_TAG, 200, body),
        "tok",
    );
    let value = docker_hub::tools()[4]
        .call(
            args(&[
                ("repository", json!("library/nginx")),
                ("tag", json!("latest")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(value["tag"], "latest");
    assert_eq!(value["image_count"], 1);
    assert_eq!(value["images"][0]["architecture"], "amd64");
    assert_eq!(value["images"][0]["digest"], "sha256:abc");
}

#[tokio::test]
async fn docker_hub_delete_tag_maps_204_and_404() {
    let mock =
        Arc::new(MockHttpClient::new().with_response_for(HttpMethod::Delete, HUB_TAG, 204, ""));
    let ctx = context_with_token(mock.clone(), "tok");
    let value = docker_hub::tools()[5]
        .call(
            args(&[
                ("repository", json!("library/nginx")),
                ("tag", json!("latest")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({"repository": "library/nginx", "tag": "latest", "status": "deleted"})
    );
    assert_eq!(mock.requests()[0].method, HttpMethod::Delete);

    let ctx_404 = context_with_token(
        MockHttpClient::new().with_response_for(HttpMethod::Delete, HUB_TAG, 404, ""),
        "tok",
    );
    let value = docker_hub::tools()[5]
        .call(
            args(&[
                ("repository", json!("library/nginx")),
                ("tag", json!("latest")),
            ]),
            &ctx_404,
        )
        .await;
    assert_eq!(value, json!({"error": "Not found"}));
}

#[tokio::test]
async fn docker_hub_delete_tag_error_status_with_empty_body_reports_deletion() {
    // Parity: upstream checks `204 or not resp.content` before `status >= 400`,
    // so a 500 with an empty body still reports deletion...
    let ctx_empty_500 = context_with_token(
        MockHttpClient::new().with_response_for(HttpMethod::Delete, HUB_TAG, 500, ""),
        "tok",
    );
    let value = docker_hub::tools()[5]
        .call(
            args(&[
                ("repository", json!("library/nginx")),
                ("tag", json!("latest")),
            ]),
            &ctx_empty_500,
        )
        .await;
    assert_eq!(
        value,
        json!({"repository": "library/nginx", "tag": "latest", "status": "deleted"})
    );

    // ...while a 500 with a body is an error.
    let ctx_body_500 = context_with_token(
        MockHttpClient::new().with_response_for(HttpMethod::Delete, HUB_TAG, 500, "boom"),
        "tok",
    );
    let value = docker_hub::tools()[5]
        .call(
            args(&[
                ("repository", json!("library/nginx")),
                ("tag", json!("latest")),
            ]),
            &ctx_body_500,
        )
        .await;
    assert_eq!(value, json!({"error": "Docker Hub API error 500: boom"}));
}

#[tokio::test]
async fn docker_hub_list_webhooks_projects_hooks() {
    let body = json!({
        "results": [{
            "id": "wh-1",
            "name": "deploy",
            "active": true,
            "expect_final_callback": false,
            "created_date": "2026-11-30T00:00:00Z",
            "webhooks": [{"hook_url": "https://ci.example.com/hook"}]
        }]
    })
    .to_string();
    let url = "https://hub.docker.com/v2/repositories/library/nginx/webhooks";
    let ctx = context_with_token(MockHttpClient::new().with_response(url, 200, body), "tok");
    let value = docker_hub::tools()[6]
        .call(args(&[("repository", json!("library/nginx"))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({
            "repository": "library/nginx",
            "webhooks": [{
                "id": "wh-1",
                "name": "deploy",
                "active": true,
                "expect_final_callback": false,
                "hook_urls": ["https://ci.example.com/hook"],
                "created_at": "2026-11-30T00:00:00Z"
            }],
            "count": 1,
        })
    );
}

fn header(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_string(), (*value).to_string()))
        .collect()
}

#[tokio::test]
async fn http_headers_scan_reports_present_missing_and_leaky() {
    let headers = header(&[
        ("Content-Security-Policy", "default-src 'self'"),
        ("X-Frame-Options", "DENY"),
        ("Server", "nginx/1.2"),
        ("X-XSS-Protection", "1; mode=block"),
    ]);
    let mock = Arc::new(MockHttpClient::new().with_response_headers(
        HttpMethod::Get,
        "https://example.com",
        200,
        headers,
        "<html></html>",
    ));
    let ctx = context(mock.clone());

    let value = http_headers::scan(&args(&[("url", json!("example.com"))]), &ctx).await;
    assert_eq!(value["url"], "https://example.com");
    assert_eq!(value["status_code"], 200);
    assert_eq!(
        value["headers_present"],
        json!([
            "Content-Security-Policy",
            "X-Frame-Options",
            "X-XSS-Protection (deprecated)"
        ])
    );
    let missing = value["headers_missing"].as_array().expect("missing");
    assert_eq!(missing.len(), 4);
    assert_eq!(missing[0]["header"], "Strict-Transport-Security");
    assert_eq!(
        value["leaky_headers"],
        json!([{
            "header": "Server",
            "value": "nginx/1.2",
            "severity": "low",
            "remediation": "Remove or genericize the Server header to avoid version disclosure.",
        }])
    );
    assert_eq!(
        value["grade_input"],
        json!({
            "hsts": false,
            "csp": true,
            "x_frame_options": true,
            "x_content_type_options": false,
            "referrer_policy": false,
            "permissions_policy": false,
            "no_leaky_headers": false,
        })
    );

    let requests = mock.requests();
    assert_eq!(requests[0].url, "https://example.com");
    assert!(
        requests[0].follow_redirects,
        "default follow_redirects=true"
    );
    assert_eq!(requests[0].timeout, Duration::from_secs(15));
}

#[tokio::test]
async fn http_headers_scan_honours_follow_redirects_false() {
    let mock = Arc::new(MockHttpClient::new().with_response_headers(
        HttpMethod::Get,
        "https://example.com",
        200,
        Vec::new(),
        "",
    ));
    let ctx = context(mock.clone());
    let _ = http_headers::scan(
        &args(&[
            ("url", json!("https://example.com")),
            ("follow_redirects", json!(false)),
        ]),
        &ctx,
    )
    .await;
    assert!(!mock.requests()[0].follow_redirects);
}

#[tokio::test]
async fn http_headers_scan_error_paths_match_upstream() {
    let ctx_network =
        context(MockHttpClient::new().with_network_error("https://example.com", "boom"));
    assert_eq!(
        http_headers::scan(&args(&[("url", json!("example.com"))]), &ctx_network).await,
        json!({"error": "Connection failed: boom"})
    );

    let ctx_timeout = context(MockHttpClient::new().with_timeout("https://example.com"));
    assert_eq!(
        http_headers::scan(&args(&[("url", json!("example.com"))]), &ctx_timeout).await,
        json!({"error": "Request to https://example.com timed out"})
    );

    // Non-connect request errors use the generic upstream branch.
    let ctx_other = context(MockHttpClient::new().with_other_error_for(
        HttpMethod::Get,
        "https://example.com",
        "weird",
    ));
    assert_eq!(
        http_headers::scan(&args(&[("url", json!("example.com"))]), &ctx_other).await,
        json!({"error": "Request failed: weird"})
    );
}

#[test]
fn env_credentials_resolve_overrides_before_environment() {
    let credentials = EnvCredentials::for_testing(&[("docker_hub", "tok")]);
    assert_eq!(credentials.get("docker_hub").as_deref(), Some("tok"));
    assert_eq!(NoCredentials.get("docker_hub"), None);
}
