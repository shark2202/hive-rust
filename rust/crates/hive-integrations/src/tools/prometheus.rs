//! Prometheus PromQL query tools.
//!
//! Trace: TOOL-03. Upstream:
//! `tools/src/aden_tools/tools/prometheus_tool/prometheus_tool.py`
//! (`prometheus_query`, `prometheus_query_range`). Credentials:
//! `tools/src/aden_tools/credentials/prometheus.py` (`prometheus` →
//! `PROMETHEUS_BASE_URL`, description "Base URL of Prometheus server").
//!
//! Parity: both actions GET `<base_url>/api/v1/query` and
//! `<base_url>/api/v1/query_range` with a 5 s default timeout, an optional
//! `Authorization: Bearer` token (takes priority) or HTTP Basic auth, and the
//! upstream query order (`query`; `query`, `start`, `end`, `step`). Responses
//! return the upstream success dictionaries (including the decoded `raw` body);
//! errors keep the upstream dictionaries: `Query must be between 1 and 1000
//! characters`, `start and end time are required`, the missing-credential
//! dictionary, `Prometheus returned status <status>` + `details`,
//! `Prometheus query failed` / `Prometheus range query failed` + `details`,
//! `Request to Prometheus timed out`, `Failed to connect to Prometheus` and
//! `Unexpected error: <e>`.
//!
//! The contract records the resolved `timeout` default (`5`), matching what
//! FastMCP exposes to the model; the handler resolves that
//! constant to its upstream value, 5 seconds.

use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde_json::{Map, Value, json};

use crate::catalog::{
    ParamDef, RegisteredTool, ToolContext, ToolDef, error_object, optional_i64, optional_str,
    required_str,
};
use crate::http::HttpError;
use crate::tools::ToolFuture;

/// Upstream module name.
pub const MODULE: &str = "prometheus_tool";
/// Upstream `DEFAULT_TIMEOUT`.
pub const DEFAULT_TIMEOUT_SECS: i64 = 5;
/// Upstream accepted timeout range (`1..=30`).
pub const MIN_TIMEOUT_SECS: i64 = 1;
/// Upstream accepted timeout range (`1..=30`).
pub const MAX_TIMEOUT_SECS: i64 = 30;
/// Upstream credential description (`CREDENTIAL_SPECS["prometheus"]`).
pub const CREDENTIAL_DESCRIPTION: &str = "Base URL of Prometheus server";
/// Upstream `api_key_instructions` (byte-for-byte, including the trailing newline).
pub const CREDENTIAL_HELP: &str = concat!(
    "To configure Prometheus access:\n",
    "\n",
    "1. Set your Prometheus base URL:\n",
    "   export PROMETHEUS_BASE_URL=http://localhost:9090\n",
    "\n",
    "Optional authentication:\n",
    "\n",
    "2. For Bearer Token:\n",
    "   export PROMETHEUS_TOKEN=your-token\n",
    "\n",
    "3. For Basic Auth:\n",
    "   export PROMETHEUS_USERNAME=admin\n",
    "   export PROMETHEUS_PASSWORD=secret\n",
    "\n",
    "Notes:\n",
    "- PROMETHEUS_BASE_URL is required\n",
    "- Authentication is optional (most local setups don’t need it)\n",
);

/// Authentication selected for a Prometheus request.
enum Auth {
    /// No auth header.
    None,
    /// `Authorization: Bearer <token>`.
    Bearer(String),
    /// `Authorization: Basic <base64(username:password)>`.
    Basic(String, String),
}

fn credential_or_env(ctx: &ToolContext, name: &str) -> Option<String> {
    ctx.credentials
        .get(name)
        .or_else(|| std::env::var(name).ok())
        .filter(|value| !value.is_empty())
}

/// Upstream `_get_prometheus_base_url`: credential store (`prometheus`) first,
/// then `PROMETHEUS_BASE_URL`.
fn base_url(ctx: &ToolContext) -> Option<String> {
    ctx.credentials
        .get("prometheus")
        .filter(|value| !value.is_empty())
        .or_else(|| std::env::var("PROMETHEUS_BASE_URL").ok())
        .filter(|value| !value.is_empty())
}

/// Upstream `_get_auth`: bearer token wins, then username + password.
fn auth(ctx: &ToolContext) -> Auth {
    if let Some(token) = credential_or_env(ctx, "PROMETHEUS_TOKEN") {
        return Auth::Bearer(token);
    }
    let username = credential_or_env(ctx, "PROMETHEUS_USERNAME");
    let password = credential_or_env(ctx, "PROMETHEUS_PASSWORD");
    match (username, password) {
        (Some(username), Some(password)) => Auth::Basic(username, password),
        _ => Auth::None,
    }
}

fn auth_headers(auth: &Auth) -> Vec<(&'static str, String)> {
    match auth {
        Auth::None => Vec::new(),
        Auth::Bearer(token) => vec![("Authorization", format!("Bearer {token}"))],
        Auth::Basic(username, password) => {
            let encoded = BASE64.encode(format!("{username}:{password}"));
            vec![("Authorization", format!("Basic {encoded}"))]
        }
    }
}

fn missing_credential_response() -> Value {
    json!({
        "error": format!("Missing required credential: {CREDENTIAL_DESCRIPTION}"),
        "help": CREDENTIAL_HELP,
        "success": false,
    })
}

fn query_validation_error() -> Value {
    error_object("Query must be between 1 and 1000 characters")
}

/// Upstream validates `if not query or len(query) > 1000` (Python counts
/// characters, not UTF-8 bytes; R-013).
fn validated_query(args: &Map<String, Value>) -> Result<String, Value> {
    let Ok(query) = required_str(args, "query") else {
        return Err(query_validation_error());
    };
    if query.is_empty() || query.chars().count() > 1000 {
        return Err(query_validation_error());
    }
    Ok(query)
}

