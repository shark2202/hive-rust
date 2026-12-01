//! GitLab projects, issues and merge requests over REST API v4 (9 actions).
//!
//! Trace: TOOL-04. Upstream:
//! `tools/src/aden_tools/tools/gitlab_tool/gitlab_tool.py`. Credentials:
//! `tools/src/aden_tools/credentials/gitlab.py` (`gitlab_token` ->
//! `GITLAB_TOKEN`, optional `gitlab_url` -> `GITLAB_URL`). Contract:
//! `contracts/integration-tools.json` module `gitlab_tool`. Python is the
//! parity source.
//!
//! Parity: API root defaults to `https://gitlab.com` (`GITLAB_URL` overrides
//! it) and paths are prefixed with `/api/v4`. Requests carry `PRIVATE-TOKEN`
//! (plus `Content-Type` on writes), query insertion order matches upstream, and
//! the 401/403/404/429 texts plus the `GitLab API error <status>: <body[:500]>`
//! fallback are preserved. Writes accept 200/201.
//!
//! Known differences: invalid JSON bodies return
//! `GitLab request failed: invalid JSON response` (R-036). The token is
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
pub const MODULE: &str = "gitlab_tool";
/// Default API root when `GITLAB_URL` is unset.
pub const DEFAULT_URL: &str = "https://gitlab.com";
/// Upstream timeout (`httpx` calls with `timeout=30.0`).
pub const TIMEOUT: Duration = Duration::from_secs(30);
/// Credential-store key registered by `credentials/gitlab.py`.
pub const TOKEN_CREDENTIAL: &str = "gitlab_token";
/// Credential-store key for the optional instance URL.
pub const URL_CREDENTIAL: &str = "gitlab_url";
/// Environment variable backing the personal access token.
pub const TOKEN_ENV_VAR: &str = "GITLAB_TOKEN";
/// Environment variable holding the optional instance URL.
pub const URL_ENV_VAR: &str = "GITLAB_URL";

/// Upstream `_get_credentials`: `(base_url, token)`.
fn credentials(ctx: &ToolContext) -> (String, Option<String>) {
    let url = match ctx.credentials.get(URL_CREDENTIAL) {
        Some(value) if !value.is_empty() => value,
        Some(_) => DEFAULT_URL.to_string(),
        None => std::env::var(URL_ENV_VAR)
            .ok()
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| DEFAULT_URL.to_string()),
    };
    let token = match ctx.credentials.get(TOKEN_CREDENTIAL) {
        Some(value) => (!value.is_empty()).then_some(value),
        None => std::env::var(TOKEN_ENV_VAR)
            .ok()
            .filter(|value| !value.is_empty()),
    };
    (url, token)
}

fn auth_error() -> Value {
    json!({
        "error": "GITLAB_TOKEN not set",
        "help": "Create a personal access token at https://gitlab.com/-/user_settings/personal_access_tokens",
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

/// `[item.get("username", "") for item in value]`.
fn usernames(value: Option<&Value>) -> Vec<Value> {
    value
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .map(|item| get_or(item, "username", json!("")))
                .collect()
        })
        .unwrap_or_default()
}

/// `int(x.strip())` for every non-empty comma-separated token.
fn parse_ids(raw: &str) -> Result<Vec<i64>, Value> {
    let mut ids = Vec::new();
    for part in raw.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        match part.parse::<i64>() {
            Ok(id) => ids.push(id),
            Err(_) => {
                return Err(error_object(format!(
                    "GitLab request failed: invalid assignee id '{part}'"
                )));
            }
        }
    }
    Ok(ids)
}

fn parse_json(body: &str) -> Value {
    match serde_json::from_str(body) {
        Ok(value) => value,
        Err(_) => error_object("GitLab request failed: invalid JSON response"),
    }
}

fn transport_error(error: HttpError, token: &str) -> Value {
    match error {
        HttpError::Timeout => error_object("Request to GitLab timed out"),
        HttpError::Network(message) | HttpError::Other(message) => {
            let message = message.replace(token, "[REDACTED]");
            error_object(format!("GitLab request failed: {message}"))
        }
    }
}

