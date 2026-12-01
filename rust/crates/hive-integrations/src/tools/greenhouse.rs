//! Greenhouse Harvest ATS jobs, candidates, applications and offers (9 actions).
//!
//! Trace: TOOL-04. Upstream:
//! `tools/src/aden_tools/tools/greenhouse_tool/greenhouse_tool.py`. Credentials:
//! `tools/src/aden_tools/credentials/greenhouse.py` (`greenhouse_token` ->
//! `GREENHOUSE_API_TOKEN`). Contract: `contracts/integration-tools.json` module
//! `greenhouse_tool`. Python is the parity source.
//!
//! Parity: base `https://harvest.greenhouse.io/v1`, Basic auth built from
//! `base64("<token>:")`. GET maps 401/403/404/429 and other statuses to the
//! upstream texts; POST writes carry `Content-Type` and an empty `On-Behalf-Of`
//! header and accept 200/201. `per_page` is clamped to 1..=500 and optional
//! filters follow upstream truthiness and order.
//!
//! Known differences: invalid JSON bodies return
//! `Greenhouse request failed: invalid JSON response` (R-036). The token is
//! redacted from surfaced transport messages (R-018).

use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Map, Value, json};

use crate::catalog::{
    ParamDef, RegisteredTool, ToolContext, ToolDef, error_object, optional_i64, optional_str,
};
use crate::http::{HttpError, HttpMethod, HttpRequest};
use crate::tools::ToolFuture;

/// Upstream module name.
pub const MODULE: &str = "greenhouse_tool";
/// Upstream API root.
pub const API_BASE: &str = "https://harvest.greenhouse.io/v1";
/// Upstream timeout (`httpx` calls with `timeout=30.0`).
pub const TIMEOUT: Duration = Duration::from_secs(30);
/// Credential-store key registered by `credentials/greenhouse.py`.
pub const CREDENTIAL_NAME: &str = "greenhouse_token";
/// Environment variable backing the API token.
pub const ENV_VAR: &str = "GREENHOUSE_API_TOKEN";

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
        "error": "GREENHOUSE_API_TOKEN not set",
        "help": "Get your API key from Greenhouse: Configure > Dev Center > API Credential Management",
    })
}

/// Upstream `_auth_header`: `Basic base64("<token>:")`.
pub fn auth_header(token: &str) -> String {
    format!("Basic {}", STANDARD.encode(format!("{token}:")))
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

/// Python `value.get(key, default)` without assuming an object.
fn get_or(value: &Value, key: &str, default: Value) -> Value {
    value.get(key).cloned().unwrap_or(default)
}

/// `(value or "")[:limit]`, treating absent/null as empty.
fn text_prefix(value: Option<&Value>, limit: usize) -> Value {
    let text = match value {
        Some(Value::String(text)) => text.clone(),
        Some(value) if !value.is_null() => value.to_string(),
        _ => String::new(),
    };
    json!(truncate(&text, limit))
}

/// `[item.get("name", "") for item in value]`.
fn names(value: Option<&Value>) -> Vec<Value> {
    value
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .map(|item| get_or(item, "name", json!("")))
                .collect()
        })
        .unwrap_or_default()
}

/// `[item.get("value", "") for item in value]`.
fn values(value: Option<&Value>) -> Vec<Value> {
    value
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .map(|item| get_or(item, "value", json!("")))
                .collect()
        })
        .unwrap_or_default()
}

fn parse_json(body: &str) -> Value {
    match serde_json::from_str(body) {
        Ok(value) => value,
        Err(_) => error_object("Greenhouse request failed: invalid JSON response"),
    }
}

fn get_headers(token: &str) -> Vec<(String, String)> {
    vec![("Authorization".to_string(), auth_header(token))]
}

fn post_headers(token: &str) -> Vec<(String, String)> {
    vec![
        ("Authorization".to_string(), auth_header(token)),
        ("Content-Type".to_string(), "application/json".to_string()),
        ("On-Behalf-Of".to_string(), String::new()),
    ]
}

