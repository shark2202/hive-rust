//! Pinecone index management and vector operations (9 actions).
//!
//! Trace: TOOL-04. Upstream:
//! `tools/src/aden_tools/tools/pinecone_tool/pinecone_tool.py`. Credentials:
//! `tools/src/aden_tools/credentials/pinecone.py` (`pinecone` ->
//! `PINECONE_API_KEY`). Contract: `contracts/integration-tools.json` module
//! `pinecone_tool`. Python is the parity source.
//!
//! Parity: control-plane calls target `https://api.pinecone.io` with the
//! `2025-04` version header; data-plane calls target `{index_host}` (an
//! `https://` prefix is added when the host omits it). Every request carries
//! `Api-Key`, `Content-Type` and `X-Pinecone-Api-Version`. The control plane
//! maps `202` to `{"status": "accepted"}` and empty bodies to
//! `{"status": "ok"}`; the data plane maps empty bodies to `{}`. `topK` is
//! clamped to 1..=10000.
//!
//! Known differences: invalid JSON bodies return
//! `Pinecone request failed: invalid JSON response` (R-036). The API key is
//! redacted from surfaced transport messages (R-018).

use std::time::Duration;

use serde_json::{Map, Value, json};

use crate::catalog::{
    ParamDef, RegisteredTool, ToolContext, ToolDef, error_object, optional_bool, optional_i64,
    optional_str,
};
use crate::http::{HttpError, HttpMethod, HttpRequest};
use crate::tools::ToolFuture;

/// Upstream module name.
pub const MODULE: &str = "pinecone_tool";
/// Control-plane API root.
pub const CONTROL_PLANE: &str = "https://api.pinecone.io";
/// API version sent on every request.
pub const API_VERSION: &str = "2025-04";
/// Upstream timeout (`httpx` calls with `timeout=30.0`).
pub const TIMEOUT: Duration = Duration::from_secs(30);
/// Credential-store key registered by `credentials/pinecone.py`.
pub const CREDENTIAL_NAME: &str = "pinecone";
/// Environment variable backing the API key.
pub const ENV_VAR: &str = "PINECONE_API_KEY";

fn token(ctx: &ToolContext) -> Option<String> {
    match ctx.credentials.get(CREDENTIAL_NAME) {
        Some(value) => (!value.is_empty()).then_some(value),
        None => std::env::var(ENV_VAR)
            .ok()
            .filter(|value| !value.is_empty()),
    }
}

fn auth_error() -> Value {
    json!({
        "error": "PINECONE_API_KEY not set",
        "help": "Get an API key at https://app.pinecone.io/ under API Keys",
    })
}

// ---------------------------------------------------------------------------
// JSON helpers
// ---------------------------------------------------------------------------

/// Python `text[:limit]` by characters (R-013).
fn truncate(text: &str, limit: usize) -> String {
    text.chars().take(limit).collect()
}

fn clamp(value: i64, low: i64, high: i64) -> i64 {
    value.max(low).min(high)
}

/// Python truthiness for JSON values (`if value:`).
fn is_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().is_some_and(|value| value != 0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
    }
}

/// Python `value.get(key, default)` without assuming an object.
fn get_or(value: &Value, key: &str, default: Value) -> Value {
    value.get(key).cloned().unwrap_or(default)
}

fn parse_json(body: &str) -> Value {
    match serde_json::from_str(body) {
        Ok(value) => value,
        Err(_) => error_object("Pinecone request failed: invalid JSON response"),
    }
}

fn headers(token: &str) -> Vec<(String, String)> {
    vec![
        ("Api-Key".to_string(), token.to_string()),
        ("Content-Type".to_string(), "application/json".to_string()),
        (
            "X-Pinecone-Api-Version".to_string(),
            API_VERSION.to_string(),
        ),
    ]
}

fn transport_error(error: HttpError, token: &str) -> Value {
    match error {
        HttpError::Timeout => error_object("Request to Pinecone timed out"),
        HttpError::Network(message) | HttpError::Other(message) => {
            let message = message.replace(token, "[REDACTED]");
            error_object(format!("Pinecone request failed: {message}"))
        }
    }
}

