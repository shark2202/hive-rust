//! Behaviour parity for the Redshift Data API module (TOOL-04).
//!
//! Every test drives the ported tools through `MockHttpClient`; no test touches
//! the public network (R-020). Success cases assert the complete projected JSON,
//! the `RedshiftData.<Action>` target, the SigV4 authorization shape, the fixed
//! endpoint and the 30 s timeout; error cases cover missing credentials,
//! missing arguments, HTTP failures, transport failures, invalid JSON and the
//! 100-row result cap. The exact SigV4 vector is asserted in the module's unit
//! test with a fixed clock. Credentials are fake values (R-018).

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Map, Value, json};

use hive_integrations::RegisteredTool;
use hive_integrations::catalog::ToolContext;
use hive_integrations::credentials::EnvCredentials;
use hive_integrations::http::{HttpMethod, MockHttpClient, RecordedRequest};
use hive_integrations::tools::redshift;

const ENDPOINT: &str = "https://redshift-data.us-east-1.amazonaws.com/";
const ACCESS_KEY: &str = "test-access-key";
const SECRET_KEY: &str = "test-secret-key";

fn tool(name: &str) -> RegisteredTool {
    redshift::tools()
        .into_iter()
        .find(|registered| registered.definition.name == name)
        .unwrap_or_else(|| panic!("missing tool {name}"))
}

fn context(mock: Arc<MockHttpClient>, access_key: &str, secret_key: &str) -> ToolContext {
    let credentials = EnvCredentials::for_testing(&[
        ("redshift_access_key", access_key),
        ("redshift_secret_key", secret_key),
    ]);
    ToolContext::new(mock, Arc::new(credentials))
}

fn args(pairs: &[(&str, Value)]) -> Map<String, Value> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_string(), value.clone()))
        .collect()
}

fn auth_error() -> Value {
    json!({
        "error": "AWS_ACCESS_KEY_ID and AWS_SECRET_ACCESS_KEY are required",
        "help": "Set AWS_ACCESS_KEY_ID and AWS_SECRET_ACCESS_KEY environment variables",
    })
}

fn assert_signed_request(request: &RecordedRequest, target: &str) {
    assert_eq!(request.method, HttpMethod::Post);
    assert_eq!(request.url, ENDPOINT);
    assert!(request.query.is_empty());
    assert_eq!(request.timeout, Duration::from_secs(30));
    assert!(!request.follow_redirects);

    let headers = &request.headers;
    assert_eq!(
        headers[0],
        (
            "Content-Type".to_string(),
            "application/x-amz-json-1.1".to_string()
        )
    );
    assert_eq!(headers[1].0, "X-Amz-Date");
    let amz_date = &headers[1].1;
    assert_eq!(amz_date.len(), 16, "amz date {amz_date}");
    assert!(amz_date.ends_with('Z') && amz_date.as_bytes()[8] == b'T');
    assert_eq!(
        headers[2],
        ("X-Amz-Target".to_string(), format!("RedshiftData.{target}"))
    );
    assert_eq!(headers[3].0, "Authorization");

    let datestamp = &amz_date[..8];
    let prefix = format!(
        "AWS4-HMAC-SHA256 Credential={ACCESS_KEY}/{datestamp}/us-east-1/redshift-data/aws4_request, SignedHeaders=content-type;host;x-amz-date;x-amz-target, Signature="
    );
    let authorization = &headers[3].1;
    assert!(
        authorization.starts_with(&prefix),
        "authorization {authorization}"
    );
    let signature = &authorization[prefix.len()..];
    assert_eq!(signature.len(), 64);
    assert!(
        signature
            .chars()
            .all(|character| character.is_ascii_hexdigit())
    );
}

#[test]
fn module_registers_the_five_upstream_actions() {
    let tools = redshift::tools();
    assert_eq!(tools.len(), 5);
    let names: Vec<&str> = tools.iter().map(|tool| tool.definition.name).collect();
    assert_eq!(
        names,
        [
            "redshift_execute_sql",
            "redshift_describe_statement",
            "redshift_get_results",
            "redshift_list_databases",
            "redshift_list_tables",
        ]
    );
    assert!(
        tools
            .iter()
            .all(|tool| tool.definition.module == "redshift_tool")
    );
}