fn transport_error(error: HttpError, token: &str) -> Value {
    match error {
        HttpError::Timeout => error_object("Request to Greenhouse timed out"),
        HttpError::Network(message) | HttpError::Other(message) => {
            let message = message.replace(token, "[REDACTED]");
            error_object(format!("Greenhouse request failed: {message}"))
        }
    }
}

// ---------------------------------------------------------------------------
// Requests and response handling
// ---------------------------------------------------------------------------

fn api_error(status: u16, body: &str) -> Value {
    error_object(format!(
        "Greenhouse API error {status}: {}",
        truncate(body, 500)
    ))
}

fn get_status(status: u16, body: &str) -> Value {
    match status {
        401 => error_object("Unauthorized. Check your Greenhouse API token."),
        403 => error_object("Forbidden. Your API key may lack the required permissions."),
        404 => error_object("Resource not found."),
        429 => error_object("Rate limited. Try again shortly."),
        status if status != 200 => api_error(status, body),
        _ => parse_json(body),
    }
}

fn post_status(status: u16, body: &str) -> Value {
    match status {
        401 => error_object("Unauthorized. Check your Greenhouse API token."),
        403 => error_object("Forbidden. Your API key may lack the required permissions."),
        status if status != 200 && status != 201 => api_error(status, body),
        _ => parse_json(body),
    }
}

async fn get(ctx: &ToolContext, token: &str, path: &str, query: Vec<(String, String)>) -> Value {
    let request = HttpRequest {
        method: HttpMethod::Get,
        url: format!("{API_BASE}{path}"),
        query,
        headers: get_headers(token),
        body: None,
        timeout: TIMEOUT,
        follow_redirects: false,
    };
    match ctx.http.send(request).await {
        Ok(response) => get_status(response.status, &response.body),
        Err(error) => transport_error(error, token),
    }
}

async fn post(ctx: &ToolContext, token: &str, path: &str, body: Value) -> Value {
    let request = HttpRequest {
        method: HttpMethod::Post,
        url: format!("{API_BASE}{path}"),
        query: Vec::new(),
        headers: post_headers(token),
        body: Some(body.to_string()),
        timeout: TIMEOUT,
        follow_redirects: false,
    };
    match ctx.http.send(request).await {
        Ok(response) => post_status(response.status, &response.body),
        Err(error) => transport_error(error, token),
    }
}

fn has_error(data: &Value) -> bool {
    data.is_object() && data.get("error").is_some()
}

