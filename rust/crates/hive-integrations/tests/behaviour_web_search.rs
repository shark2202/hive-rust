//! Behaviour parity for the web search module (TOOL-03): provider dispatch
//! (`auto` → Brave → Google), request construction for both providers, result
//! projection and every upstream error/validation dictionary.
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
use hive_integrations::tools::web_search;
use hive_integrations::tools::web_search::{BRAVE_URL, GOOGLE_URL, TIMEOUT};

fn tool(name: &str) -> RegisteredTool {
    web_search::tools()
        .into_iter()
        .find(|registered| registered.definition.name == name)
        .unwrap_or_else(|| panic!("missing tool {name}"))
}

fn context(mock: Arc<MockHttpClient>, credentials: &[(&str, &str)]) -> ToolContext {
    ToolContext::new(mock, Arc::new(EnvCredentials::for_testing(credentials)))
}

/// No provider credentials. Explicit empty overrides keep the tests hermetic
/// even when the provider environment variables are set.
fn no_credentials(mock: Arc<MockHttpClient>) -> ToolContext {
    context(
        mock,
        &[
            ("google_search", ""),
            ("google_cse", ""),
            ("brave_search", ""),
        ],
    )
}

fn google_credentials(mock: Arc<MockHttpClient>) -> ToolContext {
    context(
        mock,
        &[
            ("google_search", "g-key"),
            ("google_cse", "cse-id"),
            ("brave_search", ""),
        ],
    )
}

fn brave_credentials(mock: Arc<MockHttpClient>) -> ToolContext {
    context(
        mock,
        &[
            ("google_search", ""),
            ("google_cse", ""),
            ("brave_search", "b-key"),
        ],
    )
}

fn both_credentials(mock: Arc<MockHttpClient>) -> ToolContext {
    context(
        mock,
        &[
            ("google_search", "g-key"),
            ("google_cse", "cse-id"),
            ("brave_search", "b-key"),
        ],
    )
}

fn args(pairs: &[(&str, Value)]) -> Map<String, Value> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_string(), value.clone()))
        .collect()
}

fn pair(name: &str, value: &str) -> (String, String) {
    (name.to_string(), value.to_string())
}

fn google_body() -> String {
    json!({
        "items": [
            {"title": "Rust", "link": "https://rust-lang.org", "snippet": "A language"},
            {"title": "Docs", "link": "https://doc.rust-lang.org", "snippet": "Reference"},
        ]
    })
    .to_string()
}

fn brave_body() -> String {
    json!({
        "web": {"results": [
            {"title": "Rust", "url": "https://rust-lang.org", "description": "A language"},
        ]}
    })
    .to_string()
}