fn api_error(status: u16, body: &str) -> Value {
    error_object(format!(
        "Pinecone API error {status}: {}",
        truncate(body, 500)
    ))
}

fn unauthorized() -> Value {
    error_object("Unauthorized. Check your PINECONE_API_KEY.")
}

// ---------------------------------------------------------------------------
// Requests and response handling
// ---------------------------------------------------------------------------

fn control_status(status: u16, body: &str) -> Value {
    match status {
        401 => unauthorized(),
        202 => json!({"status": "accepted"}),
        status if status != 200 && status != 201 => api_error(status, body),
        _ => {
            if body.is_empty() {
                json!({"status": "ok"})
            } else {
                parse_json(body)
            }
        }
    }
}

fn data_status(status: u16, body: &str) -> Value {
    match status {
        401 => unauthorized(),
        status if status != 200 && status != 201 => api_error(status, body),
        _ => {
            if body.is_empty() {
                json!({})
            } else {
                parse_json(body)
            }
        }
    }
}

async fn control(
    ctx: &ToolContext,
    token: &str,
    method: HttpMethod,
    path: &str,
    query: Vec<(String, String)>,
    body: Option<Value>,
) -> Value {
    let request = HttpRequest {
        method,
        url: format!("{CONTROL_PLANE}{path}"),
        query,
        headers: headers(token),
        body: body.map(|value| value.to_string()),
        timeout: TIMEOUT,
        follow_redirects: false,
    };
    match ctx.http.send(request).await {
        Ok(response) => control_status(response.status, &response.body),
        Err(error) => transport_error(error, token),
    }
}

async fn data(
    ctx: &ToolContext,
    token: &str,
    method: HttpMethod,
    host: &str,
    path: &str,
    query: Vec<(String, String)>,
    body: Option<Value>,
) -> Value {
    let url = if host.starts_with("https://") {
        host.to_string()
    } else {
        format!("https://{host}")
    };
    let request = HttpRequest {
        method,
        url: format!("{url}{path}"),
        query,
        headers: headers(token),
        body: body.map(|value| value.to_string()),
        timeout: TIMEOUT,
        follow_redirects: false,
    };
    match ctx.http.send(request).await {
        Ok(response) => data_status(response.status, &response.body),
        Err(error) => transport_error(error, token),
    }
}

fn has_error(data: &Value) -> bool {
    data.is_object() && data.get("error").is_some()
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

fn handler_list_indexes(_args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let data = control(&ctx, &token, HttpMethod::Get, "/indexes", Vec::new(), None).await;
        if has_error(&data) {
            return data;
        }
        let indexes: Vec<Value> = data
            .get("indexes")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .map(|index| {
                        let status = index.get("status").unwrap_or(&Value::Null);
                        json!({
                            "name": get_or(index, "name", json!("")),
                            "dimension": get_or(index, "dimension", json!(0)),
                            "metric": get_or(index, "metric", json!("")),
                            "host": get_or(index, "host", json!("")),
                            "vector_type": get_or(index, "vector_type", json!("dense")),
                            "state": get_or(status, "state", json!("")),
                            "ready": get_or(status, "ready", json!(false)),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        json!({"indexes": indexes, "count": indexes.len()})
    })
}

fn handler_create_index(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let name = optional_str(&args, "name", "");
        let dimension = optional_i64(&args, "dimension", 0);
        if name.is_empty() || dimension == 0 {
            return error_object("name and dimension are required");
        }
        let metric = optional_str(&args, "metric", "cosine");
        let cloud = optional_str(&args, "cloud", "aws");
        let region = optional_str(&args, "region", "us-east-1");

        let mut body = Map::new();
        body.insert("name".to_string(), json!(name));
        body.insert("dimension".to_string(), json!(dimension));
        body.insert("metric".to_string(), json!(metric));
        body.insert(
            "spec".to_string(),
            json!({"serverless": {"cloud": cloud, "region": region}}),
        );

        let data = control(
            &ctx,
            &token,
            HttpMethod::Post,
            "/indexes",
            Vec::new(),
            Some(Value::Object(body)),
        )
        .await;
        if has_error(&data) {
            return data;
        }
        json!({
            "name": get_or(&data, "name", json!(name)),
            "dimension": get_or(&data, "dimension", json!(dimension)),
            "metric": get_or(&data, "metric", json!(metric)),
            "host": get_or(&data, "host", json!("")),
            "status": "created",
        })
    })
}

fn handler_describe_index(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let index_name = optional_str(&args, "index_name", "");
        if index_name.is_empty() {
            return error_object("index_name is required");
        }
        let data = control(
            &ctx,
            &token,
            HttpMethod::Get,
            &format!("/indexes/{index_name}"),
            Vec::new(),
            None,
        )
        .await;
        if has_error(&data) {
            return data;
        }
        let status = data.get("status").unwrap_or(&Value::Null);
        json!({
            "name": get_or(&data, "name", json!("")),
            "dimension": get_or(&data, "dimension", json!(0)),
            "metric": get_or(&data, "metric", json!("")),
            "host": get_or(&data, "host", json!("")),
            "vector_type": get_or(&data, "vector_type", json!("dense")),
            "state": get_or(status, "state", json!("")),
            "ready": get_or(status, "ready", json!(false)),
            "deletion_protection": get_or(&data, "deletion_protection", json!("disabled")),
            "spec": get_or(&data, "spec", json!({})),
        })
    })
}