// ---------------------------------------------------------------------------
// Requests and response handling
// ---------------------------------------------------------------------------

fn api_error(status: u16, body: &str) -> Value {
    error_object(format!(
        "GitLab API error {status}: {}",
        truncate(body, 500)
    ))
}

fn get_status(status: u16, body: &str) -> Value {
    match status {
        401 => error_object("Unauthorized. Check your GitLab token."),
        403 => error_object("Forbidden. Insufficient permissions."),
        404 => error_object("Not found."),
        429 => error_object("Rate limited. Try again shortly."),
        status if status != 200 && status != 201 => api_error(status, body),
        _ => parse_json(body),
    }
}

fn post_status(status: u16, body: &str) -> Value {
    match status {
        401 => error_object("Unauthorized. Check your GitLab token."),
        403 => error_object("Forbidden. Insufficient permissions."),
        status if status != 200 && status != 201 => api_error(status, body),
        _ => parse_json(body),
    }
}

fn put_status(status: u16, body: &str) -> Value {
    match status {
        401 => error_object("Unauthorized. Check your GitLab token."),
        403 => error_object("Forbidden. Insufficient permissions."),
        404 => error_object("Not found."),
        status if status != 200 && status != 201 => api_error(status, body),
        _ => parse_json(body),
    }
}

fn get_headers(token: &str) -> Vec<(String, String)> {
    vec![("PRIVATE-TOKEN".to_string(), token.to_string())]
}

fn write_headers(token: &str) -> Vec<(String, String)> {
    vec![
        ("PRIVATE-TOKEN".to_string(), token.to_string()),
        ("Content-Type".to_string(), "application/json".to_string()),
    ]
}

