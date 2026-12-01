//! Behaviour parity for the Google Sheets module (TOOL-04).
//!
//! Every request goes through `MockHttpClient`; no test touches the public
//! network (R-020). Each action has a success case asserting the complete JSON
//! plus method, URL, query order, headers, body and timeout, and an error path
//! (credential guard, `values` validation, status table, transport failures
//! with token redaction, R-018).

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Map, Value, json};

use hive_integrations::RegisteredTool;
use hive_integrations::catalog::ToolContext;
use hive_integrations::credentials::EnvCredentials;
use hive_integrations::http::{HttpMethod, MockHttpClient, RecordedRequest};
use hive_integrations::tools::google_sheets::{self, API_BASE};

const TOKEN: &str = "google-token";
const TIMEOUT: Duration = Duration::from_secs(30);
const AUTH_HELP: &str =
    "Set GOOGLE_ACCESS_TOKEN environment variable or configure 'google' via credential store";

fn tool(name: &str) -> RegisteredTool {
    google_sheets::tools()
        .into_iter()
        .find(|registered| registered.definition.name == name)
        .unwrap_or_else(|| panic!("missing tool {name}"))
}

fn context(mock: Arc<MockHttpClient>) -> ToolContext {
    ToolContext::new(
        mock,
        Arc::new(EnvCredentials::for_testing(&[("google", TOKEN)])),
    )
}

fn no_token_context(mock: Arc<MockHttpClient>) -> ToolContext {
    ToolContext::new(
        mock,
        Arc::new(EnvCredentials::for_testing(&[("google", "")])),
    )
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
    assert_eq!(request.timeout, TIMEOUT, "timeout for {target}");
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
    for registered in google_sheets::tools() {
        let mock = Arc::new(MockHttpClient::new());
        let ctx = no_token_context(mock);
        let value = futures::executor::block_on(registered.call(required_args(&registered), &ctx));
        assert_eq!(
            value,
            json!({"error": "Google Sheets credentials not configured", "help": AUTH_HELP}),
            "credential guard for {}",
            registered.definition.name
        );
    }
}