fn handler_delete_index(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let index_name = optional_str(&args, "index_name", "");
        if index_name.is_empty() {
            return error_object("index_name is required");
        }
        let data = control(
            &ctx,
            &token,
            HttpMethod::Delete,
            &format!("/indexes/{index_name}"),
            Vec::new(),
            None,
        )
        .await;
        if has_error(&data) {
            return data;
        }
        json!({"index_name": index_name, "status": "deleted"})
    })
}

fn handler_upsert_vectors(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let index_host = optional_str(&args, "index_host", "");
        let vectors = args
            .get("vectors")
            .filter(|value| is_truthy(value))
            .cloned();
        let Some(vectors) = vectors else {
            return error_object("index_host and vectors are required");
        };
        if index_host.is_empty() {
            return error_object("index_host and vectors are required");
        }
        let namespace = optional_str(&args, "namespace", "");

        let mut body = Map::new();
        body.insert("vectors".to_string(), vectors);
        if !namespace.is_empty() {
            body.insert("namespace".to_string(), json!(namespace));
        }
        let data = data(
            &ctx,
            &token,
            HttpMethod::Post,
            &index_host,
            "/vectors/upsert",
            Vec::new(),
            Some(Value::Object(body)),
        )
        .await;
        if has_error(&data) {
            return data;
        }
        json!({"upserted_count": get_or(&data, "upsertedCount", json!(0))})
    })
}

fn handler_query_vectors(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let index_host = optional_str(&args, "index_host", "");
        if index_host.is_empty() {
            return error_object("index_host is required");
        }
        let vector = args.get("vector").filter(|value| is_truthy(value)).cloned();
        let id = optional_str(&args, "id", "");
        if vector.is_none() && id.is_empty() {
            return error_object("Either vector or id is required");
        }
        let top_k = clamp(optional_i64(&args, "top_k", 10), 1, 10000);
        let namespace = optional_str(&args, "namespace", "");
        let filter = args.get("filter").filter(|value| is_truthy(value)).cloned();
        let include_metadata = optional_bool(&args, "include_metadata", true);
        let include_values = optional_bool(&args, "include_values", false);

        let mut body = Map::new();
        body.insert("topK".to_string(), json!(top_k));
        body.insert("includeMetadata".to_string(), json!(include_metadata));
        body.insert("includeValues".to_string(), json!(include_values));
        if let Some(vector) = vector {
            body.insert("vector".to_string(), vector);
        }
        if !id.is_empty() {
            body.insert("id".to_string(), json!(id));
        }
        if !namespace.is_empty() {
            body.insert("namespace".to_string(), json!(namespace));
        }
        if let Some(filter) = filter {
            body.insert("filter".to_string(), filter);
        }

        let data = data(
            &ctx,
            &token,
            HttpMethod::Post,
            &index_host,
            "/query",
            Vec::new(),
            Some(Value::Object(body)),
        )
        .await;
        if has_error(&data) {
            return data;
        }
        let matches: Vec<Value> = data
            .get("matches")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .map(|matched| {
                        let mut projection = Map::new();
                        projection.insert("id".to_string(), get_or(matched, "id", json!("")));
                        projection
                            .insert("score".to_string(), get_or(matched, "score", json!(0.0)));
                        if include_metadata
                            && let Some(metadata) = matched.get("metadata")
                            && is_truthy(metadata)
                        {
                            projection.insert("metadata".to_string(), metadata.clone());
                        }
                        if include_values
                            && let Some(values) = matched.get("values")
                            && is_truthy(values)
                        {
                            projection.insert("values".to_string(), values.clone());
                        }
                        Value::Object(projection)
                    })
                    .collect()
            })
            .unwrap_or_default();
        json!({
            "matches": matches,
            "namespace": get_or(&data, "namespace", json!("")),
        })
    })
}

