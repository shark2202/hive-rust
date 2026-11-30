//! HuggingFace Hub, Inference API and Inference Endpoints tools.
//!
//! Trace: TOOL-04. Upstream:
//! `tools/src/aden_tools/tools/huggingface_tool/huggingface_tool.py`
//! (9 `@mcp.tool()` actions). Structural reference (not a runtime
//! dependency): `go_hive/go-hive/internal/tools/integrations/ai/huggingface.go`.
//! Contract: `contracts/integration-tools.json` (`module ==
//! "huggingface_tool"`).
//!
//! Parity: Hub API `https://huggingface.co/api`, Inference API
//! `https://api-inference.huggingface.co/models` (POST), Inference Endpoints
//! `https://api.endpoints.huggingface.cloud`; `HUGGINGFACE_TOKEN` through the
//! credential adapter (`huggingface`); 30 s Hub/Endpoints and 120 s inference
//! timeouts; `limit` clamped to `1..=100`, search tags sliced to the first 10,
//! error bodies truncated to 500 characters, and the upstream error
//! dictionaries (401/404/other/timeout/request failure, 503 model loading).

use std::time::Duration;

use serde_json::{Map, Value, json};

use crate::catalog::{
    ParamDef, RegisteredTool, ToolContext, ToolDef, error_object, optional_i64, optional_str,
    required_str,
};
use crate::http::{HttpError, HttpRequest, HttpResponse};
use crate::tools::ToolFuture;

/// Upstream module name.
pub const MODULE: &str = "huggingface_tool";
/// HuggingFace Hub API root.
pub const HUB_API: &str = "https://huggingface.co/api";
/// HuggingFace Inference API model root.
pub const INFERENCE_API: &str = "https://api-inference.huggingface.co/models";
/// HuggingFace Inference Endpoints API root.
pub const ENDPOINTS_API: &str = "https://api.endpoints.huggingface.cloud";
/// Upstream Hub/Endpoints timeout (`httpx.get(..., timeout=30.0)`).
pub const HUB_TIMEOUT: Duration = Duration::from_secs(30);
/// Upstream inference timeout (`_post(..., timeout=120.0)`).
pub const INFERENCE_TIMEOUT: Duration = Duration::from_secs(120);

/// Resolve the Hub token (`credentials.get("huggingface")` then
/// `HUGGINGFACE_TOKEN`). An empty value is treated as missing, matching
/// Python's `if not _get_token(...)`.
fn token(ctx: &ToolContext) -> Option<String> {
    let token = ctx
        .credentials
        .get("huggingface")
        .or_else(|| std::env::var("HUGGINGFACE_TOKEN").ok())?;
    if token.is_empty() { None } else { Some(token) }
}

fn auth_error() -> Value {
    json!({
        "error": "HUGGINGFACE_TOKEN not set",
        "help": "Get a token at https://huggingface.co/settings/tokens",
    })
}

fn auth_headers(token: &str) -> Vec<(&'static str, String)> {
    vec![("Authorization", format!("Bearer {token}"))]
}

/// Python `resp.text[:limit]` (character, not byte, slicing — R-013).
fn truncate(text: &str, limit: usize) -> String {
    text.chars().take(limit).collect()
}

/// Python `dict.get(name, default)`: keep a present value (including `null`),
/// otherwise use `default`.
fn field(value: &Value, name: &str, default: Value) -> Value {
    value.get(name).cloned().unwrap_or(default)
}

/// [`field`] for an already-unwrapped nested JSON object.
fn map_field(map: &Map<String, Value>, name: &str, default: Value) -> Value {
    map.get(name).cloned().unwrap_or(default)
}

/// Python `value.get("tags", [])[:limit]` for search results. A missing or
/// non-array `tags` projects to `[]` (defensive; the upstream API returns a
/// list).
fn first_tags(value: &Value, limit: usize) -> Value {
    match value.get("tags").and_then(Value::as_array) {
        Some(tags) => Value::Array(tags.iter().take(limit).cloned().collect()),
        None => Value::Array(Vec::new()),
    }
}

/// Upstream `resp.headers.get("content-type", "").startswith("application/json")`:
/// header names are case-insensitive (httpx), values are prefix-checked
/// case-sensitively.
fn content_type_is_json(response: &HttpResponse) -> bool {
    response
        .headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("content-type"))
        .is_some_and(|(_, value)| value.starts_with("application/json"))
}

