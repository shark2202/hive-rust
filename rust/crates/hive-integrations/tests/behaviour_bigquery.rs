//! Behaviour parity for the BigQuery module (TOOL-04).
//!
//! Every test drives the ported tools through `MockHttpClient`; no test touches
//! the public network (R-020). Success cases assert the complete returned JSON
//! plus method/URL/query/headers/timeout; error cases cover the write-keyword
//! block, row bounds, credential/project resolution, REST error mapping,
//! transport failures and invalid JSON. Credentials are fake adapter values.

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Map, Value, json};

use hive_integrations::RegisteredTool;
use hive_integrations::catalog::ToolContext;
use hive_integrations::credentials::EnvCredentials;
use hive_integrations::http::{HttpMethod, MockHttpClient};
use hive_integrations::tools::bigquery;

const API: &str = "https://bigquery.googleapis.com/bigquery/v2";
const QUERIES: &str = "https://bigquery.googleapis.com/bigquery/v2/projects/test-project/queries";
const TOKEN: &str = "test-token";
const PROJECT: &str = "test-project";

fn tool(name: &str) -> RegisteredTool {
    bigquery::tools()
        .into_iter()
        .find(|registered| registered.definition.name == name)
        .unwrap_or_else(|| panic!("missing tool {name}"))
}

fn context(mock: Arc<MockHttpClient>, token: &str, project: &str) -> ToolContext {
    let credentials =
        EnvCredentials::for_testing(&[("bigquery", token), ("bigquery_project", project)]);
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
    ]
}

fn auth_error() -> Value {
    json!({
        "error": "BigQuery authentication failed",
        "help": "Set GOOGLE_APPLICATION_CREDENTIALS to your service account JSON path, or run 'gcloud auth application-default login' for local development.",
    })
}

fn write_error() -> Value {
    json!({
        "error": "Write operations are not allowed",
        "help": "Only SELECT queries are permitted. INSERT, UPDATE, DELETE, DROP, CREATE, ALTER, TRUNCATE, and MERGE are blocked.",
    })
}

#[test]
fn module_registers_the_two_upstream_actions() {
    let tools = bigquery::tools();
    assert_eq!(tools.len(), 2);
    let names: Vec<&str> = tools.iter().map(|tool| tool.definition.name).collect();
    assert_eq!(names, ["run_bigquery_query", "describe_dataset"]);
    assert!(
        tools
            .iter()
            .all(|tool| tool.definition.module == "bigquery_tool")
    );
}

