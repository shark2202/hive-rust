//! Behaviour parity for the Prometheus module (TOOL-03).
//!
//! Every test drives the ported tools through `MockHttpClient`; no test touches
//! the public network (R-020). Assertions compare the complete returned JSON
//! object and the recorded request URL, query order, headers and timeout.

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Map, Value, json};

use hive_integrations::RegisteredTool;
use hive_integrations::catalog::ToolContext;
use hive_integrations::credentials::EnvCredentials;
use hive_integrations::http::{HttpMethod, MockHttpClient};
use hive_integrations::tools::prometheus;

const BASE: &str = "http://prometheus.test:9090";

fn tool(name: &str) -> RegisteredTool {
    prometheus::tools()
        .into_iter()
        .find(|registered| registered.definition.name == name)
        .unwrap_or_else(|| panic!("missing tool {name}"))
}

/// Build a context with the base URL and empty auth overrides. The empty
/// overrides keep auth headers hermetic even when the process environment has
/// `PROMETHEUS_*` variables.
fn context(mock: Arc<MockHttpClient>, base: &str, extra: &[(&str, &str)]) -> ToolContext {
    let mut values = vec![
        ("prometheus", base),
        ("PROMETHEUS_TOKEN", ""),
        ("PROMETHEUS_USERNAME", ""),
        ("PROMETHEUS_PASSWORD", ""),
    ];
    values.extend_from_slice(extra);
    ToolContext::new(mock, Arc::new(EnvCredentials::for_testing(&values)))
}

fn no_auth_context(mock: Arc<MockHttpClient>) -> ToolContext {
    context(mock, BASE, &[])
}

fn args(pairs: &[(&str, Value)]) -> Map<String, Value> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_string(), value.clone()))
        .collect()
}

fn url(path: &str) -> String {
    format!("{BASE}{path}")
}

#[test]
fn module_registers_both_actions_and_the_contract_defaults() {
    let tools = prometheus::tools();
    assert_eq!(tools.len(), 2);
    assert_eq!(tools[0].definition.name, "prometheus_query");
    assert_eq!(tools[1].definition.name, "prometheus_query_range");
    assert!(
        tools
            .iter()
            .all(|tool| tool.definition.module == "prometheus_tool")
    );
    let timeout = &tools[0].definition.params[1];
    assert_eq!(timeout.name, "timeout");
    assert_eq!(timeout.json_type, "integer");
    assert!(!timeout.required);
    assert_eq!(timeout.default, Some(json!(5)));
}