#[tokio::test]
async fn google_search_projects_results_and_sends_upstream_query() {
    let mock = Arc::new(MockHttpClient::new().with_response(GOOGLE_URL, 200, google_body()));
    let ctx = google_credentials(mock.clone());

    let value = tool("web_search")
        .call(
            args(&[
                ("query", json!("rust")),
                ("num_results", json!(15)),
                ("country", json!("id")),
                ("language", json!("id")),
                ("provider", json!("google")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({
            "query": "rust",
            "results": [
                {"title": "Rust", "url": "https://rust-lang.org", "snippet": "A language"},
                {"title": "Docs", "url": "https://doc.rust-lang.org", "snippet": "Reference"},
            ],
            "total": 2,
            "provider": "google"
        })
    );

    let requests = mock.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method, HttpMethod::Get);
    assert_eq!(requests[0].url, GOOGLE_URL);
    assert_eq!(
        requests[0].query,
        vec![
            pair("key", "g-key"),
            pair("cx", "cse-id"),
            pair("q", "rust"),
            // `num_results` is clamped to 10 for Google.
            pair("num", "10"),
            pair("lr", "lang_id"),
            pair("gl", "id"),
        ]
    );
    assert!(requests[0].headers.is_empty());
    assert_eq!(requests[0].timeout, TIMEOUT);
}

#[tokio::test]
async fn google_search_defaults_and_truncation_follow_python_slices() {
    let mock = Arc::new(MockHttpClient::new().with_response(GOOGLE_URL, 200, google_body()));
    let ctx = google_credentials(mock.clone());

    let value = tool("web_search")
        .call(
            args(&[
                ("query", json!("rust")),
                ("num_results", json!(1)),
                ("provider", json!("google")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(value["total"], 1);
    assert_eq!(value["results"].as_array().map(Vec::len), Some(1));
    assert_eq!(
        mock.requests()[0].query,
        vec![
            pair("key", "g-key"),
            pair("cx", "cse-id"),
            pair("q", "rust"),
            pair("num", "1"),
            pair("lr", "lang_en"),
            pair("gl", "us"),
        ]
    );
    assert_eq!(mock.requests()[0].timeout, Duration::from_secs(30));
}

#[tokio::test]
async fn brave_search_projects_results_and_sends_upstream_headers() {
    let mock = Arc::new(MockHttpClient::new().with_response(BRAVE_URL, 200, brave_body()));
    let ctx = brave_credentials(mock.clone());

    let value = tool("web_search")
        .call(
            args(&[
                ("query", json!("rust")),
                ("num_results", json!(30)),
                ("country", json!("de")),
                ("provider", json!("brave")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({
            "query": "rust",
            "results": [
                {"title": "Rust", "url": "https://rust-lang.org", "snippet": "A language"},
            ],
            "total": 1,
            "provider": "brave"
        })
    );

    let requests = mock.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].url, BRAVE_URL);
    assert_eq!(
        requests[0].query,
        vec![
            pair("q", "rust"),
            // `num_results` is clamped to 20 for Brave.
            pair("count", "20"),
            pair("country", "de"),
        ]
    );
    assert_eq!(
        requests[0].headers,
        vec![
            pair("X-Subscription-Token", "b-key"),
            pair("Accept", "application/json"),
        ]
    );
    assert_eq!(requests[0].timeout, TIMEOUT);
}

#[tokio::test]
async fn auto_prefers_brave_when_both_providers_are_configured() {
    let mock = Arc::new(MockHttpClient::new().with_response(BRAVE_URL, 200, brave_body()));
    let ctx = both_credentials(mock.clone());

    let value = tool("web_search")
        .call(args(&[("query", json!("rust"))]), &ctx)
        .await;
    assert_eq!(value["provider"], "brave");
    let requests = mock.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].url, BRAVE_URL);
}

#[tokio::test]
async fn auto_falls_back_to_google() {
    let mock = Arc::new(MockHttpClient::new().with_response(GOOGLE_URL, 200, google_body()));
    let ctx = google_credentials(mock.clone());

    let value = tool("web_search")
        .call(
            args(&[("query", json!("rust")), ("provider", json!("auto"))]),
            &ctx,
        )
        .await;
    assert_eq!(value["provider"], "google");
    assert_eq!(mock.requests()[0].url, GOOGLE_URL);
}

#[tokio::test]
async fn auto_without_credentials_returns_help_and_makes_no_request() {
    let mock = Arc::new(MockHttpClient::new());
    let ctx = no_credentials(mock.clone());
    let value = tool("web_search")
        .call(args(&[("query", json!("rust"))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({
            "error": "No search credentials configured",
            "help": "Set either GOOGLE_API_KEY+GOOGLE_CSE_ID or BRAVE_SEARCH_API_KEY",
        })
    );
    assert!(mock.requests().is_empty());
}

#[tokio::test]
async fn explicit_provider_requires_its_credentials() {
    let mock = Arc::new(MockHttpClient::new());
    let ctx = brave_credentials(mock.clone());
    assert_eq!(
        tool("web_search")
            .call(
                args(&[("query", json!("rust")), ("provider", json!("google"))]),
                &ctx,
            )
            .await,
        json!({
            "error": "Google credentials not configured",
            "help": "Set GOOGLE_API_KEY and GOOGLE_CSE_ID environment variables",
        })
    );

    let mock = Arc::new(MockHttpClient::new());
    let ctx = google_credentials(mock.clone());
    assert_eq!(
        tool("web_search")
            .call(
                args(&[("query", json!("rust")), ("provider", json!("brave"))]),
                &ctx,
            )
            .await,
        json!({
            "error": "Brave credentials not configured",
            "help": "Set BRAVE_SEARCH_API_KEY environment variable",
        })
    );
    assert!(mock.requests().is_empty());
}

#[tokio::test]
async fn validates_query_length_and_presence() {
    let mock = Arc::new(MockHttpClient::new());
    let ctx = both_credentials(mock.clone());
    assert_eq!(
        tool("web_search")
            .call(args(&[("query", json!(""))]), &ctx)
            .await,
        json!({"error": "Query must be 1-500 characters"})
    );
    // 501 characters (not bytes) is rejected.
    assert_eq!(
        tool("web_search")
            .call(args(&[("query", json!("é".repeat(501)))]), &ctx)
            .await,
        json!({"error": "Query must be 1-500 characters"})
    );
    // 500 multi-byte characters are accepted; the mock has no response, so the
    // request fails at the transport layer (proving validation passed).
    let value = tool("web_search")
        .call(args(&[("query", json!("é".repeat(500)))]), &ctx)
        .await;
    assert!(
        value["error"]
            .as_str()
            .unwrap_or_default()
            .starts_with("Network error: "),
        "unexpected payload: {value}"
    );
}

#[tokio::test]
async fn google_status_errors_match_upstream_text() {
    let cases = [
        (401u16, json!({"error": "Invalid Google API key"})),
        (
            403,
            json!({"error": "Google API key not authorized or quota exceeded"}),
        ),
        (500, json!({"error": "Google API request failed: HTTP 500"})),
    ];
    for (status, expected) in cases {
        let mock = Arc::new(MockHttpClient::new().with_response(GOOGLE_URL, status, "boom"));
        let ctx = google_credentials(mock);
        assert_eq!(
            tool("web_search")
                .call(
                    args(&[("query", json!("rust")), ("provider", json!("google"))]),
                    &ctx,
                )
                .await,
            expected,
            "status {status}"
        );
    }
}

#[tokio::test]
async fn brave_status_errors_match_upstream_text() {
    let cases = [
        (401u16, json!({"error": "Invalid Brave API key"})),
        (500, json!({"error": "Brave API request failed: HTTP 500"})),
    ];
    for (status, expected) in cases {
        let mock = Arc::new(MockHttpClient::new().with_response(BRAVE_URL, status, "boom"));
        let ctx = brave_credentials(mock);
        assert_eq!(
            tool("web_search")
                .call(
                    args(&[("query", json!("rust")), ("provider", json!("brave"))]),
                    &ctx,
                )
                .await,
            expected,
            "status {status}"
        );
    }
}

#[tokio::test]
async fn google_rate_limit_retries_three_times_then_reports_upstream_text() {
    // Upstream retries a 429 three times (1 s, 2 s, 4 s) before reporting.
    let mock = Arc::new(MockHttpClient::new().with_response(GOOGLE_URL, 429, ""));
    let ctx = google_credentials(mock.clone());
    assert_eq!(
        tool("web_search")
            .call(
                args(&[("query", json!("rust")), ("provider", json!("google"))]),
                &ctx,
            )
            .await,
        json!({"error": "Google rate limit exceeded. Try again later."})
    );
    // Initial attempt plus three retries.
    assert_eq!(mock.requests().len(), 4);
}

#[tokio::test]
async fn provides_timeout_network_and_decode_errors() {
    let mock = Arc::new(MockHttpClient::new().with_timeout(GOOGLE_URL));
    let ctx = google_credentials(mock);
    assert_eq!(
        tool("web_search")
            .call(
                args(&[("query", json!("rust")), ("provider", json!("google"))]),
                &ctx,
            )
            .await,
        json!({"error": "Search request timed out"})
    );

    let mock = Arc::new(MockHttpClient::new().with_network_error(GOOGLE_URL, "boom"));
    let ctx = google_credentials(mock);
    assert_eq!(
        tool("web_search")
            .call(
                args(&[("query", json!("rust")), ("provider", json!("google"))]),
                &ctx,
            )
            .await,
        json!({"error": "Network error: boom"})
    );

    let mock = Arc::new(MockHttpClient::new().with_response(GOOGLE_URL, 200, "not json"));
    let ctx = google_credentials(mock);
    let value = tool("web_search")
        .call(
            args(&[("query", json!("rust")), ("provider", json!("google"))]),
            &ctx,
        )
        .await;
    assert!(
        value["error"]
            .as_str()
            .unwrap_or_default()
            .starts_with("Search failed: "),
        "unexpected payload: {value}"
    );
}