/// Upstream resets an out-of-range timeout to `DEFAULT_TIMEOUT`.
fn request_timeout(args: &Map<String, Value>) -> Duration {
    let value = optional_i64(args, "timeout", DEFAULT_TIMEOUT_SECS);
    let seconds = if (MIN_TIMEOUT_SECS..=MAX_TIMEOUT_SECS).contains(&value) {
        value
    } else {
        DEFAULT_TIMEOUT_SECS
    };
    Duration::from_secs(seconds.unsigned_abs())
}

/// Map a transport failure onto the upstream `httpx` dictionaries.
fn transport_error(error: HttpError) -> Value {
    match error {
        HttpError::Timeout => error_object("Request to Prometheus timed out"),
        HttpError::Network(_) => json!({
            "error": "Failed to connect to Prometheus",
            "help": "Check if Prometheus is running and base_url is correct",
        }),
        HttpError::Other(message) => error_object(format!("Unexpected error: {message}")),
    }
}

/// Shared status/body handling for both actions.
fn decode_body(response_body: &str, failure_label: &str) -> Result<Value, Value> {
    let data: Value = match serde_json::from_str(response_body) {
        Ok(value) => value,
        Err(error) => return Err(error_object(format!("Unexpected error: {error}"))),
    };
    if data.get("status").and_then(Value::as_str) != Some("success") {
        return Err(json!({
            "error": failure_label,
            "details": data,
        }));
    }
    Ok(data)
}

/// Upstream `data.get("data", {}).get("result", [])`.
fn result_array(data: &Value) -> Value {
    data.get("data")
        .and_then(|value| value.get("result"))
        .cloned()
        .unwrap_or_else(|| json!([]))
}

fn definition() -> ToolDef {
    ToolDef::new(
        MODULE,
        "prometheus_query",
        "Query Prometheus using PromQL.",
        vec![
            ParamDef::required("query", "string"),
            ParamDef::optional("timeout", "integer", json!(DEFAULT_TIMEOUT_SECS)),
        ],
    )
}

fn range_definition() -> ToolDef {
    ToolDef::new(
        MODULE,
        "prometheus_query_range",
        "Query Prometheus over a time range using PromQL.",
        vec![
            ParamDef::required("query", "string"),
            ParamDef::required("start", "string"),
            ParamDef::required("end", "string"),
            ParamDef::optional("step", "string", json!("60s")),
            ParamDef::optional("timeout", "integer", json!(DEFAULT_TIMEOUT_SECS)),
        ],
    )
}

fn handler_query(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move { query(&args, &ctx).await })
}

fn handler_query_range(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move { query_range(&args, &ctx).await })
}

/// Implementation behind `prometheus_query` (public for parity tests).
pub async fn query(args: &Map<String, Value>, ctx: &ToolContext) -> Value {
    let query = match validated_query(args) {
        Ok(query) => query,
        Err(error) => return error,
    };
    let timeout = request_timeout(args);
    let Some(base_url) = base_url(ctx) else {
        return missing_credential_response();
    };
    let url = format!("{}/api/v1/query", base_url.trim_end_matches('/'));
    let headers = auth_headers(&auth(ctx));

    let response = match ctx
        .http
        .get(&url, &[("query", query.clone())], &headers, timeout)
        .await
    {
        Ok(response) => response,
        Err(error) => return transport_error(error),
    };
    if response.status != 200 {
        return json!({
            "error": format!("Prometheus returned status {}", response.status),
            "details": response.body,
        });
    }
    let data = match decode_body(&response.body, "Prometheus query failed") {
        Ok(data) => data,
        Err(error) => return error,
    };
    json!({
        "success": true,
        "query": query,
        "result": result_array(&data),
        "raw": data,
    })
}

/// Implementation behind `prometheus_query_range` (public for parity tests).
pub async fn query_range(args: &Map<String, Value>, ctx: &ToolContext) -> Value {
    let query = match validated_query(args) {
        Ok(query) => query,
        Err(error) => return error,
    };
    let Ok(start) = required_str(args, "start") else {
        return error_object("start and end time are required");
    };
    let Ok(end) = required_str(args, "end") else {
        return error_object("start and end time are required");
    };
    if start.is_empty() || end.is_empty() {
        return error_object("start and end time are required");
    }
    let step = optional_str(args, "step", "60s");
    let timeout = request_timeout(args);
    let Some(base_url) = base_url(ctx) else {
        return missing_credential_response();
    };
    let url = format!("{}/api/v1/query_range", base_url.trim_end_matches('/'));
    let headers = auth_headers(&auth(ctx));
    let params = vec![
        ("query", query.clone()),
        ("start", start.clone()),
        ("end", end.clone()),
        ("step", step.clone()),
    ];

    let response = match ctx.http.get(&url, &params, &headers, timeout).await {
        Ok(response) => response,
        Err(error) => return transport_error(error),
    };
    if response.status != 200 {
        return json!({
            "error": format!("Prometheus returned status {}", response.status),
            "details": response.body,
        });
    }
    let data = match decode_body(&response.body, "Prometheus range query failed") {
        Ok(data) => data,
        Err(error) => return error,
    };
    json!({
        "success": true,
        "query": query,
        "start": start,
        "end": end,
        "step": step,
        "result": result_array(&data),
        "raw": data,
    })
}

/// Every tool in this module, in upstream registration order.
pub fn tools() -> Vec<RegisteredTool> {
    vec![
        RegisteredTool::new(definition(), handler_query),
        RegisteredTool::new(range_definition(), handler_query_range),
    ]
}