async fn get(
    ctx: &ToolContext,
    base_url: &str,
    token: &str,
    path: &str,
    query: Vec<(String, String)>,
) -> Value {
    let request = HttpRequest {
        method: HttpMethod::Get,
        url: format!("{base_url}/api/v4{path}"),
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

async fn write(
    ctx: &ToolContext,
    base_url: &str,
    token: &str,
    method: HttpMethod,
    path: &str,
    body: Value,
) -> Value {
    let request = HttpRequest {
        method,
        url: format!("{base_url}/api/v4{path}"),
        query: Vec::new(),
        headers: write_headers(token),
        body: Some(body.to_string()),
        timeout: TIMEOUT,
        follow_redirects: false,
    };
    match ctx.http.send(request).await {
        Ok(response) => match method {
            HttpMethod::Put => put_status(response.status, &response.body),
            _ => post_status(response.status, &response.body),
        },
        Err(error) => transport_error(error, token),
    }
}

/// `if isinstance(data, dict) and "error" in data: return data`.
fn has_error(data: &Value) -> bool {
    data.is_object() && data.get("error").is_some()
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

fn handler_list_projects(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let (base_url, token) = credentials(&ctx);
        let Some(token) = token else {
            return auth_error();
        };
        let search = optional_str(&args, "search", "");
        let owned = optional_bool(&args, "owned", false);
        let membership = optional_bool(&args, "membership", true);
        let per_page = clamp(optional_i64(&args, "per_page", 20), 1, 100);
        let page = optional_i64(&args, "page", 1).max(1);

        let mut query = vec![
            ("per_page".to_string(), per_page.to_string()),
            ("page".to_string(), page.to_string()),
            (
                "membership".to_string(),
                if membership { "true" } else { "false" }.to_string(),
            ),
        ];
        if !search.is_empty() {
            query.push(("search".to_string(), search));
        }
        if owned {
            query.push(("owned".to_string(), "true".to_string()));
        }

        let data = get(&ctx, &base_url, &token, "/projects", query).await;
        if has_error(&data) {
            return data;
        }
        let projects: Vec<Value> = data
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .map(|project| {
                        json!({
                            "id": get_or(project, "id", Value::Null),
                            "name": get_or(project, "name", json!("")),
                            "path_with_namespace": get_or(project, "path_with_namespace", json!("")),
                            "description": text_prefix(project.get("description"), 200),
                            "visibility": get_or(project, "visibility", json!("")),
                            "default_branch": get_or(project, "default_branch", json!("")),
                            "web_url": get_or(project, "web_url", json!("")),
                            "star_count": get_or(project, "star_count", json!(0)),
                            "last_activity_at": get_or(project, "last_activity_at", json!("")),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        json!({"projects": projects, "count": projects.len()})
    })
}

fn handler_get_project(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let (base_url, token) = credentials(&ctx);
        let Some(token) = token else {
            return auth_error();
        };
        let project_id = optional_str(&args, "project_id", "");
        if project_id.is_empty() {
            return error_object("project_id is required");
        }
        let query = vec![("statistics".to_string(), "true".to_string())];
        let data = get(
            &ctx,
            &base_url,
            &token,
            &format!("/projects/{project_id}"),
            query,
        )
        .await;
        if has_error(&data) {
            return data;
        }
        if !data.is_object() {
            return error_object("Unexpected response format");
        }
        let stats = data.get("statistics").cloned().unwrap_or_else(|| json!({}));
        json!({
            "id": get_or(&data, "id", Value::Null),
            "name": get_or(&data, "name", json!("")),
            "path_with_namespace": get_or(&data, "path_with_namespace", json!("")),
            "description": text_prefix(data.get("description"), 500),
            "visibility": get_or(&data, "visibility", json!("")),
            "default_branch": get_or(&data, "default_branch", json!("")),
            "web_url": get_or(&data, "web_url", json!("")),
            "star_count": get_or(&data, "star_count", json!(0)),
            "forks_count": get_or(&data, "forks_count", json!(0)),
            "open_issues_count": get_or(&data, "open_issues_count", json!(0)),
            "commit_count": get_or(&stats, "commit_count", json!(0)),
            "created_at": get_or(&data, "created_at", json!("")),
            "last_activity_at": get_or(&data, "last_activity_at", json!("")),
        })
    })
}

fn handler_list_issues(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let (base_url, token) = credentials(&ctx);
        let Some(token) = token else {
            return auth_error();
        };
        let project_id = optional_str(&args, "project_id", "");
        if project_id.is_empty() {
            return error_object("project_id is required");
        }
        let state = optional_str(&args, "state", "opened");
        let labels = optional_str(&args, "labels", "");
        let search = optional_str(&args, "search", "");
        let per_page = clamp(optional_i64(&args, "per_page", 20), 1, 100);
        let page = optional_i64(&args, "page", 1).max(1);

        let mut query = vec![
            ("state".to_string(), state),
            ("per_page".to_string(), per_page.to_string()),
            ("page".to_string(), page.to_string()),
        ];
        if !labels.is_empty() {
            query.push(("labels".to_string(), labels));
        }
        if !search.is_empty() {
            query.push(("search".to_string(), search));
        }

        let data = get(
            &ctx,
            &base_url,
            &token,
            &format!("/projects/{project_id}/issues"),
            query,
        )
        .await;
        if has_error(&data) {
            return data;
        }
        let issues: Vec<Value> = data
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .map(|issue| {
                        json!({
                            "iid": get_or(issue, "iid", Value::Null),
                            "title": get_or(issue, "title", json!("")),
                            "state": get_or(issue, "state", json!("")),
                            "labels": get_or(issue, "labels", json!([])),
                            "assignees": usernames(issue.get("assignees")),
                            "author": get_or(
                                issue.get("author").unwrap_or(&Value::Null),
                                "username",
                                json!(""),
                            ),
                            "created_at": get_or(issue, "created_at", json!("")),
                            "updated_at": get_or(issue, "updated_at", json!("")),
                            "web_url": get_or(issue, "web_url", json!("")),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        json!({"issues": issues, "count": issues.len()})
    })
}

fn handler_get_issue(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let (base_url, token) = credentials(&ctx);
        let Some(token) = token else {
            return auth_error();
        };
        let project_id = optional_str(&args, "project_id", "");
        let issue_iid = optional_i64(&args, "issue_iid", 0);
        if project_id.is_empty() || issue_iid == 0 {
            return error_object("project_id and issue_iid are required");
        }
        let data = get(
            &ctx,
            &base_url,
            &token,
            &format!("/projects/{project_id}/issues/{issue_iid}"),
            Vec::new(),
        )
        .await;
        if has_error(&data) {
            return data;
        }
        if !data.is_object() {
            return error_object("Unexpected response format");
        }
        let milestone = data.get("milestone").cloned().unwrap_or_else(|| json!({}));
        json!({
            "iid": get_or(&data, "iid", Value::Null),
            "title": get_or(&data, "title", json!("")),
            "description": text_prefix(data.get("description"), 1000),
            "state": get_or(&data, "state", json!("")),
            "labels": get_or(&data, "labels", json!([])),
            "assignees": usernames(data.get("assignees")),
            "author": get_or(
                data.get("author").unwrap_or(&Value::Null),
                "username",
                json!(""),
            ),
            "milestone": get_or(&milestone, "title", json!("")),
            "due_date": get_or(&data, "due_date", Value::Null),
            "web_url": get_or(&data, "web_url", json!("")),
            "created_at": get_or(&data, "created_at", json!("")),
            "updated_at": get_or(&data, "updated_at", json!("")),
            "closed_at": get_or(&data, "closed_at", Value::Null),
        })
    })
}

fn handler_create_issue(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let (base_url, token) = credentials(&ctx);
        let Some(token) = token else {
            return auth_error();
        };
        let project_id = optional_str(&args, "project_id", "");
        let title = optional_str(&args, "title", "");
        if project_id.is_empty() || title.is_empty() {
            return error_object("project_id and title are required");
        }
        let description = optional_str(&args, "description", "");
        let labels = optional_str(&args, "labels", "");
        let assignee_ids = optional_str(&args, "assignee_ids", "");

        let mut body = Map::new();
        body.insert("title".to_string(), json!(title));
        if !description.is_empty() {
            body.insert("description".to_string(), json!(description));
        }
        if !labels.is_empty() {
            body.insert("labels".to_string(), json!(labels));
        }
        if !assignee_ids.is_empty() {
            match parse_ids(&assignee_ids) {
                Ok(ids) => {
                    body.insert("assignee_ids".to_string(), json!(ids));
                }
                Err(error) => return error,
            }
        }

        let data = write(
            &ctx,
            &base_url,
            &token,
            HttpMethod::Post,
            &format!("/projects/{project_id}/issues"),
            Value::Object(body),
        )
        .await;
        if has_error(&data) {
            return data;
        }
        if !data.is_object() {
            return error_object("Unexpected response format");
        }
        json!({
            "iid": get_or(&data, "iid", Value::Null),
            "title": get_or(&data, "title", json!("")),
            "web_url": get_or(&data, "web_url", json!("")),
            "status": "created",
        })
    })
}

fn handler_list_merge_requests(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let (base_url, token) = credentials(&ctx);
        let Some(token) = token else {
            return auth_error();
        };
        let project_id = optional_str(&args, "project_id", "");
        if project_id.is_empty() {
            return error_object("project_id is required");
        }
        let state = optional_str(&args, "state", "opened");
        let per_page = clamp(optional_i64(&args, "per_page", 20), 1, 100);
        let page = optional_i64(&args, "page", 1).max(1);
        let query = vec![
            ("state".to_string(), state),
            ("per_page".to_string(), per_page.to_string()),
            ("page".to_string(), page.to_string()),
        ];
        let data = get(
            &ctx,
            &base_url,
            &token,
            &format!("/projects/{project_id}/merge_requests"),
            query,
        )
        .await;
        if has_error(&data) {
            return data;
        }
        let merge_requests: Vec<Value> = data
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .map(|merge_request| {
                        json!({
                            "iid": get_or(merge_request, "iid", Value::Null),
                            "title": get_or(merge_request, "title", json!("")),
                            "state": get_or(merge_request, "state", json!("")),
                            "source_branch": get_or(merge_request, "source_branch", json!("")),
                            "target_branch": get_or(merge_request, "target_branch", json!("")),
                            "author": get_or(
                                merge_request.get("author").unwrap_or(&Value::Null),
                                "username",
                                json!(""),
                            ),
                            "web_url": get_or(merge_request, "web_url", json!("")),
                            "created_at": get_or(merge_request, "created_at", json!("")),
                            "updated_at": get_or(merge_request, "updated_at", json!("")),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        json!({"merge_requests": merge_requests, "count": merge_requests.len()})
    })
}

fn handler_update_issue(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let (base_url, token) = credentials(&ctx);
        let Some(token) = token else {
            return auth_error();
        };
        let project_id = optional_str(&args, "project_id", "");
        let issue_iid = optional_i64(&args, "issue_iid", 0);
        if project_id.is_empty() || issue_iid == 0 {
            return error_object("project_id and issue_iid are required");
        }
        let title = optional_str(&args, "title", "");
        let description = optional_str(&args, "description", "");
        let state_event = optional_str(&args, "state_event", "");
        let labels = optional_str(&args, "labels", "");
        let assignee_ids = optional_str(&args, "assignee_ids", "");

        let mut body = Map::new();
        if !title.is_empty() {
            body.insert("title".to_string(), json!(title));
        }
        if !description.is_empty() {
            body.insert("description".to_string(), json!(description));
        }
        if !state_event.is_empty() {
            body.insert("state_event".to_string(), json!(state_event));
        }
        if !labels.is_empty() {
            body.insert("labels".to_string(), json!(labels));
        }
        if !assignee_ids.is_empty() {
            match parse_ids(&assignee_ids) {
                Ok(ids) => {
                    body.insert("assignee_ids".to_string(), json!(ids));
                }
                Err(error) => return error,
            }
        }
        if body.is_empty() {
            return error_object("At least one field to update is required");
        }

        let data = write(
            &ctx,
            &base_url,
            &token,
            HttpMethod::Put,
            &format!("/projects/{project_id}/issues/{issue_iid}"),
            Value::Object(body),
        )
        .await;
        if has_error(&data) {
            return data;
        }
        if !data.is_object() {
            return error_object("Unexpected response format");
        }
        json!({
            "iid": get_or(&data, "iid", Value::Null),
            "title": get_or(&data, "title", json!("")),
            "state": get_or(&data, "state", json!("")),
            "web_url": get_or(&data, "web_url", json!("")),
            "status": "updated",
        })
    })
}

fn handler_get_merge_request(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let (base_url, token) = credentials(&ctx);
        let Some(token) = token else {
            return auth_error();
        };
        let project_id = optional_str(&args, "project_id", "");
        let merge_request_iid = optional_i64(&args, "merge_request_iid", 0);
        if project_id.is_empty() || merge_request_iid == 0 {
            return error_object("project_id and merge_request_iid are required");
        }
        let data = get(
            &ctx,
            &base_url,
            &token,
            &format!("/projects/{project_id}/merge_requests/{merge_request_iid}"),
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
            "iid": get_or(&data, "iid", Value::Null),
            "title": get_or(&data, "title", json!("")),
            "description": text_prefix(data.get("description"), 1000),
            "state": get_or(&data, "state", json!("")),
            "source_branch": get_or(&data, "source_branch", json!("")),
            "target_branch": get_or(&data, "target_branch", json!("")),
            "author": get_or(
                data.get("author").unwrap_or(&Value::Null),
                "username",
                json!(""),
            ),
            "reviewers": usernames(data.get("reviewers")),
            "merge_status": get_or(&data, "merge_status", json!("")),
            "has_conflicts": get_or(&data, "has_conflicts", json!(false)),
            "changes_count": get_or(&data, "changes_count", Value::Null),
            "web_url": get_or(&data, "web_url", json!("")),
            "created_at": get_or(&data, "created_at", json!("")),
            "updated_at": get_or(&data, "updated_at", json!("")),
            "merged_at": get_or(&data, "merged_at", Value::Null),
        })
    })
}