fn handler_fetch_vectors(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let index_host = optional_str(&args, "index_host", "");
        let ids = args.get("ids").filter(|value| is_truthy(value)).cloned();
        let Some(ids) = ids else {
            return error_object("index_host and ids are required");
        };
        if index_host.is_empty() {
            return error_object("index_host and ids are required");
        }
        let namespace = optional_str(&args, "namespace", "");

        // httpx expands a list value into repeated `ids=` query parameters.
        let mut query = Vec::new();
        if let Some(items) = ids.as_array() {
            for item in items {
                let text = match item {
                    Value::String(text) => text.clone(),
                    other => other.to_string(),
                };
                query.push(("ids".to_string(), text));
            }
        }
        if !namespace.is_empty() {
            query.push(("namespace".to_string(), namespace));
        }

        let data = data(
            &ctx,
            &token,
            HttpMethod::Get,
            &index_host,
            "/vectors/fetch",
            query,
            None,
        )
        .await;
        if has_error(&data) {
            return data;
        }
        let mut vectors = Map::new();
        if let Some(entries) = data.get("vectors").and_then(Value::as_object) {
            for (id, value) in entries {
                vectors.insert(
                    id.clone(),
                    json!({
                        "id": get_or(value, "id", json!(id)),
                        "values": get_or(value, "values", json!([])),
                        "metadata": value.get("metadata").cloned().unwrap_or(Value::Null),
                    }),
                );
            }
        }
        json!({
            "vectors": Value::Object(vectors),
            "namespace": get_or(&data, "namespace", json!("")),
        })
    })
}

fn handler_delete_vectors(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let index_host = optional_str(&args, "index_host", "");
        if index_host.is_empty() {
            return error_object("index_host is required");
        }
        let ids = args.get("ids").filter(|value| is_truthy(value)).cloned();
        let delete_all = optional_bool(&args, "delete_all", false);
        let filter = args.get("filter").filter(|value| is_truthy(value)).cloned();
        if ids.is_none() && !delete_all && filter.is_none() {
            return error_object("Provide ids, delete_all=True, or a filter");
        }
        let namespace = optional_str(&args, "namespace", "");

        let mut body = Map::new();
        if let Some(ids) = ids {
            body.insert("ids".to_string(), ids);
        }
        if !namespace.is_empty() {
            body.insert("namespace".to_string(), json!(namespace));
        }
        if delete_all {
            body.insert("deleteAll".to_string(), json!(true));
        }
        if let Some(filter) = filter {
            body.insert("filter".to_string(), filter);
        }
        let data = data(
            &ctx,
            &token,
            HttpMethod::Post,
            &index_host,
            "/vectors/delete",
            Vec::new(),
            Some(Value::Object(body)),
        )
        .await;
        if has_error(&data) {
            return data;
        }
        json!({"status": "deleted"})
    })
}

fn handler_index_stats(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let index_host = optional_str(&args, "index_host", "");
        if index_host.is_empty() {
            return error_object("index_host is required");
        }
        let data = data(
            &ctx,
            &token,
            HttpMethod::Post,
            &index_host,
            "/describe_index_stats",
            Vec::new(),
            Some(json!({})),
        )
        .await;
        if has_error(&data) {
            return data;
        }
        let mut namespaces = Map::new();
        if let Some(entries) = data.get("namespaces").and_then(Value::as_object) {
            for (name, value) in entries {
                namespaces.insert(
                    name.clone(),
                    json!({"vector_count": get_or(value, "vectorCount", json!(0))}),
                );
            }
        }
        json!({
            "namespaces": Value::Object(namespaces),
            "dimension": get_or(&data, "dimension", json!(0)),
            "total_vector_count": get_or(&data, "totalVectorCount", json!(0)),
            "metric": get_or(&data, "metric", json!("")),
            "vector_type": get_or(&data, "vectorType", json!("")),
        })
    })
}