#[tokio::test]
async fn get_spreadsheet_success_passes_grid_data_param() {
    let response = json!({"spreadsheetId": "s1", "properties": {"title": "Ops"}});
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &format!("{API_BASE}/s1"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("google_sheets_get_spreadsheet")
        .call(
            args(&[
                ("spreadsheet_id", json!("s1")),
                ("include_grid_data", json!(true)),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(value, response);
    assert_request(
        &mock.requests()[0],
        HttpMethod::Get,
        &format!("{API_BASE}/s1"),
        q(&[("includeGridData", "true")]),
        None,
    );
}

#[tokio::test]
async fn create_spreadsheet_success_builds_sheets() {
    let response = json!({"spreadsheetId": "s1"});
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        API_BASE,
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("google_sheets_create_spreadsheet")
        .call(
            args(&[("title", json!("Ops")), ("sheet_titles", json!(["A", "B"]))]),
            &ctx,
        )
        .await;
    assert_eq!(value, response);
    assert_request(
        &mock.requests()[0],
        HttpMethod::Post,
        API_BASE,
        Vec::new(),
        Some(json!({
            "properties": {"title": "Ops"},
            "sheets": [
                {"properties": {"title": "A"}},
                {"properties": {"title": "B"}},
            ],
        })),
    );
}

#[tokio::test]
async fn get_values_success_passes_render_option() {
    let response = json!({"range": "Sheet1!A1:B2", "values": [[1, 2]]});
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &format!("{API_BASE}/s1/values/Sheet1!A1:B2"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("google_sheets_get_values")
        .call(
            args(&[
                ("spreadsheet_id", json!("s1")),
                ("range_name", json!("Sheet1!A1:B2")),
                ("value_render_option", json!("UNFORMATTED_VALUE")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(value, response);
    assert_request(
        &mock.requests()[0],
        HttpMethod::Get,
        &format!("{API_BASE}/s1/values/Sheet1!A1:B2"),
        q(&[("valueRenderOption", "UNFORMATTED_VALUE")]),
        None,
    );
}

#[tokio::test]
async fn update_values_success_parses_json_string() {
    let response = json!({"updatedCells": 2});
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Put,
        &format!("{API_BASE}/s1/values/Sheet1!A1"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("google_sheets_update_values")
        .call(
            args(&[
                ("spreadsheet_id", json!("s1")),
                ("range_name", json!("Sheet1!A1")),
                ("values", json!("[[1, 2]]")),
                ("value_input_option", json!("RAW")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(value, response);
    assert_request(
        &mock.requests()[0],
        HttpMethod::Put,
        &format!("{API_BASE}/s1/values/Sheet1!A1"),
        q(&[("valueInputOption", "RAW")]),
        Some(json!({"values": [[1, 2]]})),
    );
}

#[tokio::test]
async fn append_values_success_uses_append_path() {
    let response = json!({"updates": {"updatedRows": 1}});
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &format!("{API_BASE}/s1/values/Sheet1!A1:append"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("google_sheets_append_values")
        .call(
            args(&[
                ("spreadsheet_id", json!("s1")),
                ("range_name", json!("Sheet1!A1")),
                ("values", json!([["x"]])),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(value, response);
    assert_request(
        &mock.requests()[0],
        HttpMethod::Post,
        &format!("{API_BASE}/s1/values/Sheet1!A1:append"),
        q(&[("valueInputOption", "USER_ENTERED")]),
        Some(json!({"values": [["x"]]})),
    );
}

#[tokio::test]
async fn clear_values_success_has_no_body() {
    let response = json!({"clearedRange": "Sheet1!A1:B2"});
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &format!("{API_BASE}/s1/values/Sheet1!A1:B2:clear"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("google_sheets_clear_values")
        .call(
            args(&[
                ("spreadsheet_id", json!("s1")),
                ("range_name", json!("Sheet1!A1:B2")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(value, response);
    assert_request(
        &mock.requests()[0],
        HttpMethod::Post,
        &format!("{API_BASE}/s1/values/Sheet1!A1:B2:clear"),
        Vec::new(),
        None,
    );
}

#[tokio::test]
async fn batch_update_values_success_orders_body() {
    let response = json!({"totalUpdatedCells": 3});
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &format!("{API_BASE}/s1/values:batchUpdate"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());
    let data = json!([{"range": "A1", "values": [[1]]}]);

    let value = tool("google_sheets_batch_update_values")
        .call(
            args(&[("spreadsheet_id", json!("s1")), ("data", data.clone())]),
            &ctx,
        )
        .await;
    assert_eq!(value, response);
    assert_request(
        &mock.requests()[0],
        HttpMethod::Post,
        &format!("{API_BASE}/s1/values:batchUpdate"),
        Vec::new(),
        Some(json!({"valueInputOption": "USER_ENTERED", "data": data})),
    );
}

#[tokio::test]
async fn batch_clear_values_success_sends_ranges() {
    let response = json!({"clearedRanges": ["A1"]});
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &format!("{API_BASE}/s1/values:batchClear"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("google_sheets_batch_clear_values")
        .call(
            args(&[
                ("spreadsheet_id", json!("s1")),
                ("ranges", json!(["A1", "B2"])),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(value, response);
    assert_request(
        &mock.requests()[0],
        HttpMethod::Post,
        &format!("{API_BASE}/s1/values:batchClear"),
        Vec::new(),
        Some(json!({"ranges": ["A1", "B2"]})),
    );
}

#[tokio::test]
async fn add_sheet_success_builds_grid_request() {
    let response = json!({"replies": [{"addSheet": {"properties": {"sheetId": 1}}}]});
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &format!("{API_BASE}/s1:batchUpdate"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("google_sheets_add_sheet")
        .call(
            args(&[
                ("spreadsheet_id", json!("s1")),
                ("title", json!("New")),
                ("row_count", json!(10)),
                ("column_count", json!(5)),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(value, response);
    assert_request(
        &mock.requests()[0],
        HttpMethod::Post,
        &format!("{API_BASE}/s1:batchUpdate"),
        Vec::new(),
        Some(json!({
            "requests": [{
                "addSheet": {
                    "properties": {
                        "title": "New",
                        "gridProperties": {"rowCount": 10, "columnCount": 5},
                    }
                }
            }],
        })),
    );
}

#[tokio::test]
async fn delete_sheet_success_builds_delete_request() {
    let response = json!({"replies": [{}]});
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &format!("{API_BASE}/s1:batchUpdate"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("google_sheets_delete_sheet")
        .call(
            args(&[("spreadsheet_id", json!("s1")), ("sheet_id", json!(42))]),
            &ctx,
        )
        .await;
    assert_eq!(value, response);
    assert_request(
        &mock.requests()[0],
        HttpMethod::Post,
        &format!("{API_BASE}/s1:batchUpdate"),
        Vec::new(),
        Some(json!({"requests": [{"deleteSheet": {"sheetId": 42}}]})),
    );
}

#[tokio::test]
async fn status_table_matches_upstream() {
    async fn call(status: u16, body: &str) -> Value {
        let mock = Arc::new(MockHttpClient::new().with_response_for(
            HttpMethod::Get,
            &format!("{API_BASE}/s1"),
            status,
            body,
        ));
        let ctx = context(mock);
        tool("google_sheets_get_spreadsheet")
            .call(args(&[("spreadsheet_id", json!("s1"))]), &ctx)
            .await
    }

    assert_eq!(
        call(401, "{}").await,
        json!({"error": "Invalid or expired Google Sheets access token"})
    );
    assert_eq!(
        call(403, "{}").await,
        json!({"error": "Insufficient permissions. Check your Google API scopes."})
    );
    assert_eq!(
        call(404, "{}").await,
        json!({"error": "Spreadsheet or range not found"})
    );
    assert_eq!(
        call(429, "{}").await,
        json!({"error": "Google API rate limit exceeded. Try again later."})
    );
    assert_eq!(
        call(500, r#"{"error": {"message": "boom"}}"#).await,
        json!({"error": "Google Sheets API error (HTTP 500): boom"})
    );
    assert_eq!(
        call(500, "plain body").await,
        json!({"error": "Google Sheets API error (HTTP 500): plain body"})
    );
    assert_eq!(
        call(200, "not json").await,
        json!({"error": "Invalid JSON response: not json"})
    );
}

#[tokio::test]
async fn values_validation_matches_upstream() {
    let mock = Arc::new(MockHttpClient::new());
    let ctx = context(mock.clone());

    let value = tool("google_sheets_update_values")
        .call(
            args(&[
                ("spreadsheet_id", json!("s1")),
                ("range_name", json!("A1")),
                ("values", json!("{")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(value, json!({"error": "values is not valid JSON"}));

    let value = tool("google_sheets_update_values")
        .call(
            args(&[
                ("spreadsheet_id", json!("s1")),
                ("range_name", json!("A1")),
                ("values", json!("123")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({"error": "values must be a 2D list or JSON string, got int"})
    );

    let value = tool("google_sheets_append_values")
        .call(
            args(&[
                ("spreadsheet_id", json!("s1")),
                ("range_name", json!("A1")),
                ("values", json!(42)),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({"error": "values must be a 2D list or JSON string, got int"})
    );
    assert!(mock.requests().is_empty());
}

#[tokio::test]
async fn transport_failures_sanitize_and_redact() {
    let mock = Arc::new(
        MockHttpClient::new().with_timeout_for(HttpMethod::Get, &format!("{API_BASE}/s1")),
    );
    let ctx = context(mock);
    assert_eq!(
        tool("google_sheets_get_spreadsheet")
            .call(args(&[("spreadsheet_id", json!("s1"))]), &ctx)
            .await,
        json!({"error": "Request timed out"})
    );

    let mock = Arc::new(MockHttpClient::new().with_network_error_for(
        HttpMethod::Get,
        &format!("{API_BASE}/s1"),
        "dns failure for Bearer token",
    ));
    let ctx = context(mock);
    assert_eq!(
        tool("google_sheets_get_spreadsheet")
            .call(args(&[("spreadsheet_id", json!("s1"))]), &ctx)
            .await,
        json!({"error": "Network error: Request failed (details redacted for security)"})
    );

    let message = format!("dns failure for {TOKEN}");
    let mock = Arc::new(MockHttpClient::new().with_network_error_for(
        HttpMethod::Get,
        &format!("{API_BASE}/s1"),
        &message,
    ));
    let ctx = context(mock);
    assert_eq!(
        tool("google_sheets_get_spreadsheet")
            .call(args(&[("spreadsheet_id", json!("s1"))]), &ctx)
            .await,
        json!({"error": "Network error: dns failure for [REDACTED]"})
    );

    let long = "x".repeat(250);
    let mock = Arc::new(MockHttpClient::new().with_network_error_for(
        HttpMethod::Get,
        &format!("{API_BASE}/s1"),
        &long,
    ));
    let ctx = context(mock);
    assert_eq!(
        tool("google_sheets_get_spreadsheet")
            .call(args(&[("spreadsheet_id", json!("s1"))]), &ctx)
            .await,
        json!({"error": format!("Network error: {}...", "x".repeat(200))})
    );
}