/// Shared paging parameters (`per_page` clamped, `page >= 1`).
fn page_query(args: &Map<String, Value>) -> Vec<(String, String)> {
    vec![
        (
            "per_page".to_string(),
            clamp(optional_i64(args, "per_page", 50), 1, 500).to_string(),
        ),
        (
            "page".to_string(),
            optional_i64(args, "page", 1).max(1).to_string(),
        ),
    ]
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

fn handler_list_jobs(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let status = optional_str(&args, "status", "");
        let mut query = page_query(&args);
        if !status.is_empty() {
            query.push(("status".to_string(), status));
        }
        let data = get(&ctx, &token, "/jobs", query).await;
        if has_error(&data) {
            return data;
        }
        let jobs: Vec<Value> = data
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .map(|job| {
                        json!({
                            "id": get_or(job, "id", Value::Null),
                            "name": get_or(job, "name", json!("")),
                            "status": get_or(job, "status", json!("")),
                            "departments": names(job.get("departments")),
                            "offices": names(job.get("offices")),
                            "created_at": get_or(job, "created_at", json!("")),
                            "updated_at": get_or(job, "updated_at", json!("")),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        json!({"jobs": jobs, "count": jobs.len()})
    })
}

fn handler_get_job(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let job_id = optional_i64(&args, "job_id", 0);
        if job_id == 0 {
            return error_object("job_id is required");
        }
        let data = get(&ctx, &token, &format!("/jobs/{job_id}"), Vec::new()).await;
        if has_error(&data) {
            return data;
        }
        if !data.is_object() {
            return error_object("Unexpected response format");
        }
        let openings: Vec<Value> = data
            .get("openings")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .map(|opening| {
                        json!({
                            "id": get_or(opening, "id", Value::Null),
                            "status": get_or(opening, "status", json!("")),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        json!({
            "id": get_or(&data, "id", Value::Null),
            "name": get_or(&data, "name", json!("")),
            "status": get_or(&data, "status", json!("")),
            "confidential": get_or(&data, "confidential", json!(false)),
            "departments": names(data.get("departments")),
            "offices": names(data.get("offices")),
            "openings": openings,
            "created_at": get_or(&data, "created_at", json!("")),
            "updated_at": get_or(&data, "updated_at", json!("")),
            "notes": text_prefix(data.get("notes"), 500),
        })
    })
}

fn handler_list_candidates(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let job_id = optional_i64(&args, "job_id", 0);
        let email = optional_str(&args, "email", "");
        let mut query = page_query(&args);
        if job_id != 0 {
            query.push(("job_id".to_string(), job_id.to_string()));
        }
        if !email.is_empty() {
            query.push(("email".to_string(), email));
        }
        let data = get(&ctx, &token, "/candidates", query).await;
        if has_error(&data) {
            return data;
        }
        let candidates: Vec<Value> = data
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .map(|candidate| {
                        json!({
                            "id": get_or(candidate, "id", Value::Null),
                            "first_name": get_or(candidate, "first_name", json!("")),
                            "last_name": get_or(candidate, "last_name", json!("")),
                            "company": get_or(candidate, "company", json!("")),
                            "title": get_or(candidate, "title", json!("")),
                            "tags": get_or(candidate, "tags", json!([])),
                            "application_ids": get_or(candidate, "application_ids", json!([])),
                            "created_at": get_or(candidate, "created_at", json!("")),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        json!({"candidates": candidates, "count": candidates.len()})
    })
}

fn handler_get_candidate(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let candidate_id = optional_i64(&args, "candidate_id", 0);
        if candidate_id == 0 {
            return error_object("candidate_id is required");
        }
        let data = get(
            &ctx,
            &token,
            &format!("/candidates/{candidate_id}"),
            Vec::new(),
        )
        .await;
        if has_error(&data) {
            return data;
        }
        if !data.is_object() {
            return error_object("Unexpected response format");
        }
        json!({
            "id": get_or(&data, "id", Value::Null),
            "first_name": get_or(&data, "first_name", json!("")),
            "last_name": get_or(&data, "last_name", json!("")),
            "company": get_or(&data, "company", json!("")),
            "title": get_or(&data, "title", json!("")),
            "emails": values(data.get("email_addresses")),
            "phones": values(data.get("phone_numbers")),
            "tags": get_or(&data, "tags", json!([])),
            "application_ids": get_or(&data, "application_ids", json!([])),
            "created_at": get_or(&data, "created_at", json!("")),
            "updated_at": get_or(&data, "updated_at", json!("")),
        })
    })
}

fn handler_list_applications(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let job_id = optional_i64(&args, "job_id", 0);
        let status = optional_str(&args, "status", "");
        let mut query = page_query(&args);
        if job_id != 0 {
            query.push(("job_id".to_string(), job_id.to_string()));
        }
        if !status.is_empty() {
            query.push(("status".to_string(), status));
        }
        let data = get(&ctx, &token, "/applications", query).await;
        if has_error(&data) {
            return data;
        }
        let applications: Vec<Value> = data
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .map(|application| {
                        let stage = application
                            .get("current_stage")
                            .filter(|value| value.is_object())
                            .cloned()
                            .unwrap_or_else(|| json!({}));
                        json!({
                            "id": get_or(application, "id", Value::Null),
                            "candidate_id": get_or(application, "candidate_id", Value::Null),
                            "status": get_or(application, "status", json!("")),
                            "current_stage": get_or(&stage, "name", json!("")),
                            "jobs": names(application.get("jobs")),
                            "applied_at": get_or(application, "applied_at", json!("")),
                            "last_activity_at": get_or(application, "last_activity_at", json!("")),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        json!({"applications": applications, "count": applications.len()})
    })
}

fn handler_get_application(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let application_id = optional_i64(&args, "application_id", 0);
        if application_id == 0 {
            return error_object("application_id is required");
        }
        let data = get(
            &ctx,
            &token,
            &format!("/applications/{application_id}"),
            Vec::new(),
        )
        .await;
        if has_error(&data) {
            return data;
        }
        if !data.is_object() {
            return error_object("Unexpected response format");
        }
        let stage = data
            .get("current_stage")
            .filter(|value| value.is_object())
            .cloned()
            .unwrap_or_else(|| json!({}));
        let source = data
            .get("source")
            .filter(|value| value.is_object())
            .cloned()
            .unwrap_or_else(|| json!({}));
        let answers: Vec<Value> = data
            .get("answers")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .map(|answer| {
                        json!({
                            "question": get_or(answer, "question", json!("")),
                            "answer": get_or(answer, "answer", json!("")),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        json!({
            "id": get_or(&data, "id", Value::Null),
            "candidate_id": get_or(&data, "candidate_id", Value::Null),
            "status": get_or(&data, "status", json!("")),
            "current_stage": get_or(&stage, "name", json!("")),
            "source": get_or(&source, "public_name", json!("")),
            "jobs": names(data.get("jobs")),
            "answers": answers,
            "applied_at": get_or(&data, "applied_at", json!("")),
            "rejected_at": get_or(&data, "rejected_at", Value::Null),
            "last_activity_at": get_or(&data, "last_activity_at", json!("")),
        })
    })
}

fn handler_list_offers(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let application_id = optional_i64(&args, "application_id", 0);
        let query = page_query(&args);
        let path = if application_id != 0 {
            format!("/applications/{application_id}/offers")
        } else {
            "/offers".to_string()
        };
        let data = get(&ctx, &token, &path, query).await;
        if has_error(&data) {
            return data;
        }
        let offers: Vec<Value> = data
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .map(|offer| {
                        json!({
                            "id": get_or(offer, "id", Value::Null),
                            "application_id": get_or(offer, "application_id", Value::Null),
                            "version": get_or(offer, "version", Value::Null),
                            "status": get_or(offer, "status", json!("")),
                            "starts_at": get_or(offer, "starts_at", json!("")),
                            "created_at": get_or(offer, "created_at", json!("")),
                            "updated_at": get_or(offer, "updated_at", json!("")),
                            "sent_at": get_or(offer, "sent_at", Value::Null),
                            "resolved_at": get_or(offer, "resolved_at", Value::Null),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        json!({"offers": offers, "count": offers.len()})
    })
}

fn handler_add_candidate_note(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let candidate_id = optional_i64(&args, "candidate_id", 0);
        let body_text = optional_str(&args, "body", "");
        if candidate_id == 0 || body_text.is_empty() {
            return error_object("candidate_id and body are required");
        }
        let visibility = optional_str(&args, "visibility", "public");
        let payload = json!({"body": body_text, "visibility": visibility});
        let data = post(
            &ctx,
            &token,
            &format!("/candidates/{candidate_id}/activity_feed/notes"),
            payload,
        )
        .await;
        if has_error(&data) {
            return data;
        }
        json!({
            "id": get_or(&data, "id", Value::Null),
            "body": get_or(&data, "body", json!("")),
            "visibility": get_or(&data, "visibility", json!("")),
            "created_at": get_or(&data, "created_at", json!("")),
            "status": "created",
        })
    })
}

fn handler_list_scorecards(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let application_id = optional_i64(&args, "application_id", 0);
        if application_id == 0 {
            return error_object("application_id is required");
        }
        let query = page_query(&args);
        let data = get(
            &ctx,
            &token,
            &format!("/applications/{application_id}/scorecards"),
            query,
        )
        .await;
        if has_error(&data) {
            return data;
        }
        let scorecards: Vec<Value> = data
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .map(|scorecard| {
                        let interviewer = scorecard
                            .get("interviewer")
                            .filter(|value| value.is_object())
                            .cloned()
                            .unwrap_or_else(|| json!({}));
                        let interview = scorecard
                            .get("interview")
                            .filter(|value| value.is_object())
                            .cloned()
                            .unwrap_or_else(|| json!({}));
                        json!({
                            "id": get_or(scorecard, "id", Value::Null),
                            "interviewer_name": get_or(&interviewer, "name", json!("")),
                            "interviewer_id": get_or(&interviewer, "id", Value::Null),
                            "overall_recommendation": get_or(
                                scorecard,
                                "overall_recommendation",
                                json!(""),
                            ),
                            "submitted_at": get_or(scorecard, "submitted_at", json!("")),
                            "interview": get_or(&interview, "name", json!("")),
                            "created_at": get_or(scorecard, "created_at", json!("")),
                            "updated_at": get_or(scorecard, "updated_at", json!("")),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        json!({"scorecards": scorecards, "count": scorecards.len()})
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
                "greenhouse_list_jobs",
                "List jobs in Greenhouse.",
                vec![
                    ParamDef::optional("status", "string", json!("")),
                    ParamDef::optional("per_page", "integer", json!(50)),
                    ParamDef::optional("page", "integer", json!(1)),
                ],
            ),
            handler_list_jobs,
        ),
        RegisteredTool::new(
            definition(
                "greenhouse_get_job",
                "Get details about a specific job.",
                vec![ParamDef::required("job_id", "integer")],
            ),
            handler_get_job,
        ),
        RegisteredTool::new(
            definition(
                "greenhouse_list_candidates",
                "List candidates in Greenhouse.",
                vec![
                    ParamDef::optional("job_id", "integer", json!(0)),
                    ParamDef::optional("email", "string", json!("")),
                    ParamDef::optional("per_page", "integer", json!(50)),
                    ParamDef::optional("page", "integer", json!(1)),
                ],
            ),
            handler_list_candidates,
        ),
        RegisteredTool::new(
            definition(
                "greenhouse_get_candidate",
                "Get details about a specific candidate.",
                vec![ParamDef::required("candidate_id", "integer")],
            ),
            handler_get_candidate,
        ),
        RegisteredTool::new(
            definition(
                "greenhouse_list_applications",
                "List applications in Greenhouse.",
                vec![
                    ParamDef::optional("job_id", "integer", json!(0)),
                    ParamDef::optional("status", "string", json!("")),
                    ParamDef::optional("per_page", "integer", json!(50)),
                    ParamDef::optional("page", "integer", json!(1)),
                ],
            ),
            handler_list_applications,
        ),
        RegisteredTool::new(
            definition(
                "greenhouse_get_application",
                "Get details about a specific application.",
                vec![ParamDef::required("application_id", "integer")],
            ),
            handler_get_application,
        ),
        RegisteredTool::new(
            definition(
                "greenhouse_list_offers",
                "List offers in Greenhouse.",
                vec![
                    ParamDef::optional("application_id", "integer", json!(0)),
                    ParamDef::optional("per_page", "integer", json!(50)),
                    ParamDef::optional("page", "integer", json!(1)),
                ],
            ),
            handler_list_offers,
        ),
        RegisteredTool::new(
            definition(
                "greenhouse_add_candidate_note",
                "Add a note to a candidate in Greenhouse.",
                vec![
                    ParamDef::required("candidate_id", "integer"),
                    ParamDef::required("body", "string"),
                    ParamDef::optional("visibility", "string", json!("public")),
                ],
            ),
            handler_add_candidate_note,
        ),
        RegisteredTool::new(
            definition(
                "greenhouse_list_scorecards",
                "List scorecards for a specific application.",
                vec![
                    ParamDef::required("application_id", "integer"),
                    ParamDef::optional("per_page", "integer", json!(50)),
                    ParamDef::optional("page", "integer", json!(1)),
                ],
            ),
            handler_list_scorecards,
        ),
    ]
}
