//! Behaviour parity for the Pinecone module (TOOL-04).
//!
//! Every request goes through `MockHttpClient`; no test touches the public
//! network (R-020). Each action has a success case asserting the complete JSON
//! plus method, URL (control vs data plane), query order, headers, body order
//! and timeout, and an error path (credential guard, argument guards, status
//! table, timeouts and API-key redaction, R-018).

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Map, Value, json};

use hive_integrations::RegisteredTool;
use hive_integrations::catalog::ToolContext;
use hive_integrations::credentials::EnvCredentials;
use hive_integrations::http::{HttpMethod, MockHttpClient, RecordedRequest};
use hive_integrations::tools::pinecone::{self, API_VERSION, CONTROL_PLANE};

const TOKEN: &str = "pinecone-key";
const TIMEOUT: Duration = Duration::from_secs(30);

fn tool(name: &str) -> RegisteredTool {
    pinecone::tools()
        .into_iter()
        .find(|registered| registered.definition.name == name)
        .unwrap_or_else(|| panic!("missing tool {name}"))
}

fn context(mock: Arc<MockHttpClient>) -> ToolContext {
    ToolContext::new(
        mock,
        Arc::new(EnvCredentials::for_testing(&[("pinecone", TOKEN)])),
    )
}

fn no_token_context(mock: Arc<MockHttpClient>) -> ToolContext {
    ToolContext::new(
        mock,
        Arc::new(EnvCredentials::for_testing(&[("pinecone", "")])),
    )
}

fn args(pairs: &[(&str, Value)]) -> Map<String, Value> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_string(), value.clone()))
        .collect()
}

fn control_url(path: &str) -> String {
    format!("{CONTROL_PLANE}{path}")
}

fn data_url(host: &str, path: &str) -> String {
    format!("https://{host}{path}")
}

fn query(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_string(), (*value).to_string()))
        .collect()
}

fn headers() -> Vec<(String, String)> {
    vec![
        ("Api-Key".to_string(), TOKEN.to_string()),
        ("Content-Type".to_string(), "application/json".to_string()),
        (
            "X-Pinecone-Api-Version".to_string(),
            API_VERSION.to_string(),
        ),
    ]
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
                "array" => json!(["x"]),
                "object" => json!({}),
                _ => json!("x"),
            };
            (param.name.to_string(), value)
        })
        .collect()
}

#[test]
fn every_action_requires_credentials() {
    for registered in pinecone::tools() {
        let mock = Arc::new(MockHttpClient::new());
        let ctx = no_token_context(mock);
        let value = futures::executor::block_on(registered.call(required_args(&registered), &ctx));
        assert_eq!(
            value,
            json!({
                "error": "PINECONE_API_KEY not set",
                "help": "Get an API key at https://app.pinecone.io/ under API Keys",
            }),
            "credential guard for {}",
            registered.definition.name
        );
    }
}

