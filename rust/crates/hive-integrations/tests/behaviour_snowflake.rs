//! Behaviour parity for the Snowflake SQL REST module (TOOL-04).
//!
//! Every test drives the ported tools through `MockHttpClient`; no test touches
//! the public network (R-020). Success cases assert the complete returned JSON
//! plus method/URL/headers/timeout; error cases cover missing credentials,
//! missing arguments, synchronous/asynchronous/error statuses, HTTP failures,
//! transport failures, invalid JSON and UTF-8-safe body truncation.

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Map, Value, json};

use hive_integrations::RegisteredTool;
use hive_integrations::catalog::ToolContext;
use hive_integrations::credentials::EnvCredentials;
use hive_integrations::http::{HttpMethod, MockHttpClient};
use hive_integrations::tools::snowflake;

const BASE: &str = "https://xy12345.us-east-1.snowflakecomputing.com/api/v2/statements";
const ACCOUNT: &str = "xy12345.us-east-1";
const TOKEN: &str = "test-token";

fn tool(name: &str) -> RegisteredTool {
    snowflake::tools()
        .into_iter()
        .find(|registered| registered.definition.name == name)
        .unwrap_or_else(|| panic!("missing tool {name}"))
}

fn context(mock: Arc<MockHttpClient>, account: &str, token: &str) -> ToolContext {
    let credentials =
        EnvCredentials::for_testing(&[("snowflake_account", account), ("snowflake_token", token)]);
    ToolContext::new(mock, Arc::new(credentials))
}

fn args(pairs: &[(&str, Value)]) -> Map<String, Value> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_string(), value.clone()))
        .collect()
}

fn expected_headers() -> Vec<(String, String)> {
    vec![
        ("Authorization".to_string(), format!("Bearer {TOKEN}")),
        ("Content-Type".to_string(), "application/json".to_string()),
        ("Accept".to_string(), "application/json".to_string()),
        ("User-Agent".to_string(), "hive_tools/1.0".to_string()),
        (
            "X-Snowflake-Authorization-Token-Type".to_string(),
            "OAUTH".to_string(),
        ),
    ]
}

fn config_error() -> Value {
    json!({
        "error": "SNOWFLAKE_ACCOUNT and SNOWFLAKE_TOKEN are required",
        "help": "Set SNOWFLAKE_ACCOUNT and SNOWFLAKE_TOKEN environment variables",
    })
}

fn complete_body() -> String {
    json!({
        "statementHandle": "handle-123",
        "resultSetMetaData": {
            "numRows": 2,
            "rowType": [
                {"name": "ID", "type": "fixed"},
                {"name": "NAME", "type": "text"},
            ],
        },
        "data": [["1", "Alice"], ["2", "Bob"]],
    })
    .to_string()
}

fn complete_result() -> Value {
    json!({
        "statement_handle": "handle-123",
        "status": "complete",
        "num_rows": 2,
        "columns": ["ID", "NAME"],
        "rows": [["1", "Alice"], ["2", "Bob"]],
        "truncated": false,
    })
}

#[test]
fn module_registers_the_three_upstream_actions() {
    let tools = snowflake::tools();
    assert_eq!(tools.len(), 3);
    let names: Vec<&str> = tools.iter().map(|tool| tool.definition.name).collect();
    assert_eq!(
        names,
        [
            "snowflake_execute_sql",
            "snowflake_get_statement_status",
            "snowflake_cancel_statement",
        ]
    );
    assert!(
        tools
            .iter()
            .all(|tool| tool.definition.module == "snowflake_tool")
    );
}

#[tokio::test]
async fn execute_sql_projects_a_synchronous_result_and_sends_the_upstream_request() {
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        BASE,
        200,
        complete_body(),
    ));
    let ctx = context(mock.clone(), ACCOUNT, TOKEN);

    let value = tool("snowflake_execute_sql")
        .call(
            args(&[
                ("statement", json!("SELECT * FROM users")),
                ("database", json!("analytics")),
                ("schema", json!("PUBLIC")),
                ("warehouse", json!("compute_wh")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(value, complete_result());

    let requests = mock.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method, HttpMethod::Post);
    assert_eq!(requests[0].url, BASE);
    assert!(requests[0].query.is_empty());
    assert_eq!(requests[0].headers, expected_headers());
    assert_eq!(requests[0].timeout, Duration::from_secs(70));
    assert!(!requests[0].follow_redirects);
}

#[tokio::test]
async fn execute_sql_clamps_the_request_timeout_to_thirty_seconds() {
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        BASE,
        200,
        complete_body(),
    ));
    let ctx = context(mock.clone(), ACCOUNT, TOKEN);

    let value = tool("snowflake_execute_sql")
        .call(
            args(&[("statement", json!("SELECT 1")), ("timeout", json!(5))]),
            &ctx,
        )
        .await;
    assert_eq!(value, complete_result());
    assert_eq!(mock.requests()[0].timeout, Duration::from_secs(30));
}

