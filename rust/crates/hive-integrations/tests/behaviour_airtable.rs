//! Behaviour parity for the Airtable module (TOOL-04).
//!
//! Every request goes through `MockHttpClient`; no test touches the public
//! network (R-020). Each action has a success case asserting the complete JSON
//! plus method, URL, query order, headers, body and timeout, and an error path
//! (credential guard, argument guards, the upstream `HTTP <status>: <body>`
//! table and transport failures with the PAT redacted, R-018).

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Map, Value, json};

use hive_integrations::RegisteredTool;
use hive_integrations::catalog::ToolContext;
use hive_integrations::credentials::EnvCredentials;
use hive_integrations::http::{HttpMethod, MockHttpClient, RecordedRequest};
use hive_integrations::tools::airtable::{self, BASE_URL};

const TOKEN: &str = "pat-test";
const TIMEOUT: Duration = Duration::from_secs(30);
const AUTH_ERROR: &str = "AIRTABLE_PAT is required";
const AUTH_HELP: &str = "Set AIRTABLE_PAT env var with your Airtable personal access token";

fn tool(name: &str) -> RegisteredTool {
    airtable::tools()
        .into_iter()
        .find(|registered| registered.definition.name == name)
        .unwrap_or_else(|| panic!("missing tool {name}"))
}

fn context(mock: Arc<MockHttpClient>) -> ToolContext {
    ToolContext::new(
        mock,
        Arc::new(EnvCredentials::for_testing(&[("airtable_pat", TOKEN)])),
    )
}