#[tokio::test]
async fn list_indexes_success_projects() {
    let response = json!({
        "indexes": [{
            "name": "idx",
            "dimension": 3,
            "metric": "cosine",
            "host": "idx-abc.svc.pinecone.io",
            "vector_type": "dense",
            "status": {"state": "Ready", "ready": true},
        }],
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &control_url("/indexes"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("pinecone_list_indexes").call(args(&[]), &ctx).await;
    assert_eq!(
        value,
        json!({
            "indexes": [{
                "name": "idx",
                "dimension": 3,
                "metric": "cosine",
                "host": "idx-abc.svc.pinecone.io",
                "vector_type": "dense",
                "state": "Ready",
                "ready": true,
            }],
            "count": 1,
        })
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Get,
        &control_url("/indexes"),
        query(&[]),
        None,
    );
}

#[tokio::test]
async fn create_index_success_orders_the_body() {
    let response = json!({"name": "idx", "dimension": 3, "metric": "cosine", "host": "h"});
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &control_url("/indexes"),
        201,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("pinecone_create_index")
        .call(
            args(&[("name", json!("idx")), ("dimension", json!(3))]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({
            "name": "idx",
            "dimension": 3,
            "metric": "cosine",
            "host": "h",
            "status": "created",
        })
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Post,
        &control_url("/indexes"),
        query(&[]),
        Some(json!({
            "name": "idx",
            "dimension": 3,
            "metric": "cosine",
            "spec": {"serverless": {"cloud": "aws", "region": "us-east-1"}},
        })),
    );
}

#[tokio::test]
async fn describe_index_success_projects() {
    let response = json!({
        "name": "idx",
        "dimension": 3,
        "metric": "cosine",
        "host": "h",
        "vector_type": "dense",
        "status": {"state": "Ready", "ready": true},
        "deletion_protection": "enabled",
        "spec": {"serverless": {"cloud": "aws", "region": "us-east-1"}},
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &control_url("/indexes/idx"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("pinecone_describe_index")
        .call(args(&[("index_name", json!("idx"))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({
            "name": "idx",
            "dimension": 3,
            "metric": "cosine",
            "host": "h",
            "vector_type": "dense",
            "state": "Ready",
            "ready": true,
            "deletion_protection": "enabled",
            "spec": {"serverless": {"cloud": "aws", "region": "us-east-1"}},
        })
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Get,
        &control_url("/indexes/idx"),
        query(&[]),
        None,
    );
}

#[tokio::test]
async fn delete_index_success_handles_an_empty_body() {
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Delete,
        &control_url("/indexes/idx"),
        200,
        "",
    ));
    let ctx = context(mock.clone());

    let value = tool("pinecone_delete_index")
        .call(args(&[("index_name", json!("idx"))]), &ctx)
        .await;
    assert_eq!(value, json!({"index_name": "idx", "status": "deleted"}));
    assert_request(
        &mock.requests()[0],
        HttpMethod::Delete,
        &control_url("/indexes/idx"),
        query(&[]),
        None,
    );
}

#[tokio::test]
async fn upsert_vectors_success_normalises_the_host() {
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &data_url("h", "/vectors/upsert"),
        200,
        json!({"upsertedCount": 2}).to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("pinecone_upsert_vectors")
        .call(
            args(&[
                ("index_host", json!("h")),
                ("vectors", json!([{"id": "a", "values": [1.0]}])),
                ("namespace", json!("ns")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(value, json!({"upserted_count": 2}));
    assert_request(
        &mock.requests()[0],
        HttpMethod::Post,
        &data_url("h", "/vectors/upsert"),
        query(&[]),
        Some(json!({
            "vectors": [{"id": "a", "values": [1.0]}],
            "namespace": "ns",
        })),
    );
}

#[tokio::test]
async fn query_vectors_success_projects_matches() {
    let mock = Arc::new(
        MockHttpClient::new().with_response_for(
            HttpMethod::Post,
            &data_url("h", "/query"),
            200,
            json!({
                "matches": [{
                    "id": "a",
                    "score": 0.5,
                    "metadata": {"k": "v"},
                    "values": [1.0, 2.0],
                }],
                "namespace": "ns",
            })
            .to_string(),
        ),
    );
    let ctx = context(mock.clone());

    let value = tool("pinecone_query_vectors")
        .call(
            args(&[
                ("index_host", json!("h")),
                ("vector", json!([1.0, 2.0])),
                ("top_k", json!(0)),
                ("namespace", json!("ns")),
                ("filter", json!({"k": "v"})),
                ("include_values", json!(true)),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({
            "matches": [{
                "id": "a",
                "score": 0.5,
                "metadata": {"k": "v"},
                "values": [1.0, 2.0],
            }],
            "namespace": "ns",
        })
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Post,
        &data_url("h", "/query"),
        query(&[]),
        Some(json!({
            "topK": 1,
            "includeMetadata": true,
            "includeValues": true,
            "vector": [1.0, 2.0],
            "namespace": "ns",
            "filter": {"k": "v"},
        })),
    );
}

#[tokio::test]
async fn fetch_vectors_success_repeats_ids_in_the_query() {
    let mock = Arc::new(
        MockHttpClient::new().with_response_for(
            HttpMethod::Get,
            &data_url("h", "/vectors/fetch"),
            200,
            json!({
                "vectors": {"a": {"id": "a", "values": [1.0], "metadata": null}},
                "namespace": "ns",
            })
            .to_string(),
        ),
    );
    let ctx = context(mock.clone());

    let value = tool("pinecone_fetch_vectors")
        .call(
            args(&[
                ("index_host", json!("h")),
                ("ids", json!(["a", "b"])),
                ("namespace", json!("ns")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({
            "vectors": {"a": {"id": "a", "values": [1.0], "metadata": null}},
            "namespace": "ns",
        })
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Get,
        &data_url("h", "/vectors/fetch"),
        query(&[("ids", "a"), ("ids", "b"), ("namespace", "ns")]),
        None,
    );
}

#[tokio::test]
async fn delete_vectors_success_orders_the_body() {
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &data_url("h", "/vectors/delete"),
        200,
        "",
    ));
    let ctx = context(mock.clone());

    let value = tool("pinecone_delete_vectors")
        .call(
            args(&[
                ("index_host", json!("h")),
                ("ids", json!(["a"])),
                ("namespace", json!("ns")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(value, json!({"status": "deleted"}));
    assert_request(
        &mock.requests()[0],
        HttpMethod::Post,
        &data_url("h", "/vectors/delete"),
        query(&[]),
        Some(json!({"ids": ["a"], "namespace": "ns"})),
    );
}

#[tokio::test]
async fn index_stats_success_projects_namespaces() {
    let mock = Arc::new(
        MockHttpClient::new().with_response_for(
            HttpMethod::Post,
            &data_url("h", "/describe_index_stats"),
            200,
            json!({
                "namespaces": {"ns": {"vectorCount": 3}},
                "dimension": 3,
                "totalVectorCount": 3,
                "metric": "cosine",
                "vectorType": "dense",
            })
            .to_string(),
        ),
    );
    let ctx = context(mock.clone());

    let value = tool("pinecone_index_stats")
        .call(args(&[("index_host", json!("h"))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({
            "namespaces": {"ns": {"vector_count": 3}},
            "dimension": 3,
            "total_vector_count": 3,
            "metric": "cosine",
            "vector_type": "dense",
        })
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Post,
        &data_url("h", "/describe_index_stats"),
        query(&[]),
        Some(json!({})),
    );
}

#[tokio::test]
async fn status_table_matches_upstream() {
    // Control plane: 401, 202 (accepted) and other errors.
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &control_url("/indexes"),
        401,
        "{}",
    ));
    let ctx = context(mock);
    assert_eq!(
        tool("pinecone_list_indexes").call(args(&[]), &ctx).await,
        json!({"error": "Unauthorized. Check your PINECONE_API_KEY."})
    );

    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &control_url("/indexes"),
        500,
        "boom",
    ));
    let ctx = context(mock);
    assert_eq!(
        tool("pinecone_list_indexes").call(args(&[]), &ctx).await,
        json!({"error": "Pinecone API error 500: boom"})
    );

    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &control_url("/indexes"),
        202,
        "",
    ));
    let ctx = context(mock);
    assert_eq!(
        tool("pinecone_create_index")
            .call(
                args(&[("name", json!("idx")), ("dimension", json!(3))]),
                &ctx,
            )
            .await,
        json!({
            "name": "idx",
            "dimension": 3,
            "metric": "cosine",
            "host": "",
            "status": "created",
        })
    );

    // Data plane: 401 and other errors.
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &data_url("h", "/describe_index_stats"),
        401,
        "{}",
    ));
    let ctx = context(mock);
    assert_eq!(
        tool("pinecone_index_stats")
            .call(args(&[("index_host", json!("h"))]), &ctx)
            .await,
        json!({"error": "Unauthorized. Check your PINECONE_API_KEY."})
    );

    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &data_url("h", "/query"),
        500,
        "boom",
    ));
    let ctx = context(mock);
    assert_eq!(
        tool("pinecone_query_vectors")
            .call(
                args(&[("index_host", json!("h")), ("id", json!("a"))]),
                &ctx,
            )
            .await,
        json!({"error": "Pinecone API error 500: boom"})
    );
}

#[tokio::test]
async fn validation_errors_make_no_request() {
    let mock = Arc::new(MockHttpClient::new());
    let ctx = context(mock.clone());

    assert_eq!(
        tool("pinecone_create_index")
            .call(
                args(&[("name", json!("idx")), ("dimension", json!(0))]),
                &ctx
            )
            .await,
        json!({"error": "name and dimension are required"})
    );
    assert_eq!(
        tool("pinecone_describe_index")
            .call(args(&[("index_name", json!(""))]), &ctx)
            .await,
        json!({"error": "index_name is required"})
    );
    assert_eq!(
        tool("pinecone_delete_index")
            .call(args(&[("index_name", json!(""))]), &ctx)
            .await,
        json!({"error": "index_name is required"})
    );
    assert_eq!(
        tool("pinecone_upsert_vectors")
            .call(args(&[("index_host", json!("h"))]), &ctx)
            .await,
        json!({"error": "index_host and vectors are required"})
    );
    assert_eq!(
        tool("pinecone_query_vectors")
            .call(args(&[("index_host", json!("h"))]), &ctx)
            .await,
        json!({"error": "Either vector or id is required"})
    );
    assert_eq!(
        tool("pinecone_query_vectors").call(args(&[]), &ctx).await,
        json!({"error": "index_host is required"})
    );
    assert_eq!(
        tool("pinecone_fetch_vectors")
            .call(args(&[("index_host", json!("h"))]), &ctx)
            .await,
        json!({"error": "index_host and ids are required"})
    );
    assert_eq!(
        tool("pinecone_delete_vectors")
            .call(args(&[("index_host", json!("h"))]), &ctx)
            .await,
        json!({"error": "Provide ids, delete_all=True, or a filter"})
    );
    assert_eq!(
        tool("pinecone_index_stats").call(args(&[]), &ctx).await,
        json!({"error": "index_host is required"})
    );
    assert!(mock.requests().is_empty());
}

#[tokio::test]
async fn transport_failures_match_upstream_and_redact_the_key() {
    let mock =
        Arc::new(MockHttpClient::new().with_timeout_for(HttpMethod::Get, &control_url("/indexes")));
    let ctx = context(mock);
    assert_eq!(
        tool("pinecone_list_indexes").call(args(&[]), &ctx).await,
        json!({"error": "Request to Pinecone timed out"})
    );

    let message = format!("connection failed for {TOKEN}");
    let mock = Arc::new(MockHttpClient::new().with_network_error_for(
        HttpMethod::Get,
        &control_url("/indexes"),
        &message,
    ));
    let ctx = context(mock);
    assert_eq!(
        tool("pinecone_list_indexes").call(args(&[]), &ctx).await,
        json!({"error": "Pinecone request failed: connection failed for [REDACTED]"})
    );
}