/// One Hub API GET, mapped onto the upstream `_get` dictionaries.
async fn hub_get(ctx: &ToolContext, token: &str, path: &str, params: &[(&str, String)]) -> Value {
    let url = format!("{HUB_API}{path}");
    let response = match ctx
        .http
        .get(&url, params, &auth_headers(token), HUB_TIMEOUT)
        .await
    {
        Ok(response) => response,
        Err(HttpError::Timeout) => {
            return error_object("Request to HuggingFace timed out");
        }
        Err(HttpError::Network(message) | HttpError::Other(message)) => {
            return error_object(format!("HuggingFace request failed: {message}"));
        }
    };
    if response.status == 401 {
        return error_object("Unauthorized. Check your HUGGINGFACE_TOKEN.");
    }
    if response.status == 404 {
        return error_object(format!("Not found: {path}"));
    }
    if response.status != 200 {
        return error_object(format!(
            "HuggingFace API error {}: {}",
            response.status,
            truncate(&response.body, 500)
        ));
    }
    match serde_json::from_str(&response.body) {
        Ok(value) => value,
        Err(error) => error_object(format!("HuggingFace request failed: {error}")),
    }
}

/// One Inference API POST, mapped onto the upstream `_post` dictionaries.
async fn inference_post(ctx: &ToolContext, token: &str, model_id: &str, payload: &Value) -> Value {
    let url = format!("{INFERENCE_API}/{model_id}");
    let headers = vec![
        ("Content-Type", "application/json".to_string()),
        ("Authorization", format!("Bearer {token}")),
    ];
    let response = match ctx
        .http
        .send(HttpRequest::post(
            &url,
            &headers,
            payload.to_string(),
            INFERENCE_TIMEOUT,
        ))
        .await
    {
        Ok(response) => response,
        Err(HttpError::Timeout) => {
            return error_object(
                "Inference request timed out. Try a smaller input or a faster model.",
            );
        }
        Err(HttpError::Network(message) | HttpError::Other(message)) => {
            return error_object(format!("HuggingFace inference request failed: {message}"));
        }
    };
    match response.status {
        401 => error_object("Unauthorized. Check your HUGGINGFACE_TOKEN."),
        404 => error_object(format!("Model not found: {url}")),
        503 => {
            let mut estimated = json!("unknown");
            if content_type_is_json(&response) {
                match serde_json::from_str::<Value>(&response.body) {
                    Ok(Value::Object(body)) => {
                        if let Some(value) = body.get("estimated_time") {
                            estimated = value.clone();
                        }
                    }
                    Ok(_) => {}
                    Err(error) => {
                        return error_object(format!(
                            "HuggingFace inference request failed: {error}"
                        ));
                    }
                }
            }
            json!({
                "error": "Model is loading",
                "estimated_time": estimated,
                "help": "The model is being loaded. Retry after the estimated time.",
            })
        }
        200 => match serde_json::from_str(&response.body) {
            Ok(value) => value,
            Err(error) => error_object(format!("HuggingFace inference request failed: {error}")),
        },
        status => error_object(format!(
            "HuggingFace Inference API error {status}: {}",
            truncate(&response.body, 500)
        )),
    }
}

/// Shared search parameter block (`sort`, `direction=-1`, clamped `limit`,
/// then optional `search`/`author`).
fn search_params(args: &Map<String, Value>, default_sort: &str) -> Vec<(&'static str, String)> {
    let mut params = vec![
        ("sort", optional_str(args, "sort", default_sort)),
        ("direction", "-1".to_string()),
        (
            "limit",
            optional_i64(args, "limit", 20).clamp(1, 100).to_string(),
        ),
    ];
    let query = optional_str(args, "query", "");
    if !query.is_empty() {
        params.push(("search", query));
    }
    let author = optional_str(args, "author", "");
    if !author.is_empty() {
        params.push(("author", author));
    }
    params
}