fn no_token_context(mock: Arc<MockHttpClient>) -> ToolContext {
    ToolContext::new(
        mock,
        Arc::new(EnvCredentials::for_testing(&[("airtable_pat", "")])),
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
    for registered in airtable::tools() {
        let mock = Arc::new(MockHttpClient::new());
        let ctx = no_token_context(mock);
        let value = futures::executor::block_on(registered.call(required_args(&registered), &ctx));
        assert_eq!(
            value,
            json!({"error": AUTH_ERROR, "help": AUTH_HELP}),
            "credential guard for {}",
            registered.definition.name
        );
    }
}

#[tokio::test]
async fn list_records_success_projects_and_paginates() {
    let response = json!({
        "records": [{
            "id": "rec1",
            "fields": {"Name": "Alice"},
            "createdTime": "2024-01-01T00:00:00.000Z",
        }],
        "offset": "next",
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &format!("{BASE_URL}/app1/Table"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("airtable_list_records")
        .call(
            args(&[
                ("base_id", json!("app1")),
                ("table_name", json!("Table")),
                ("filter_formula", json!("{Status}='Active'")),
                ("sort_field", json!("Name")),
                ("sort_direction", json!("desc")),
                ("max_records", json!(25)),
                ("fields", json!("Name, Email ,")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({
            "count": 1,
            "records": [{
                "id": "rec1",
                "fields": {"Name": "Alice"},
                "created_time": "2024-01-01T00:00:00.000Z",
            }],
            "has_more": true,
            "offset": "next",
        })
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Get,
        &format!("{BASE_URL}/app1/Table"),
        q(&[
            ("maxRecords", "25"),
            ("filterByFormula", "{Status}='Active'"),
            ("sort[0][field]", "Name"),
            ("sort[0][direction]", "desc"),
            ("fields[0]", "Name"),
            ("fields[1]", "Email"),
            ("fields[2]", ""),
        ]),
        None,
    );
}

#[tokio::test]
async fn get_record_success_projects() {
    let response = json!({
        "id": "rec1",
        "fields": {"Name": "Alice"},
        "createdTime": "2024-01-01T00:00:00.000Z",
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &format!("{BASE_URL}/app1/Table/rec1"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("airtable_get_record")
        .call(
            args(&[
                ("base_id", json!("app1")),
                ("table_name", json!("Table")),
                ("record_id", json!("rec1")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({
            "id": "rec1",
            "fields": {"Name": "Alice"},
            "created_time": "2024-01-01T00:00:00.000Z",
        })
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Get,
        &format!("{BASE_URL}/app1/Table/rec1"),
        Vec::new(),
        None,
    );
}

#[tokio::test]
async fn create_records_success_sends_typecast() {
    let response = json!({
        "records": [{"id": "rec1", "fields": {"Name": "Alice"}}],
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &format!("{BASE_URL}/app1/Table"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());
    let records = r#"[{"fields": {"Name": "Alice"}}]"#;

    let value = tool("airtable_create_records")
        .call(
            args(&[
                ("base_id", json!("app1")),
                ("table_name", json!("Table")),
                ("records", json!(records)),
                ("typecast", json!(true)),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({
            "result": "created",
            "count": 1,
            "records": [{"id": "rec1", "fields": {"Name": "Alice"}}],
        })
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Post,
        &format!("{BASE_URL}/app1/Table"),
        Vec::new(),
        Some(json!({
            "records": [{"fields": {"Name": "Alice"}}],
            "typecast": true,
        })),
    );
}

#[tokio::test]
async fn update_records_success_uses_patch() {
    let response = json!({
        "records": [{"id": "rec1", "fields": {"Status": "Done"}}],
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Patch,
        &format!("{BASE_URL}/app1/Table"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());
    let records = r#"[{"id": "rec1", "fields": {"Status": "Done"}}]"#;

    let value = tool("airtable_update_records")
        .call(
            args(&[
                ("base_id", json!("app1")),
                ("table_name", json!("Table")),
                ("records", json!(records)),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({
            "result": "updated",
            "count": 1,
            "records": [{"id": "rec1", "fields": {"Status": "Done"}}],
        })
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Patch,
        &format!("{BASE_URL}/app1/Table"),
        Vec::new(),
        Some(json!({"records": [{"id": "rec1", "fields": {"Status": "Done"}}]})),
    );
}

#[tokio::test]
async fn list_bases_success_projects() {
    let response = json!({
        "bases": [{"id": "app1", "name": "Ops", "permissionLevel": "create"}],
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &format!("{BASE_URL}/meta/bases"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("airtable_list_bases").call(args(&[]), &ctx).await;
    assert_eq!(
        value,
        json!({
            "count": 1,
            "bases": [{"id": "app1", "name": "Ops", "permission_level": "create"}],
        })
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Get,
        &format!("{BASE_URL}/meta/bases"),
        Vec::new(),
        None,
    );
}

#[tokio::test]
async fn get_base_schema_success_projects_tables_and_fields() {
    let response = json!({
        "tables": [{
            "id": "tbl1",
            "name": "Table",
            "fields": [{"id": "fld1", "name": "Name", "type": "singleLineText"}],
        }],
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &format!("{BASE_URL}/meta/bases/app1/tables"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("airtable_get_base_schema")
        .call(args(&[("base_id", json!("app1"))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({
            "count": 1,
            "tables": [{
                "id": "tbl1",
                "name": "Table",
                "fields": [{"id": "fld1", "name": "Name", "type": "singleLineText"}],
            }],
        })
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Get,
        &format!("{BASE_URL}/meta/bases/app1/tables"),
        Vec::new(),
        None,
    );
}

#[tokio::test]
async fn delete_records_success_repeats_query_params() {
    let response = json!({
        "records": [
            {"id": "rec1", "deleted": true},
            {"id": "rec2", "deleted": false},
        ],
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Delete,
        &format!("{BASE_URL}/app1/Table"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("airtable_delete_records")
        .call(
            args(&[
                ("base_id", json!("app1")),
                ("table_name", json!("Table")),
                ("record_ids", json!("rec1, rec2")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({"result": "deleted", "count": 2, "deleted_ids": ["rec1"]})
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Delete,
        &format!("{BASE_URL}/app1/Table"),
        q(&[("records[]", "rec1"), ("records[]", "rec2")]),
        None,
    );
}

#[tokio::test]
async fn search_records_success_escapes_formula() {
    let response = json!({
        "records": [{
            "id": "rec1",
            "fields": {"Name": "Alice"},
            "createdTime": "2024-01-01T00:00:00.000Z",
        }],
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &format!("{BASE_URL}/app1/Table"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("airtable_search_records")
        .call(
            args(&[
                ("base_id", json!("app1")),
                ("table_name", json!("Table")),
                ("field_name", json!("Name")),
                ("search_value", json!("Al\"ice")),
                ("max_records", json!(10)),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({
            "count": 1,
            "records": [{
                "id": "rec1",
                "fields": {"Name": "Alice"},
                "created_time": "2024-01-01T00:00:00.000Z",
            }],
        })
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Get,
        &format!("{BASE_URL}/app1/Table"),
        q(&[
            (
                "filterByFormula",
                "FIND(LOWER(\"Al\\\"ice\"), LOWER({Name}))",
            ),
            ("maxRecords", "10"),
        ]),
        None,
    );
}

#[tokio::test]
async fn list_collaborators_success_projects() {
    let response = json!({
        "collaborators": [{
            "userId": "usr1",
            "email": "a@example.com",
            "permissionLevel": "edit",
        }],
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &format!("{BASE_URL}/meta/bases/app1/collaborators"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("airtable_list_collaborators")
        .call(args(&[("base_id", json!("app1"))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({
            "count": 1,
            "collaborators": [{
                "user_id": "usr1",
                "email": "a@example.com",
                "permission_level": "edit",
            }],
        })
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Get,
        &format!("{BASE_URL}/meta/bases/app1/collaborators"),
        Vec::new(),
        None,
    );
}

#[tokio::test]
async fn status_errors_match_upstream_and_truncate_at_500() {
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &format!("{BASE_URL}/meta/bases"),
        403,
        "forbidden",
    ));
    let ctx = context(mock.clone());
    let value = tool("airtable_list_bases").call(args(&[]), &ctx).await;
    assert_eq!(value, json!({"error": "HTTP 403: forbidden"}));

    let long = "x".repeat(600);
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &format!("{BASE_URL}/meta/bases"),
        500,
        long.clone(),
    ));
    let ctx = context(mock);
    let value = tool("airtable_list_bases").call(args(&[]), &ctx).await;
    assert_eq!(
        value,
        json!({"error": format!("HTTP 500: {}", "x".repeat(500))})
    );
}

#[tokio::test]
async fn validation_errors_make_no_request() {
    let mock = Arc::new(MockHttpClient::new());
    let ctx = context(mock.clone());

    let value = tool("airtable_list_records")
        .call(args(&[("base_id", json!("app1"))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({"error": "base_id and table_name are required"})
    );

    let value = tool("airtable_get_record")
        .call(args(&[("base_id", json!("app1"))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({"error": "base_id, table_name, and record_id are required"})
    );

    let value = tool("airtable_create_records")
        .call(
            args(&[
                ("base_id", json!("app1")),
                ("table_name", json!("Table")),
                ("records", json!("{")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(value, json!({"error": "records must be valid JSON"}));

    let value = tool("airtable_create_records")
        .call(
            args(&[
                ("base_id", json!("app1")),
                ("table_name", json!("Table")),
                ("records", json!("[]")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({"error": "records must be a non-empty JSON array"})
    );

    let value = tool("airtable_update_records")
        .call(
            args(&[
                ("base_id", json!("app1")),
                ("table_name", json!("Table")),
                ("records", json!("[{}]")),
            ]),
            &ctx,
        )
        .await;
    // Valid JSON array with one element proceeds to the API call.
    assert_eq!(
        value,
        json!({"error": "Request failed: no mock response for PATCH https://api.airtable.com/v0/app1/Table"})
    );

    let eleven = json!(
        (0..11)
            .map(|_| json!({"fields": {}}))
            .collect::<Vec<Value>>()
    )
    .to_string();
    let value = tool("airtable_create_records")
        .call(
            args(&[
                ("base_id", json!("app1")),
                ("table_name", json!("Table")),
                ("records", json!(eleven)),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(value, json!({"error": "maximum 10 records per request"}));

    let value = tool("airtable_delete_records")
        .call(
            args(&[
                ("base_id", json!("app1")),
                ("table_name", json!("Table")),
                ("record_ids", json!("a,b,c,d,e,f,g,h,i,j,k")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(value, json!({"error": "maximum 10 records per request"}));

    let value = tool("airtable_search_records")
        .call(args(&[("base_id", json!("app1"))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({"error": "base_id, table_name, field_name, and search_value are required"})
    );

    let value = tool("airtable_get_base_schema").call(args(&[]), &ctx).await;
    assert_eq!(value, json!({"error": "base_id is required"}));
}

#[tokio::test]
async fn transport_failures_redact_the_token() {
    let mock = Arc::new(
        MockHttpClient::new().with_timeout_for(HttpMethod::Get, &format!("{BASE_URL}/meta/bases")),
    );
    let ctx = context(mock);
    let value = tool("airtable_list_bases").call(args(&[]), &ctx).await;
    assert_eq!(value, json!({"error": "Request timed out"}));

    let message = format!("dns failure for {TOKEN}");
    let mock = Arc::new(MockHttpClient::new().with_network_error_for(
        HttpMethod::Get,
        &format!("{BASE_URL}/meta/bases"),
        &message,
    ));
    let ctx = context(mock);
    let value = tool("airtable_list_bases").call(args(&[]), &ctx).await;
    assert_eq!(
        value,
        json!({"error": "Request failed: dns failure for [REDACTED]"})
    );
}

#[tokio::test]
async fn invalid_success_json_is_an_error_object() {
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &format!("{BASE_URL}/meta/bases"),
        200,
        "not json",
    ));
    let ctx = context(mock);
    let value = tool("airtable_list_bases").call(args(&[]), &ctx).await;
    assert_eq!(value, json!({"error": "Invalid JSON response: not json"}));
}