#[tokio::test]
async fn instant_query_returns_the_upstream_success_object() {
    let body = json!({
        "status": "success",
        "data": {
            "resultType": "vector",
            "result": [
                {"metric": {"__name__": "up"}, "value": [1700000000.0, "1"]}
            ]
        }
    });
    let mock =
        Arc::new(MockHttpClient::new().with_response(&url("/api/v1/query"), 200, body.to_string()));
    let ctx = no_auth_context(mock.clone());

    let value = tool("prometheus_query")
        .call(args(&[("query", json!("up"))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({
            "success": true,
            "query": "up",
            "result": [
                {"metric": {"__name__": "up"}, "value": [1700000000.0, "1"]}
            ],
            "raw": body,
        })
    );

    let requests = mock.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method, HttpMethod::Get);
    assert_eq!(requests[0].url, url("/api/v1/query"));
    assert_eq!(
        requests[0].query,
        vec![("query".to_string(), "up".to_string())]
    );
    assert!(requests[0].headers.is_empty());
    assert_eq!(requests[0].timeout, Duration::from_secs(5));
    assert!(!requests[0].follow_redirects);
}

#[tokio::test]
async fn range_query_uses_defaults_and_the_upstream_query_order() {
    let body = json!({
        "status": "success",
        "data": {"resultType": "matrix", "result": [{"values": [[123, "1"]]}]}
    });
    let mock = Arc::new(MockHttpClient::new().with_response(
        &url("/api/v1/query_range"),
        200,
        body.to_string(),
    ));
    let ctx = context(mock.clone(), "http://prometheus.test:9090/", &[]);

    let value = tool("prometheus_query_range")
        .call(
            args(&[
                ("query", json!("rate(http_requests_total[5m])")),
                ("start", json!("2026-01-01T00:00:00Z")),
                ("end", json!("2026-01-01T01:00:00Z")),
                ("timeout", json!(7)),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({
            "success": true,
            "query": "rate(http_requests_total[5m])",
            "start": "2026-01-01T00:00:00Z",
            "end": "2026-01-01T01:00:00Z",
            "step": "60s",
            "result": [{"values": [[123, "1"]]}],
            "raw": body,
        })
    );

    let requests = mock.requests();
    assert_eq!(requests[0].url, url("/api/v1/query_range"));
    assert_eq!(
        requests[0].query,
        vec![
            (
                "query".to_string(),
                "rate(http_requests_total[5m])".to_string()
            ),
            ("start".to_string(), "2026-01-01T00:00:00Z".to_string()),
            ("end".to_string(), "2026-01-01T01:00:00Z".to_string()),
            ("step".to_string(), "60s".to_string()),
        ]
    );
    assert_eq!(requests[0].timeout, Duration::from_secs(7));
}

#[tokio::test]
async fn query_validation_counts_characters_not_bytes() {
    // 1000 non-ASCII characters are valid (Python len counts code points).
    let mut query = "测".repeat(1000);
    let valid_query = query.clone();
    let mock = Arc::new(MockHttpClient::new().with_response(
        &url("/api/v1/query"),
        200,
        json!({"status": "success", "data": {"result": []}}).to_string(),
    ));
    let ctx = no_auth_context(mock.clone());
    let value = tool("prometheus_query")
        .call(args(&[("query", json!(valid_query))]), &ctx)
        .await;
    assert_eq!(value["success"], true);
    assert_eq!(mock.requests().len(), 1);

    query.push('x');
    let mock = Arc::new(MockHttpClient::new());
    let ctx = no_auth_context(mock.clone());
    let value = tool("prometheus_query")
        .call(args(&[("query", json!(query))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({"error": "Query must be between 1 and 1000 characters"})
    );

    let value = tool("prometheus_query")
        .call(args(&[("query", json!(""))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({"error": "Query must be between 1 and 1000 characters"})
    );
    assert!(mock.requests().is_empty());
}

#[tokio::test]
async fn range_query_requires_start_and_end_before_the_network() {
    let mock = Arc::new(MockHttpClient::new());
    let ctx = no_auth_context(mock.clone());
    for arguments in [
        args(&[("query", json!("up"))]),
        args(&[("query", json!("up")), ("start", json!(""))]),
        args(&[("query", json!("up")), ("end", json!("now"))]),
    ] {
        let value = tool("prometheus_query_range").call(arguments, &ctx).await;
        assert_eq!(value, json!({"error": "start and end time are required"}));
    }
    assert!(mock.requests().is_empty());
}

#[tokio::test]
async fn missing_base_url_returns_the_upstream_credential_dictionary() {
    let mock = Arc::new(MockHttpClient::new());
    let ctx = context(mock.clone(), "", &[]);
    let value = tool("prometheus_query")
        .call(args(&[("query", json!("up"))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({
            "error": "Missing required credential: Base URL of Prometheus server",
            "help": prometheus::CREDENTIAL_HELP,
            "success": false,
        })
    );
    assert!(mock.requests().is_empty());
    assert!(prometheus::CREDENTIAL_HELP.ends_with("don’t need it)\n"));
}

#[tokio::test]
async fn bearer_token_takes_priority_over_basic_auth() {
    let body = json!({"status": "success", "data": {"result": []}});
    let mock =
        Arc::new(MockHttpClient::new().with_response(&url("/api/v1/query"), 200, body.to_string()));
    let ctx = context(
        mock.clone(),
        BASE,
        &[
            ("PROMETHEUS_TOKEN", "secret-token"),
            ("PROMETHEUS_USERNAME", "admin"),
            ("PROMETHEUS_PASSWORD", "secret"),
        ],
    );
    tool("prometheus_query")
        .call(args(&[("query", json!("up"))]), &ctx)
        .await;
    assert_eq!(
        mock.requests()[0].headers,
        vec![(
            "Authorization".to_string(),
            "Bearer secret-token".to_string()
        )]
    );
}

#[tokio::test]
async fn basic_auth_encodes_username_and_password() {
    let body = json!({"status": "success", "data": {"result": []}});
    let mock = Arc::new(MockHttpClient::new().with_response(
        &url("/api/v1/query_range"),
        200,
        body.to_string(),
    ));
    let ctx = context(
        mock.clone(),
        BASE,
        &[
            ("PROMETHEUS_USERNAME", "admin"),
            ("PROMETHEUS_PASSWORD", "secret"),
        ],
    );
    tool("prometheus_query_range")
        .call(
            args(&[
                ("query", json!("up")),
                ("start", json!("1")),
                ("end", json!("2")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        mock.requests()[0].headers,
        vec![(
            "Authorization".to_string(),
            "Basic YWRtaW46c2VjcmV0".to_string()
        )]
    );
}

#[tokio::test]
async fn timeout_is_reset_when_out_of_range() {
    let body = json!({"status": "success", "data": {"result": []}});
    for (supplied, expected) in [
        (0, Duration::from_secs(5)),
        (31, Duration::from_secs(5)),
        (1, Duration::from_secs(1)),
        (30, Duration::from_secs(30)),
    ] {
        let mock = Arc::new(MockHttpClient::new().with_response(
            &url("/api/v1/query"),
            200,
            body.to_string(),
        ));
        let ctx = no_auth_context(mock.clone());
        tool("prometheus_query")
            .call(
                args(&[("query", json!("up")), ("timeout", json!(supplied))]),
                &ctx,
            )
            .await;
        assert_eq!(mock.requests()[0].timeout, expected, "timeout {supplied}");
    }
}

#[tokio::test]
async fn non_200_and_failed_status_keep_the_upstream_details() {
    let mock =
        Arc::new(MockHttpClient::new().with_response(&url("/api/v1/query"), 500, "Internal error"));
    let ctx = no_auth_context(mock);
    let value = tool("prometheus_query")
        .call(args(&[("query", json!("up"))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({"error": "Prometheus returned status 500", "details": "Internal error"})
    );

    let failed = json!({"status": "error", "error": "bad query"});
    let mock = Arc::new(MockHttpClient::new().with_response(
        &url("/api/v1/query_range"),
        200,
        failed.to_string(),
    ));
    let ctx = no_auth_context(mock);
    let value = tool("prometheus_query_range")
        .call(
            args(&[
                ("query", json!("up")),
                ("start", json!("1")),
                ("end", json!("2")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({"error": "Prometheus range query failed", "details": failed})
    );
}

#[tokio::test]
async fn transport_and_decode_failures_map_to_the_upstream_dictionaries() {
    let mock = Arc::new(MockHttpClient::new().with_timeout(&url("/api/v1/query")));
    let ctx = no_auth_context(mock);
    let value = tool("prometheus_query")
        .call(args(&[("query", json!("up"))]), &ctx)
        .await;
    assert_eq!(value, json!({"error": "Request to Prometheus timed out"}));

    let mock = Arc::new(
        MockHttpClient::new().with_network_error(&url("/api/v1/query"), "connection refused"),
    );
    let ctx = no_auth_context(mock);
    let value = tool("prometheus_query")
        .call(args(&[("query", json!("up"))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({
            "error": "Failed to connect to Prometheus",
            "help": "Check if Prometheus is running and base_url is correct",
        })
    );

    let mock =
        Arc::new(MockHttpClient::new().with_response(&url("/api/v1/query"), 200, "not json"));
    let ctx = no_auth_context(mock);
    let value = tool("prometheus_query")
        .call(args(&[("query", json!("up"))]), &ctx)
        .await;
    let error = value["error"].as_str().unwrap_or_default();
    assert!(
        error.starts_with("Unexpected error: "),
        "unexpected payload: {value}"
    );
}