#[tokio::test]
async fn run_query_returns_the_projected_result_and_sends_the_upstream_request() {
    let body = json!({
        "jobComplete": true,
        "jobReference": {"jobId": "job-1"},
        "totalRows": "2",
        "totalBytesProcessed": "1024",
        "schema": {"fields": [
            {"name": "id", "type": "INTEGER", "mode": "REQUIRED"},
            {"name": "name", "type": "STRING", "mode": "NULLABLE"},
        ]},
        "rows": [
            {"f": [{"v": "1"}, {"v": "Alice"}]},
            {"f": [{"v": "2"}, {"v": "Bob"}]},
        ],
    })
    .to_string();
    let mock =
        Arc::new(MockHttpClient::new().with_response_for(HttpMethod::Post, QUERIES, 200, body));
    let ctx = context(mock.clone(), TOKEN, PROJECT);

    let value = tool("run_bigquery_query")
        .call(args(&[("sql", json!("SELECT id, name FROM users"))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({
            "success": true,
            "rows": [
                {"id": 1, "name": "Alice"},
                {"id": 2, "name": "Bob"},
            ],
            "total_rows": 2,
            "rows_returned": 2,
            "schema": [
                {"name": "id", "type": "INTEGER", "mode": "REQUIRED"},
                {"name": "name", "type": "STRING", "mode": "NULLABLE"},
            ],
            "bytes_processed": 1024,
            "query_truncated": false,
        })
    );

    let requests = mock.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method, HttpMethod::Post);
    assert_eq!(requests[0].url, QUERIES);
    assert!(requests[0].query.is_empty());
    assert_eq!(requests[0].headers, expected_headers());
    assert_eq!(requests[0].timeout, Duration::from_secs(60));
    assert!(!requests[0].follow_redirects);
}

#[tokio::test]
async fn run_query_caps_rows_and_reports_truncation() {
    let rows: Vec<Value> = (0..10)
        .map(|index| json!({"f": [{"v": index.to_string()}]}))
        .collect();
    let body = json!({
        "jobComplete": true,
        "jobReference": {"jobId": "job-1"},
        "totalRows": "10",
        "schema": {"fields": [{"name": "id", "type": "INTEGER"}]},
        "rows": rows,
    })
    .to_string();
    let mock =
        Arc::new(MockHttpClient::new().with_response_for(HttpMethod::Post, QUERIES, 200, body));
    let ctx = context(mock, TOKEN, PROJECT);

    let value = tool("run_bigquery_query")
        .call(
            args(&[
                ("sql", json!("SELECT id FROM users")),
                ("max_rows", json!(5)),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(value["total_rows"], json!(10));
    assert_eq!(value["rows_returned"], json!(5));
    assert_eq!(value["query_truncated"], json!(true));
    assert_eq!(
        value["rows"],
        json!([{"id": 0}, {"id": 1}, {"id": 2}, {"id": 3}, {"id": 4}])
    );
}

#[tokio::test]
async fn run_query_rebuilds_repeated_and_record_fields() {
    let body = json!({
        "jobComplete": true,
        "jobReference": {"jobId": "job-1"},
        "totalRows": "1",
        "schema": {"fields": [
            {"name": "id", "type": "INTEGER", "mode": "REQUIRED"},
            {"name": "tags", "type": "STRING", "mode": "REPEATED"},
            {"name": "profile", "type": "RECORD", "mode": "NULLABLE", "fields": [
                {"name": "nick", "type": "STRING", "mode": "NULLABLE"},
            ]},
        ]},
        "rows": [
            {"f": [
                {"v": "7"},
                {"v": [{"v": "a"}, {"v": "b"}]},
                {"v": {"f": [{"v": "neo"}]}},
            ]},
        ],
    })
    .to_string();
    let mock =
        Arc::new(MockHttpClient::new().with_response_for(HttpMethod::Post, QUERIES, 200, body));
    let ctx = context(mock, TOKEN, PROJECT);

    let value = tool("run_bigquery_query")
        .call(args(&[("sql", json!("SELECT * FROM t"))]), &ctx)
        .await;
    assert_eq!(
        value["rows"],
        json!([{"id": 7, "tags": ["a", "b"], "profile": {"nick": "neo"}}])
    );
}

#[tokio::test]
async fn run_query_polls_incomplete_jobs_once() {
    let pending = json!({"jobComplete": false, "jobReference": {"jobId": "job-1"}}).to_string();
    let complete = json!({
        "jobComplete": true,
        "jobReference": {"jobId": "job-1"},
        "totalRows": "0",
        "schema": {"fields": []},
        "rows": [],
    })
    .to_string();
    let poll_url = format!("{QUERIES}/job-1");
    let mock = Arc::new(
        MockHttpClient::new()
            .with_response_for(HttpMethod::Post, QUERIES, 200, pending)
            .with_response_for(HttpMethod::Get, &poll_url, 200, complete),
    );
    let ctx = context(mock.clone(), TOKEN, PROJECT);

    let value = tool("run_bigquery_query")
        .call(args(&[("sql", json!("SELECT 1"))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({
            "success": true,
            "rows": [],
            "total_rows": 0,
            "rows_returned": 0,
            "schema": [],
            "bytes_processed": 0,
            "query_truncated": false,
        })
    );
    let requests = mock.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[1].method, HttpMethod::Get);
    assert_eq!(requests[1].url, poll_url);
    assert_eq!(
        requests[1].query,
        vec![("maxResults".to_string(), "1000".to_string())]
    );
}

#[tokio::test]
async fn describe_dataset_lists_tables_and_sends_two_gets() {
    let list_url = format!("{API}/projects/{PROJECT}/datasets/my_dataset/tables");
    let detail_url = format!("{list_url}/users");
    let list_body = json!({
        "tables": [{"tableReference": {"tableId": "users"}, "type": "TABLE"}],
    })
    .to_string();
    let detail_body = json!({
        "tableReference": {"tableId": "users"},
        "type": "TABLE",
        "numRows": "1000",
        "numBytes": "10240",
        "schema": {"fields": [
            {"name": "id", "type": "INTEGER", "mode": "REQUIRED"},
            {"name": "email", "type": "STRING", "mode": "NULLABLE"},
        ]},
    })
    .to_string();
    let mock = Arc::new(
        MockHttpClient::new()
            .with_response(&list_url, 200, list_body)
            .with_response(&detail_url, 200, detail_body),
    );
    let ctx = context(mock.clone(), TOKEN, PROJECT);

    let value = tool("describe_dataset")
        .call(args(&[("dataset_id", json!("my_dataset"))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({
            "success": true,
            "dataset_id": "my_dataset",
            "project_id": PROJECT,
            "tables": [{
                "table_id": "users",
                "type": "TABLE",
                "row_count": 1000,
                "size_bytes": 10240,
                "columns": [
                    {"name": "id", "type": "INTEGER", "mode": "REQUIRED"},
                    {"name": "email", "type": "STRING", "mode": "NULLABLE"},
                ],
            }],
        })
    );

    let requests = mock.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].method, HttpMethod::Get);
    assert_eq!(requests[0].url, list_url);
    assert_eq!(
        requests[0].query,
        vec![("maxResults".to_string(), "1000".to_string())]
    );
    assert_eq!(requests[1].method, HttpMethod::Get);
    assert_eq!(requests[1].url, detail_url);
    assert!(requests[1].query.is_empty());
    for request in &requests {
        assert_eq!(request.headers, expected_headers());
        assert_eq!(request.timeout, Duration::from_secs(60));
        assert!(!request.follow_redirects);
    }
}

#[tokio::test]
async fn path_segments_are_percent_encoded() {
    let list_url = format!("{API}/projects/my%20project/datasets/my%20data/tables");
    let mock = Arc::new(MockHttpClient::new().with_response(&list_url, 200, r#"{"tables": []}"#));
    let ctx = context(mock.clone(), TOKEN, "my project");

    let value = tool("describe_dataset")
        .call(args(&[("dataset_id", json!("my data"))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({
            "success": true,
            "dataset_id": "my data",
            "project_id": "my project",
            "tables": [],
        })
    );
    assert_eq!(mock.requests()[0].url, list_url);
}

#[tokio::test]
async fn validation_and_credential_errors_make_no_request() {
    let mock = Arc::new(MockHttpClient::new());
    let ctx = context(mock.clone(), TOKEN, PROJECT);

    for sql in [
        "INSERT INTO table VALUES (1)",
        "update table set col = 1",
        "DELETE FROM table",
        "DROP TABLE t",
        "CREATE TABLE t (id INT)",
        "ALTER TABLE t ADD COLUMN c INT",
        "TRUNCATE TABLE t",
        "MERGE INTO t USING s ON true",
        "REPLACE INTO t VALUES (1)",
    ] {
        let value = tool("run_bigquery_query")
            .call(args(&[("sql", json!(sql))]), &ctx)
            .await;
        assert_eq!(value, write_error(), "write keyword {sql}");
    }

    let value = tool("run_bigquery_query")
        .call(
            args(&[("sql", json!("SELECT 1")), ("max_rows", json!(0))]),
            &ctx,
        )
        .await;
    assert_eq!(value, json!({"error": "max_rows must be at least 1"}));

    let value = tool("run_bigquery_query")
        .call(
            args(&[("sql", json!("SELECT 1")), ("max_rows", json!(10001))]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({
            "error": "max_rows cannot exceed 10000",
            "help": "For larger result sets, consider using pagination or exporting to Cloud Storage.",
        })
    );

    for dataset_id in [json!(""), json!("   ")] {
        let value = tool("describe_dataset")
            .call(args(&[("dataset_id", dataset_id)]), &ctx)
            .await;
        assert_eq!(value, json!({"error": "dataset_id is required"}));
    }

    // Without credentials the request is rejected before the transport.
    let no_credentials = context(mock.clone(), "", "");
    let value = tool("run_bigquery_query")
        .call(args(&[("sql", json!("SELECT 1"))]), &no_credentials)
        .await;
    assert_eq!(value, auth_error());

    // A token without a project fails before any request.
    let no_project = context(mock.clone(), TOKEN, "");
    let value = tool("run_bigquery_query")
        .call(args(&[("sql", json!("SELECT 1"))]), &no_project)
        .await;
    assert_eq!(
        value,
        json!({
            "error": "project_id is required",
            "help": "Pass project_id or set BIGQUERY_PROJECT_ID.",
        })
    );

    assert!(mock.requests().is_empty());
}

#[tokio::test]
async fn write_keywords_inside_comments_are_ignored() {
    let body = json!({
        "jobComplete": true,
        "jobReference": {"jobId": "job-1"},
        "totalRows": "0",
        "schema": {"fields": []},
        "rows": [],
    })
    .to_string();
    let mock =
        Arc::new(MockHttpClient::new().with_response_for(HttpMethod::Post, QUERIES, 200, body));
    let ctx = context(mock.clone(), TOKEN, PROJECT);
    let value = tool("run_bigquery_query")
        .call(
            args(&[(
                "sql",
                json!("-- DELETE is only a comment\n/* DROP too */ SELECT 1"),
            )]),
            &ctx,
        )
        .await;
    assert_eq!(value["success"], json!(true));
    assert_eq!(mock.requests().len(), 1);
}

#[tokio::test]
async fn rest_errors_map_to_the_upstream_dictionaries() {
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        QUERIES,
        403,
        json!({"error": {"code": 403, "message": "Permission denied for table project.dataset.table"}})
            .to_string(),
    ));
    let ctx = context(mock, TOKEN, PROJECT);
    let value = tool("run_bigquery_query")
        .call(args(&[("sql", json!("SELECT 1"))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({
            "error": "BigQuery permission denied: Permission denied for table project.dataset.table",
            "help": "Ensure your service account has the 'BigQuery Data Viewer' and 'BigQuery Job User' roles.",
        })
    );

    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        QUERIES,
        404,
        json!({"error": {"message": "Not found: Table project.dataset.nonexistent was not found"}})
            .to_string(),
    ));
    let ctx = context(mock, TOKEN, PROJECT);
    let value = tool("run_bigquery_query")
        .call(args(&[("sql", json!("SELECT 1"))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({
            "error": "BigQuery resource not found: Not found: Table project.dataset.nonexistent was not found",
            "help": "Check that the project, dataset, and table names are correct.",
        })
    );

    let mock =
        Arc::new(MockHttpClient::new().with_response_for(HttpMethod::Post, QUERIES, 500, "boom"));
    let ctx = context(mock, TOKEN, PROJECT);
    let value = tool("run_bigquery_query")
        .call(args(&[("sql", json!("SELECT 1"))]), &ctx)
        .await;
    assert_eq!(value, json!({"error": "BigQuery query failed: boom"}));

    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        QUERIES,
        401,
        "unauthorized",
    ));
    let ctx = context(mock, TOKEN, PROJECT);
    let value = tool("run_bigquery_query")
        .call(args(&[("sql", json!("SELECT 1"))]), &ctx)
        .await;
    assert_eq!(value, auth_error());
}

#[tokio::test]
async fn describe_dataset_maps_not_found_and_permission_errors() {
    let list_url = format!("{API}/projects/{PROJECT}/datasets/nonexistent/tables");
    let mock = Arc::new(
        MockHttpClient::new().with_response(
            &list_url,
            404,
            json!({"error": {"message": "Not found: Dataset project:nonexistent was not found"}})
                .to_string(),
        ),
    );
    let ctx = context(mock, TOKEN, PROJECT);
    let value = tool("describe_dataset")
        .call(args(&[("dataset_id", json!("nonexistent"))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({
            "error": "Dataset not found: nonexistent",
            "help": "Check that the dataset exists and you have access to it. Full error: Not found: Dataset project:nonexistent was not found",
        })
    );

    let mock = Arc::new(MockHttpClient::new().with_response(
        &list_url,
        403,
        json!({"error": {"message": "Permission denied for dataset"}}).to_string(),
    ));
    let ctx = context(mock, TOKEN, PROJECT);
    let value = tool("describe_dataset")
        .call(args(&[("dataset_id", json!("nonexistent"))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({
            "error": "Permission denied for dataset: nonexistent",
            "help": "Ensure your service account has the 'BigQuery Data Viewer' role.",
        })
    );
}

#[tokio::test]
async fn transport_and_decode_failures_match_the_upstream_prefixes() {
    let mock = Arc::new(MockHttpClient::new().with_timeout_for(HttpMethod::Post, QUERIES));
    let ctx = context(mock, TOKEN, PROJECT);
    let value = tool("run_bigquery_query")
        .call(args(&[("sql", json!("SELECT 1"))]), &ctx)
        .await;
    assert_eq!(value, json!({"error": "Request to BigQuery timed out"}));

    let mock = Arc::new(MockHttpClient::new().with_network_error_for(
        HttpMethod::Post,
        QUERIES,
        "connection refused",
    ));
    let ctx = context(mock, TOKEN, PROJECT);
    let value = tool("run_bigquery_query")
        .call(args(&[("sql", json!("SELECT 1"))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({"error": "BigQuery request failed: connection refused"})
    );

    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        QUERIES,
        200,
        "not json",
    ));
    let ctx = context(mock, TOKEN, PROJECT);
    let value = tool("run_bigquery_query")
        .call(args(&[("sql", json!("SELECT 1"))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({"error": "BigQuery API error: invalid JSON response"})
    );
}