// ---------------------------------------------------------------------------
// Registry
// ---------------------------------------------------------------------------

fn definition(name: &'static str, description: &'static str, params: Vec<ParamDef>) -> ToolDef {
    ToolDef::new(MODULE, name, description, params)
}

/// Every tool in this module, in upstream registration order.
pub fn tools() -> Vec<RegisteredTool> {
    vec![
        RegisteredTool::new(
            definition(
                "pinecone_list_indexes",
                "List all indexes in your Pinecone project.",
                vec![],
            ),
            handler_list_indexes,
        ),
        RegisteredTool::new(
            definition(
                "pinecone_create_index",
                "Create a new serverless Pinecone index.",
                vec![
                    ParamDef::required("name", "string"),
                    ParamDef::required("dimension", "integer"),
                    ParamDef::optional("metric", "string", json!("cosine")),
                    ParamDef::optional("cloud", "string", json!("aws")),
                    ParamDef::optional("region", "string", json!("us-east-1")),
                ],
            ),
            handler_create_index,
        ),
        RegisteredTool::new(
            definition(
                "pinecone_describe_index",
                "Get details about a specific Pinecone index.",
                vec![ParamDef::required("index_name", "string")],
            ),
            handler_describe_index,
        ),
        RegisteredTool::new(
            definition(
                "pinecone_delete_index",
                "Delete a Pinecone index. This is irreversible.",
                vec![ParamDef::required("index_name", "string")],
            ),
            handler_delete_index,
        ),
        RegisteredTool::new(
            definition(
                "pinecone_upsert_vectors",
                "Upsert vectors into a Pinecone index.",
                vec![
                    ParamDef::required("index_host", "string"),
                    ParamDef::required("vectors", "array"),
                    ParamDef::optional("namespace", "string", json!("")),
                ],
            ),
            handler_upsert_vectors,
        ),
        RegisteredTool::new(
            definition(
                "pinecone_query_vectors",
                "Query a Pinecone index for similar vectors.",
                vec![
                    ParamDef::required("index_host", "string"),
                    ParamDef::optional("vector", "array", Value::Null),
                    ParamDef::optional("id", "string", json!("")),
                    ParamDef::optional("top_k", "integer", json!(10)),
                    ParamDef::optional("namespace", "string", json!("")),
                    ParamDef::optional("filter", "object", Value::Null),
                    ParamDef::optional("include_metadata", "boolean", json!(true)),
                    ParamDef::optional("include_values", "boolean", json!(false)),
                ],
            ),
            handler_query_vectors,
        ),
        RegisteredTool::new(
            definition(
                "pinecone_fetch_vectors",
                "Fetch vectors by ID from a Pinecone index.",
                vec![
                    ParamDef::required("index_host", "string"),
                    ParamDef::required("ids", "array"),
                    ParamDef::optional("namespace", "string", json!("")),
                ],
            ),
            handler_fetch_vectors,
        ),
        RegisteredTool::new(
            definition(
                "pinecone_delete_vectors",
                "Delete vectors from a Pinecone index.",
                vec![
                    ParamDef::required("index_host", "string"),
                    ParamDef::optional("ids", "array", Value::Null),
                    ParamDef::optional("namespace", "string", json!("")),
                    ParamDef::optional("delete_all", "boolean", json!(false)),
                    ParamDef::optional("filter", "object", Value::Null),
                ],
            ),
            handler_delete_vectors,
        ),
        RegisteredTool::new(
            definition(
                "pinecone_index_stats",
                "Get statistics for a Pinecone index, including namespace vector counts.",
                vec![ParamDef::required("index_host", "string")],
            ),
            handler_index_stats,
        ),
    ]
}