fn handler_create_merge_request_note(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let (base_url, token) = credentials(&ctx);
        let Some(token) = token else {
            return auth_error();
        };
        let project_id = optional_str(&args, "project_id", "");
        let merge_request_iid = optional_i64(&args, "merge_request_iid", 0);
        let body_text = optional_str(&args, "body", "");
        if project_id.is_empty() || merge_request_iid == 0 || body_text.is_empty() {
            return error_object("project_id, merge_request_iid, and body are required");
        }
        let data = write(
            &ctx,
            &base_url,
            &token,
            HttpMethod::Post,
            &format!("/projects/{project_id}/merge_requests/{merge_request_iid}/notes"),
            json!({"body": body_text}),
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
            "body": text_prefix(data.get("body"), 500),
            "author": get_or(
                data.get("author").unwrap_or(&Value::Null),
                "username",
                json!(""),
            ),
            "created_at": get_or(&data, "created_at", json!("")),
            "status": "created",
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
                "gitlab_list_projects",
                "List GitLab projects.",
                vec![
                    ParamDef::optional("search", "string", json!("")),
                    ParamDef::optional("owned", "boolean", json!(false)),
                    ParamDef::optional("membership", "boolean", json!(true)),
                    ParamDef::optional("per_page", "integer", json!(20)),
                    ParamDef::optional("page", "integer", json!(1)),
                ],
            ),
            handler_list_projects,
        ),
        RegisteredTool::new(
            definition(
                "gitlab_get_project",
                "Get details about a GitLab project.",
                vec![ParamDef::required("project_id", "string")],
            ),
            handler_get_project,
        ),
        RegisteredTool::new(
            definition(
                "gitlab_list_issues",
                "List issues in a GitLab project.",
                vec![
                    ParamDef::required("project_id", "string"),
                    ParamDef::optional("state", "string", json!("opened")),
                    ParamDef::optional("labels", "string", json!("")),
                    ParamDef::optional("search", "string", json!("")),
                    ParamDef::optional("per_page", "integer", json!(20)),
                    ParamDef::optional("page", "integer", json!(1)),
                ],
            ),
            handler_list_issues,
        ),
        RegisteredTool::new(
            definition(
                "gitlab_get_issue",
                "Get details about a specific issue.",
                vec![
                    ParamDef::required("project_id", "string"),
                    ParamDef::required("issue_iid", "integer"),
                ],
            ),
            handler_get_issue,
        ),
        RegisteredTool::new(
            definition(
                "gitlab_create_issue",
                "Create a new issue in a GitLab project.",
                vec![
                    ParamDef::required("project_id", "string"),
                    ParamDef::required("title", "string"),
                    ParamDef::optional("description", "string", json!("")),
                    ParamDef::optional("labels", "string", json!("")),
                    ParamDef::optional("assignee_ids", "string", json!("")),
                ],
            ),
            handler_create_issue,
        ),
        RegisteredTool::new(
            definition(
                "gitlab_list_merge_requests",
                "List merge requests in a GitLab project.",
                vec![
                    ParamDef::required("project_id", "string"),
                    ParamDef::optional("state", "string", json!("opened")),
                    ParamDef::optional("per_page", "integer", json!(20)),
                    ParamDef::optional("page", "integer", json!(1)),
                ],
            ),
            handler_list_merge_requests,
        ),
        RegisteredTool::new(
            definition(
                "gitlab_update_issue",
                "Update an existing GitLab issue.",
                vec![
                    ParamDef::required("project_id", "string"),
                    ParamDef::required("issue_iid", "integer"),
                    ParamDef::optional("title", "string", json!("")),
                    ParamDef::optional("description", "string", json!("")),
                    ParamDef::optional("state_event", "string", json!("")),
                    ParamDef::optional("labels", "string", json!("")),
                    ParamDef::optional("assignee_ids", "string", json!("")),
                ],
            ),
            handler_update_issue,
        ),
        RegisteredTool::new(
            definition(
                "gitlab_get_merge_request",
                "Get details about a specific merge request.",
                vec![
                    ParamDef::required("project_id", "string"),
                    ParamDef::required("merge_request_iid", "integer"),
                ],
            ),
            handler_get_merge_request,
        ),
        RegisteredTool::new(
            definition(
                "gitlab_create_merge_request_note",
                "Add a comment (note) to a GitLab merge request.",
                vec![
                    ParamDef::required("project_id", "string"),
                    ParamDef::required("merge_request_iid", "integer"),
                    ParamDef::required("body", "string"),
                ],
            ),
            handler_create_merge_request_note,
        ),
    ]
}