#[tokio::test]
async fn execute_sql_reports_asynchronous_execution() {
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        BASE,
        202,
        json!({"statementHandle": "handle-456"}).to_string(),
    ));
    let ctx = context(mock, ACCOUNT, TOKEN);

    let value = tool("snowflake_execute_sql")
        .call(
            args(&[("statement", json!("SELECT * FROM big_table"))]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({
            "statement_handle": "handle-456",
            "status": "running",
            "message": "Asynchronous execution in progress",
        })
    );
}

#[tokio::test]
async fn get_statement_status_handles_complete_running_and_failed_states() {
    let status_url = format!("{BASE}/handle-123");
    let mock = Arc::new(MockHttpClient::new().with_response(&status_url, 200, complete_body()));
    let ctx = context(mock.clone(), ACCOUNT, TOKEN);
    let value = tool("snowflake_get_statement_status")
        .call(args(&[("statement_handle", json!("handle-123"))]), &ctx)
        .await;
    assert_eq!(value, complete_result());
    let requests = mock.requests();
    assert_eq!(requests[0].method, HttpMethod::Get);
    assert_eq!(requests[0].url, status_url);
    assert!(requests[0].query.is_empty());
    assert_eq!(requests[0].headers, expected_headers());
    assert_eq!(requests[0].timeout, Duration::from_secs(30));

    let running_url = format!("{BASE}/handle-456");
    let mock = Arc::new(MockHttpClient::new().with_response(
        &running_url,
        202,
        json!({"statementHandle": "handle-456"}).to_string(),
    ));
    let ctx = context(mock, ACCOUNT, TOKEN);
    let value = tool("snowflake_get_statement_status")
        .call(args(&[("statement_handle", json!("handle-456"))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({
            "statement_handle": "handle-456",
            "status": "running",
            "message": "Still executing",
        })
    );

    let failed_url = format!("{BASE}/handle-789");
    let mock = Arc::new(MockHttpClient::new().with_response(
        &failed_url,
        422,
        json!({"statementHandle": "handle-789", "message": "SQL compilation error"}).to_string(),
    ));
    let ctx = context(mock, ACCOUNT, TOKEN);
    let value = tool("snowflake_get_statement_status")
        .call(args(&[("statement_handle", json!("handle-789"))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({
            "statement_handle": "handle-789",
            "status": "error",
            "message": "SQL compilation error",
        })
    );
}

#[tokio::test]
async fn cancel_statement_posts_to_the_cancel_endpoint() {
    let cancel_url = format!("{BASE}/handle-123/cancel");
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &cancel_url,
        200,
        json!({"statementHandle": "handle-123"}).to_string(),
    ));
    let ctx = context(mock.clone(), ACCOUNT, TOKEN);

    let value = tool("snowflake_cancel_statement")
        .call(args(&[("statement_handle", json!("handle-123"))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({"result": "cancelled", "statement_handle": "handle-123"})
    );
    let requests = mock.requests();
    assert_eq!(requests[0].method, HttpMethod::Post);
    assert_eq!(requests[0].url, cancel_url);
    assert_eq!(requests[0].headers, expected_headers());
    assert_eq!(requests[0].timeout, Duration::from_secs(30));
}

#[tokio::test]
async fn execute_sql_caps_returned_rows_at_one_hundred() {
    let data: Vec<Value> = (0..101).map(|index| json!([index.to_string()])).collect();
    let body = json!({
        "statementHandle": "handle-123",
        "resultSetMetaData": {
            "numRows": 101,
            "rowType": [{"name": "ID", "type": "fixed"}],
        },
        "data": data,
    })
    .to_string();
    let mock = Arc::new(MockHttpClient::new().with_response_for(HttpMethod::Post, BASE, 200, body));
    let ctx = context(mock, ACCOUNT, TOKEN);

    let value = tool("snowflake_execute_sql")
        .call(args(&[("statement", json!("SELECT * FROM many"))]), &ctx)
        .await;
    assert_eq!(value["num_rows"], json!(101));
    assert_eq!(value["truncated"], json!(true));
    let rows = value["rows"].as_array().expect("rows array");
    assert_eq!(rows.len(), 100);
    assert_eq!(rows[99], json!(["99"]));
}

#[tokio::test]
async fn validation_and_credential_errors_make_no_request() {
    let mock = Arc::new(MockHttpClient::new());
    let ctx = context(mock.clone(), ACCOUNT, TOKEN);

    let value = tool("snowflake_execute_sql")
        .call(args(&[("statement", json!(""))]), &ctx)
        .await;
    assert_eq!(value, json!({"error": "statement is required"}));

    for name in [
        "snowflake_get_statement_status",
        "snowflake_cancel_statement",
    ] {
        let value = tool(name)
            .call(args(&[("statement_handle", json!(""))]), &ctx)
            .await;
        assert_eq!(value, json!({"error": "statement_handle is required"}));
    }

    let no_credentials = context(mock.clone(), "", "");
    let value = tool("snowflake_execute_sql")
        .call(args(&[("statement", json!("SELECT 1"))]), &no_credentials)
        .await;
    assert_eq!(value, config_error());

    let no_account = context(mock.clone(), "", TOKEN);
    let value = tool("snowflake_execute_sql")
        .call(args(&[("statement", json!("SELECT 1"))]), &no_account)
        .await;
    assert_eq!(value, config_error());

    assert!(mock.requests().is_empty());
}

#[tokio::test]
async fn http_and_transport_failures_match_the_upstream_dictionary() {
    let mock =
        Arc::new(MockHttpClient::new().with_response_for(HttpMethod::Post, BASE, 500, "boom"));
    let ctx = context(mock, ACCOUNT, TOKEN);
    let value = tool("snowflake_execute_sql")
        .call(args(&[("statement", json!("SELECT 1"))]), &ctx)
        .await;
    assert_eq!(value, json!({"error": "HTTP 500: boom"}));

    let mock = Arc::new(MockHttpClient::new().with_timeout_for(HttpMethod::Post, BASE));
    let ctx = context(mock, ACCOUNT, TOKEN);
    let value = tool("snowflake_execute_sql")
        .call(args(&[("statement", json!("SELECT 1"))]), &ctx)
        .await;
    assert_eq!(value, json!({"error": "Request to Snowflake timed out"}));

    let mock = Arc::new(MockHttpClient::new().with_network_error_for(
        HttpMethod::Post,
        BASE,
        "connection refused",
    ));
    let ctx = context(mock, ACCOUNT, TOKEN);
    let value = tool("snowflake_execute_sql")
        .call(args(&[("statement", json!("SELECT 1"))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({"error": "Snowflake request failed: connection refused"})
    );

    let mock =
        Arc::new(MockHttpClient::new().with_response_for(HttpMethod::Post, BASE, 200, "not json"));
    let ctx = context(mock, ACCOUNT, TOKEN);
    let value = tool("snowflake_execute_sql")
        .call(args(&[("statement", json!("SELECT 1"))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({"error": "Snowflake API error: invalid JSON response"})
    );
}

#[tokio::test]
async fn http_error_bodies_are_truncated_on_a_character_boundary() {
    // 499 ASCII chars, one emoji (two UTF-16 units, one char) and a tail:
    // Python's `text[:500]` and this port keep 500 chars, never a broken one.
    let body = format!("{}😀tail", "x".repeat(499));
    let mock = Arc::new(MockHttpClient::new().with_response_for(HttpMethod::Post, BASE, 500, body));
    let ctx = context(mock, ACCOUNT, TOKEN);
    let value = tool("snowflake_execute_sql")
        .call(args(&[("statement", json!("SELECT 1"))]), &ctx)
        .await;
    let expected = format!("HTTP 500: {}😀", "x".repeat(499));
    assert_eq!(value, json!({"error": expected}));
}