#[tokio::test]
async fn execute_sql_signs_and_posts_the_execute_statement_action() {
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        ENDPOINT,
        200,
        json!({"Id": "stmt-abc123", "Database": "dev"}).to_string(),
    ));
    let ctx = context(mock.clone(), ACCESS_KEY, SECRET_KEY);

    let value = tool("redshift_execute_sql")
        .call(
            args(&[
                ("sql", json!("SELECT * FROM users")),
                ("database", json!("dev")),
                ("cluster_identifier", json!("my-cluster")),
                ("secret_arn", json!("arn:aws:secretsmanager:...")),
                ("db_user", json!("dbuser")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({
            "statement_id": "stmt-abc123",
            "status": "submitted",
            "database": "dev",
        })
    );
    let requests = mock.requests();
    assert_eq!(requests.len(), 1);
    assert_signed_request(&requests[0], "ExecuteStatement");
}

#[tokio::test]
async fn describe_statement_projects_status_and_nulls_an_empty_error() {
    let mock = Arc::new(
        MockHttpClient::new().with_response_for(
            HttpMethod::Post,
            ENDPOINT,
            200,
            json!({
                "Id": "stmt-abc123",
                "Status": "FINISHED",
                "HasResultSet": true,
                "ResultRows": 10,
                "Duration": 1_500_000_000_i64,
                "QueryString": "SELECT * FROM users",
                "Error": "",
            })
            .to_string(),
        ),
    );
    let ctx = context(mock.clone(), ACCESS_KEY, SECRET_KEY);

    let value = tool("redshift_describe_statement")
        .call(args(&[("statement_id", json!("stmt-abc123"))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({
            "statement_id": "stmt-abc123",
            "status": "FINISHED",
            "has_result_set": true,
            "result_rows": 10,
            "duration_ns": 1_500_000_000_i64,
            "query": "SELECT * FROM users",
            "error": null,
        })
    );
    assert_signed_request(&mock.requests()[0], "DescribeStatement");
}

#[tokio::test]
async fn describe_statement_keeps_a_non_empty_error_text() {
    let mock = Arc::new(
        MockHttpClient::new().with_response_for(
            HttpMethod::Post,
            ENDPOINT,
            200,
            json!({"Id": "stmt-abc123", "Status": "FAILED", "Error": "relation does not exist"})
                .to_string(),
        ),
    );
    let ctx = context(mock, ACCESS_KEY, SECRET_KEY);

    let value = tool("redshift_describe_statement")
        .call(args(&[("statement_id", json!("stmt-abc123"))]), &ctx)
        .await;
    assert_eq!(value["error"], json!("relation does not exist"));
    assert_eq!(value["status"], json!("FAILED"));
}

#[tokio::test]
async fn get_results_decodes_the_field_union_and_caps_at_one_hundred_rows() {
    let mock = Arc::new(
        MockHttpClient::new().with_response_for(
            HttpMethod::Post,
            ENDPOINT,
            200,
            json!({
                "ColumnMetadata": [
                    {"name": "id", "typeName": "int4"},
                    {"name": "email", "typeName": "varchar"},
                    {"name": "score", "typeName": "float8"},
                    {"name": "active", "typeName": "bool"},
                    {"name": "raw", "typeName": "bytea"},
                    {"name": "missing", "typeName": "varchar"},
                ],
                "Records": [[
                    {"longValue": 1},
                    {"stringValue": "alice@example.com"},
                    {"doubleValue": 1.5},
                    {"booleanValue": true},
                    {"blobValue": "AAEC"},
                    {"isNull": true, "stringValue": "ignored"},
                ]],
                "TotalNumRows": 1,
            })
            .to_string(),
        ),
    );
    let ctx = context(mock.clone(), ACCESS_KEY, SECRET_KEY);

    let value = tool("redshift_get_results")
        .call(args(&[("statement_id", json!("stmt-abc123"))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({
            "columns": ["id", "email", "score", "active", "raw", "missing"],
            "rows": [[1, "alice@example.com", 1.5, true, "AAEC", null]],
            "total_rows": 1,
            "truncated": false,
        })
    );
    assert_signed_request(&mock.requests()[0], "GetStatementResult");
}

#[tokio::test]
async fn get_results_truncates_after_one_hundred_records() {
    let records: Vec<Value> = (0..101)
        .map(|index| json!([{"longValue": index}]))
        .collect();
    let mock = Arc::new(
        MockHttpClient::new().with_response_for(
            HttpMethod::Post,
            ENDPOINT,
            200,
            json!({
                "ColumnMetadata": [{"name": "id"}],
                "Records": records,
                "TotalNumRows": 101,
            })
            .to_string(),
        ),
    );
    let ctx = context(mock, ACCESS_KEY, SECRET_KEY);

    let value = tool("redshift_get_results")
        .call(args(&[("statement_id", json!("stmt-abc123"))]), &ctx)
        .await;
    assert_eq!(value["truncated"], json!(true));
    assert_eq!(value["total_rows"], json!(101));
    let rows = value["rows"].as_array().expect("rows array");
    assert_eq!(rows.len(), 100);
    assert_eq!(rows[99], json!([99]));
}

#[tokio::test]
async fn list_databases_projects_the_raw_database_names() {
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        ENDPOINT,
        200,
        json!({"Databases": ["dev", "staging", "analytics"]}).to_string(),
    ));
    let ctx = context(mock.clone(), ACCESS_KEY, SECRET_KEY);

    let value = tool("redshift_list_databases")
        .call(args(&[("cluster_identifier", json!("my-cluster"))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({
            "count": 3,
            "databases": ["dev", "staging", "analytics"],
        })
    );
    assert_signed_request(&mock.requests()[0], "ListDatabases");
}

#[tokio::test]
async fn list_tables_projects_name_schema_and_type() {
    let mock = Arc::new(
        MockHttpClient::new().with_response_for(
            HttpMethod::Post,
            ENDPOINT,
            200,
            json!({
                "Tables": [
                    {"name": "users", "schema": "public", "type": "TABLE"},
                    {"name": "orders", "schema": "public", "type": "TABLE"},
                ],
            })
            .to_string(),
        ),
    );
    let ctx = context(mock.clone(), ACCESS_KEY, SECRET_KEY);

    let value = tool("redshift_list_tables")
        .call(
            args(&[
                ("database", json!("dev")),
                ("cluster_identifier", json!("my-cluster")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({
            "count": 2,
            "tables": [
                {"name": "users", "schema": "public", "type": "TABLE"},
                {"name": "orders", "schema": "public", "type": "TABLE"},
            ],
        })
    );
    assert_signed_request(&mock.requests()[0], "ListTables");
}

#[tokio::test]
async fn validation_and_credential_errors_make_no_request() {
    let mock = Arc::new(MockHttpClient::new());
    let ctx = context(mock.clone(), ACCESS_KEY, SECRET_KEY);

    let checks = [
        (
            "redshift_execute_sql",
            args(&[
                ("sql", json!(" ")),
                ("database", json!("dev")),
                ("cluster_identifier", json!("my-cluster")),
            ]),
            "sql and database are required",
        ),
        (
            "redshift_execute_sql",
            args(&[
                ("sql", json!("SELECT 1")),
                ("database", json!("")),
                ("cluster_identifier", json!("my-cluster")),
            ]),
            "sql and database are required",
        ),
        (
            "redshift_execute_sql",
            args(&[("sql", json!("SELECT 1")), ("database", json!("dev"))]),
            "cluster_identifier or workgroup_name is required",
        ),
        (
            "redshift_describe_statement",
            args(&[("statement_id", json!(""))]),
            "statement_id is required",
        ),
        (
            "redshift_get_results",
            args(&[("statement_id", json!(""))]),
            "statement_id is required",
        ),
        (
            "redshift_list_databases",
            Map::new(),
            "cluster_identifier or workgroup_name is required",
        ),
        (
            "redshift_list_tables",
            args(&[
                ("database", json!("")),
                ("cluster_identifier", json!("my-cluster")),
            ]),
            "database is required",
        ),
        (
            "redshift_list_tables",
            args(&[("database", json!("dev"))]),
            "cluster_identifier or workgroup_name is required",
        ),
    ];
    for (name, arguments, expected) in checks {
        let value = tool(name).call(arguments, &ctx).await;
        assert_eq!(value, json!({"error": expected}), "validation for {name}");
    }

    let no_credentials = context(mock.clone(), "", "");
    let value = tool("redshift_execute_sql")
        .call(
            args(&[
                ("sql", json!("SELECT 1")),
                ("database", json!("dev")),
                ("cluster_identifier", json!("my-cluster")),
            ]),
            &no_credentials,
        )
        .await;
    assert_eq!(value, auth_error());

    assert!(mock.requests().is_empty());
}

#[tokio::test]
async fn http_and_transport_failures_match_the_upstream_dictionary() {
    let mock =
        Arc::new(MockHttpClient::new().with_response_for(HttpMethod::Post, ENDPOINT, 500, "boom"));
    let ctx = context(mock, ACCESS_KEY, SECRET_KEY);
    let value = tool("redshift_describe_statement")
        .call(args(&[("statement_id", json!("stmt-abc123"))]), &ctx)
        .await;
    assert_eq!(value, json!({"error": "HTTP 500: boom"}));

    let mock = Arc::new(MockHttpClient::new().with_timeout_for(HttpMethod::Post, ENDPOINT));
    let ctx = context(mock, ACCESS_KEY, SECRET_KEY);
    let value = tool("redshift_list_databases")
        .call(args(&[("cluster_identifier", json!("my-cluster"))]), &ctx)
        .await;
    assert_eq!(value, json!({"error": "Request to Redshift timed out"}));

    let mock = Arc::new(MockHttpClient::new().with_network_error_for(
        HttpMethod::Post,
        ENDPOINT,
        "connection refused",
    ));
    let ctx = context(mock, ACCESS_KEY, SECRET_KEY);
    let value = tool("redshift_list_tables")
        .call(
            args(&[
                ("database", json!("dev")),
                ("cluster_identifier", json!("my-cluster")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({"error": "Redshift request failed: connection refused"})
    );

    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        ENDPOINT,
        200,
        "not json",
    ));
    let ctx = context(mock, ACCESS_KEY, SECRET_KEY);
    let value = tool("redshift_get_results")
        .call(args(&[("statement_id", json!("stmt-abc123"))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({"error": "Redshift API error: invalid JSON response"})
    );
}