fn project_models(data: &Value) -> Value {
    let models: Vec<Value> = data
        .as_array()
        .map(|items| {
            items
                .iter()
                .map(|model| {
                    json!({
                        "id": field(model, "id", json!("")),
                        "author": field(model, "author", json!("")),
                        "downloads": field(model, "downloads", json!(0)),
                        "likes": field(model, "likes", json!(0)),
                        "pipeline_tag": field(model, "pipeline_tag", json!("")),
                        "tags": first_tags(model, 10),
                        "last_modified": field(model, "lastModified", json!("")),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let count = models.len();
    json!({"models": models, "count": count})
}

fn project_model_detail(data: &Value) -> Value {
    json!({
        "id": field(data, "id", json!("")),
        "author": field(data, "author", json!("")),
        "downloads": field(data, "downloads", json!(0)),
        "likes": field(data, "likes", json!(0)),
        "pipeline_tag": field(data, "pipeline_tag", json!("")),
        "tags": field(data, "tags", json!([])),
        "library_name": field(data, "library_name", json!("")),
        "model_index": field(data, "model-index", Value::Null),
        "card_data": field(data, "cardData", Value::Null),
        "private": field(data, "private", json!(false)),
        "last_modified": field(data, "lastModified", json!("")),
        "created_at": field(data, "createdAt", json!("")),
    })
}

fn project_datasets(data: &Value) -> Value {
    let datasets: Vec<Value> = data
        .as_array()
        .map(|items| {
            items
                .iter()
                .map(|dataset| {
                    json!({
                        "id": field(dataset, "id", json!("")),
                        "author": field(dataset, "author", json!("")),
                        "downloads": field(dataset, "downloads", json!(0)),
                        "likes": field(dataset, "likes", json!(0)),
                        "tags": first_tags(dataset, 10),
                        "last_modified": field(dataset, "lastModified", json!("")),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let count = datasets.len();
    json!({"datasets": datasets, "count": count})
}

fn project_dataset_detail(data: &Value) -> Value {
    json!({
        "id": field(data, "id", json!("")),
        "author": field(data, "author", json!("")),
        "downloads": field(data, "downloads", json!(0)),
        "likes": field(data, "likes", json!(0)),
        "tags": field(data, "tags", json!([])),
        "card_data": field(data, "cardData", Value::Null),
        "private": field(data, "private", json!(false)),
        "last_modified": field(data, "lastModified", json!("")),
        "created_at": field(data, "createdAt", json!("")),
    })
}

fn project_spaces(data: &Value) -> Value {
    let spaces: Vec<Value> = data
        .as_array()
        .map(|items| {
            items
                .iter()
                .map(|space| {
                    json!({
                        "id": field(space, "id", json!("")),
                        "author": field(space, "author", json!("")),
                        "likes": field(space, "likes", json!(0)),
                        "sdk": field(space, "sdk", json!("")),
                        "tags": first_tags(space, 10),
                        "last_modified": field(space, "lastModified", json!("")),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let count = spaces.len();
    json!({"spaces": spaces, "count": count})
}

fn handler_search_models(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let params = search_params(&args, "downloads");
        let data = hub_get(&ctx, &token, "/models", &params).await;
        if data.get("error").is_some() {
            return data;
        }
        project_models(&data)
    })
}

fn handler_get_model(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let Ok(model_id) = required_str(&args, "model_id") else {
            return error_object("model_id is required");
        };
        if model_id.is_empty() {
            return error_object("model_id is required");
        }
        let data = hub_get(&ctx, &token, &format!("/models/{model_id}"), &[]).await;
        if data.get("error").is_some() {
            return data;
        }
        project_model_detail(&data)
    })
}

fn handler_search_datasets(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let params = search_params(&args, "downloads");
        let data = hub_get(&ctx, &token, "/datasets", &params).await;
        if data.get("error").is_some() {
            return data;
        }
        project_datasets(&data)
    })
}

fn handler_get_dataset(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let Ok(dataset_id) = required_str(&args, "dataset_id") else {
            return error_object("dataset_id is required");
        };
        if dataset_id.is_empty() {
            return error_object("dataset_id is required");
        }
        let data = hub_get(&ctx, &token, &format!("/datasets/{dataset_id}"), &[]).await;
        if data.get("error").is_some() {
            return data;
        }
        project_dataset_detail(&data)
    })
}

fn handler_search_spaces(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let params = search_params(&args, "likes");
        let data = hub_get(&ctx, &token, "/spaces", &params).await;
        if data.get("error").is_some() {
            return data;
        }
        project_spaces(&data)
    })
}

fn handler_whoami(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let _ = args;
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let data = hub_get(&ctx, &token, "/whoami-v2", &[]).await;
        if data.get("error").is_some() {
            return data;
        }
        let orgs: Vec<Value> = data
            .get("orgs")
            .and_then(Value::as_array)
            .map(|orgs| {
                orgs.iter()
                    .map(|org| {
                        json!({
                            "name": field(org, "name", json!("")),
                            "role": field(org, "roleInOrg", json!("")),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        json!({
            "name": field(&data, "name", json!("")),
            "fullname": field(&data, "fullname", json!("")),
            "email": field(&data, "email", json!("")),
            "avatar_url": field(&data, "avatarUrl", json!("")),
            "orgs": orgs,
            "type": field(&data, "type", json!("")),
        })
    })
}

fn handler_run_inference(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let Ok(model_id) = required_str(&args, "model_id") else {
            return error_object("model_id is required");
        };
        if model_id.is_empty() {
            return error_object("model_id is required");
        }
        let Ok(inputs) = required_str(&args, "inputs") else {
            return error_object("inputs is required");
        };
        if inputs.is_empty() {
            return error_object("inputs is required");
        }

        let mut payload = Map::new();
        payload.insert("inputs".to_string(), json!(inputs));
        let parameters = optional_str(&args, "parameters", "");
        if !parameters.is_empty() {
            match serde_json::from_str::<Value>(&parameters) {
                Ok(value) => {
                    payload.insert("parameters".to_string(), value);
                }
                Err(_) => return error_object("parameters must be a valid JSON string"),
            }
        }

        let data = inference_post(&ctx, &token, &model_id, &Value::Object(payload)).await;
        if data.get("error").is_some() {
            return data;
        }
        let task = optional_str(&args, "task", "");
        let task = if task.is_empty() {
            "auto".to_string()
        } else {
            task
        };
        json!({
            "model_id": model_id,
            "task": task,
            "output": data,
        })
    })
}

fn handler_run_embedding(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let Ok(model_id) = required_str(&args, "model_id") else {
            return error_object("model_id is required");
        };
        if model_id.is_empty() {
            return error_object("model_id is required");
        }
        let Ok(inputs) = required_str(&args, "inputs") else {
            return error_object("inputs is required");
        };
        if inputs.is_empty() {
            return error_object("inputs is required");
        }

        let payload = json!({"inputs": inputs});
        let data = inference_post(&ctx, &token, &model_id, &payload).await;
        if data.get("error").is_some() {
            return data;
        }

        let embedding = match data {
            Value::Array(items) => Value::Array(items),
            _ => Value::Array(Vec::new()),
        };
        let dimensions = match embedding.as_array().and_then(|items| items.first()) {
            // Python `isinstance(embedding[0], (int, float))`; `bool` is an
            // `int` subclass there, so keep it in the number branch.
            Some(Value::Number(_) | Value::Bool(_)) => embedding.as_array().map_or(0, Vec::len),
            _ => 0,
        };
        json!({
            "model_id": model_id,
            "embedding": embedding,
            "dimensions": dimensions,
        })
    })
}

fn handler_list_inference_endpoints(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let namespace = optional_str(&args, "namespace", "");
        let path = if namespace.is_empty() {
            "/api/endpoints".to_string()
        } else {
            format!("/api/endpoints/{namespace}")
        };
        let url = format!("{ENDPOINTS_API}{path}");

        let response = match ctx
            .http
            .get(&url, &[], &auth_headers(&token), HUB_TIMEOUT)
            .await
        {
            Ok(response) => response,
            Err(HttpError::Timeout) => {
                return error_object("Request to HuggingFace Endpoints API timed out");
            }
            Err(HttpError::Network(message) | HttpError::Other(message)) => {
                return error_object(format!("Endpoints request failed: {message}"));
            }
        };
        if response.status == 401 {
            return error_object("Unauthorized. Check your HUGGINGFACE_TOKEN.");
        }
        if response.status != 200 {
            return error_object(format!(
                "Failed to list endpoints (HTTP {}): {}",
                response.status,
                truncate(&response.body, 500)
            ));
        }
        let data: Value = match serde_json::from_str(&response.body) {
            Ok(value) => value,
            Err(error) => {
                return error_object(format!("Endpoints request failed: {error}"));
            }
        };

        // Python: `data.get("items", data) if isinstance(data, dict) else data`.
        let items = match &data {
            Value::Object(object) => object.get("items").cloned().unwrap_or_else(|| data.clone()),
            other => other.clone(),
        };
        let endpoints: Vec<Value> = items
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .map(|endpoint| {
                        let model = match endpoint.get("model") {
                            Some(Value::Object(model)) => map_field(model, "repository", json!("")),
                            other => other.cloned().unwrap_or_else(|| json!("")),
                        };
                        let (status, url) = match endpoint.get("status") {
                            Some(Value::Object(status)) => (
                                map_field(status, "state", json!("")),
                                map_field(status, "url", json!("")),
                            ),
                            other => (other.cloned().unwrap_or_else(|| json!("")), json!("")),
                        };
                        let (provider, region) = match endpoint.get("provider") {
                            Some(Value::Object(provider)) => (
                                map_field(provider, "vendor", json!("")),
                                map_field(provider, "region", json!("")),
                            ),
                            _ => (json!(""), json!("")),
                        };
                        json!({
                            "name": field(endpoint, "name", json!("")),
                            "model": model,
                            "status": status,
                            "url": url,
                            "type": field(endpoint, "type", json!("")),
                            "provider": provider,
                            "region": region,
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        let count = endpoints.len();
        json!({"endpoints": endpoints, "count": count})
    })
}

fn definition(name: &'static str, description: &'static str, params: Vec<ParamDef>) -> ToolDef {
    ToolDef::new(MODULE, name, description, params)
}

fn search_params_defs() -> Vec<ParamDef> {
    vec![
        ParamDef::optional("query", "string", json!("")),
        ParamDef::optional("author", "string", json!("")),
        ParamDef::optional("sort", "string", json!("downloads")),
        ParamDef::optional("limit", "integer", json!(20)),
    ]
}

/// Every tool in this module.
pub fn tools() -> Vec<RegisteredTool> {
    vec![
        RegisteredTool::new(
            definition(
                "huggingface_search_models",
                "Search for models on HuggingFace Hub.",
                search_params_defs(),
            ),
            handler_search_models,
        ),
        RegisteredTool::new(
            definition(
                "huggingface_get_model",
                "Get details about a specific model on HuggingFace Hub.",
                vec![ParamDef::required("model_id", "string")],
            ),
            handler_get_model,
        ),
        RegisteredTool::new(
            definition(
                "huggingface_search_datasets",
                "Search for datasets on HuggingFace Hub.",
                search_params_defs(),
            ),
            handler_search_datasets,
        ),
        RegisteredTool::new(
            definition(
                "huggingface_get_dataset",
                "Get details about a specific dataset on HuggingFace Hub.",
                vec![ParamDef::required("dataset_id", "string")],
            ),
            handler_get_dataset,
        ),
        RegisteredTool::new(
            definition(
                "huggingface_search_spaces",
                "Search for Spaces on HuggingFace Hub.",
                vec![
                    ParamDef::optional("query", "string", json!("")),
                    ParamDef::optional("author", "string", json!("")),
                    ParamDef::optional("sort", "string", json!("likes")),
                    ParamDef::optional("limit", "integer", json!(20)),
                ],
            ),
            handler_search_spaces,
        ),
        RegisteredTool::new(
            definition(
                "huggingface_whoami",
                "Get info about the authenticated HuggingFace user.",
                Vec::new(),
            ),
            handler_whoami,
        ),
        RegisteredTool::new(
            definition(
                "huggingface_run_inference",
                "Run inference on a HuggingFace model via the Inference API.",
                vec![
                    ParamDef::required("model_id", "string"),
                    ParamDef::required("inputs", "string"),
                    ParamDef::optional("task", "string", json!("")),
                    ParamDef::optional("parameters", "string", json!("")),
                ],
            ),
            handler_run_inference,
        ),
        RegisteredTool::new(
            definition(
                "huggingface_run_embedding",
                "Generate text embeddings using a HuggingFace model via the Inference API.",
                vec![
                    ParamDef::required("model_id", "string"),
                    ParamDef::required("inputs", "string"),
                ],
            ),
            handler_run_embedding,
        ),
        RegisteredTool::new(
            definition(
                "huggingface_list_inference_endpoints",
                "List deployed Inference Endpoints on HuggingFace.",
                vec![ParamDef::optional("namespace", "string", json!(""))],
            ),
            handler_list_inference_endpoints,
        ),
    ]
}
