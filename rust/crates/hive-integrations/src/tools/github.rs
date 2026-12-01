//! GitHub REST v3 (19 actions).
//!
//! Trace: TOOL-05. Upstream:
//! `tools/src/aden_tools/tools/github_tool/github_tool.py`. Credentials:
//! `tools/src/aden_tools/credentials/github.py` (`github` → `GITHUB_TOKEN`).
//! Contract: `contracts/integration-tools.json` module `github_tool`.
//!
//! Parity: REST calls to `https://api.github.com` with the upstream headers
//! (`Authorization: Bearer <token>`, `Accept: application/vnd.github+json`,
//! `X-GitHub-Api-Version: 2022-11-28`), 30 s timeout, the upstream query
//! ordering (`per_page` clamped to 100, `page` floored at 1), the
//! `_sanitize_path_param` guard on `owner`/`repo`/`username`/`branch`
//! (`'/'` or `'..'` rejected), and the `{"success": true, "data": ...}`
//! envelope (an undecodable success body becomes `data: {}`).
//!
//! Errors keep the upstream dictionaries: 401/403/404 texts, the 422
//! `Validation error: <message>` form, `GitHub API error (HTTP <status>):
//! <detail>` for other `status >= 400`, and `Request timed out` /
//! `Network error: <message>` for transport failures (the latter sanitised so
//! an exception mentioning `Authorization`/`Bearer` never leaks the token,
//! R-018).
//!
//! Known differences: the `account` parameter is accepted but not routed —
//! the credential adapter exposes only `get(name)`, so the `github` credential
//! is used for every account (as in `email_tool`); `_sanitize_path_param`
//! raises an uncaught `ValueError` upstream, the port returns its message as
//! `{"error": ...}` (R-011); and an undecodable events body in
//! `github_get_user_emails` returns an error object rather than propagating a
//! `JSONDecodeError`.

use std::time::Duration;

use serde_json::{Map, Value, json};

use crate::catalog::{
    ParamDef, RegisteredTool, ToolContext, ToolDef, error_object, optional_bool, optional_i64,
    optional_str, required_str,
};
use crate::http::{HttpError, HttpRequest};
use crate::tools::ToolFuture;

/// Upstream module name.
pub const MODULE: &str = "github_tool";
/// GitHub REST API root.
pub const API_BASE: &str = "https://api.github.com";
/// Upstream request timeout (`httpx` calls with `timeout=30.0`).
pub const TIMEOUT: Duration = Duration::from_secs(30);

/// Resolve the token: credential adapter first, environment fallback.
///
/// An explicit empty adapter value means "not configured" and does not fall
/// through to the environment (the overwritten token keeps tests hermetic).
fn token(ctx: &ToolContext) -> Option<String> {
    match ctx.credentials.get("github") {
        Some(value) => (!value.is_empty()).then_some(value),
        None => std::env::var("GITHUB_TOKEN")
            .ok()
            .filter(|value| !value.is_empty()),
    }
}

fn auth_error() -> Value {
    json!({
        "error": "GitHub credentials not configured",
        "help": "Set GITHUB_TOKEN environment variable or configure via credential store. Get a token at https://github.com/settings/tokens",
    })
}

fn headers(token: &str) -> Vec<(&'static str, String)> {
    vec![
        ("Authorization", format!("Bearer {token}")),
        ("Accept", "application/vnd.github+json".to_string()),
        ("X-GitHub-Api-Version", "2022-11-28".to_string()),
    ]
}

/// Upstream `_sanitize_path_param`: reject path traversal segments.
fn sanitize(value: &str, name: &str) -> Result<String, String> {
    if value.contains('/') || value.contains("..") {
        return Err(format!("Invalid {name}: cannot contain '/' or '..'"));
    }
    Ok(value.to_string())
}

/// A required path parameter, sanitised in the upstream order.
fn path_arg(args: &Map<String, Value>, name: &str) -> Result<String, Value> {
    let Ok(value) = required_str(args, name) else {
        return Err(error_object(format!("{name} is required")));
    };
    sanitize(&value, name).map_err(error_object)
}

/// A required integer argument (`issue_number`, `pull_number`).
fn required_integer(args: &Map<String, Value>, name: &str) -> Result<i64, Value> {
    match args.get(name) {
        Some(Value::Number(number)) => number
            .as_i64()
            .or_else(|| number.as_f64().map(|value| value as i64))
            .ok_or_else(|| error_object(format!("{name} is required"))),
        Some(Value::String(text)) => text
            .parse()
            .map_err(|_| error_object(format!("{name} is required"))),
        _ => Err(error_object(format!("{name} is required"))),
    }
}

fn required_arg(args: &Map<String, Value>, name: &str) -> Result<String, Value> {
    required_str(args, name).map_err(|_| error_object(format!("{name} is required")))
}

/// Optional string distinguishing "absent/null" (`None`) from a present value.
fn optional_string(args: &Map<String, Value>, name: &str) -> Option<String> {
    match args.get(name) {
        Some(Value::String(value)) => Some(value.clone()),
        Some(Value::Null) | None => None,
        Some(other) => Some(other.to_string()),
    }
}

fn optional_array(args: &Map<String, Value>, name: &str) -> Option<Vec<Value>> {
    match args.get(name) {
        Some(Value::Array(values)) => Some(values.clone()),
        _ => None,
    }
}

/// Upstream `if value:` — only non-empty values are sent.
fn insert_truthy(input: &mut Value, key: &str, value: Option<String>) {
    if let Some(value) = value
        && !value.is_empty()
    {
        input[key] = json!(value);
    }
}

/// Upstream `_sanitize_error_message`: never echo an `Authorization`/`Bearer`
/// fragment (R-018).
fn transport_error(error: HttpError) -> Value {
    match error {
        HttpError::Timeout => error_object("Request timed out"),
        HttpError::Network(message) | HttpError::Other(message) => {
            if message.contains("Authorization") || message.contains("Bearer") {
                error_object("Network error occurred")
            } else {
                error_object(format!("Network error: {message}"))
            }
        }
    }
}

fn json_message_or(body: &str, fallback: &str) -> String {
    match serde_json::from_str::<Value>(body) {
        Ok(Value::Object(map)) => map
            .get("message")
            .and_then(Value::as_str)
            .map_or_else(|| fallback.to_string(), str::to_string),
        _ => fallback.to_string(),
    }
}

/// Upstream `_handle_response`.
fn handle_response(response: &crate::http::HttpResponse) -> Value {
    match response.status {
        401 => error_object("Invalid or expired GitHub token"),
        403 => error_object("Forbidden - check token permissions or rate limit"),
        404 => error_object("Resource not found"),
        422 => {
            let detail = json_message_or(&response.body, "Validation failed");
            error_object(format!("Validation error: {detail}"))
        }
        status if status >= 400 => {
            let detail = json_message_or(&response.body, &response.body);
            error_object(format!("GitHub API error (HTTP {status}): {detail}"))
        }
        _ => match serde_json::from_str::<Value>(&response.body) {
            Ok(data) => json!({"success": true, "data": data}),
            Err(_) => json!({"success": true, "data": {}}),
        },
    }
}

/// Send one request and decode it with the upstream mapping.
async fn send(ctx: &ToolContext, request: HttpRequest) -> Value {
    match ctx.http.send(request).await {
        Ok(response) => handle_response(&response),
        Err(error) => transport_error(error),
    }
}

async fn get(ctx: &ToolContext, token: &str, url: &str, params: &[(&str, String)]) -> Value {
    send(ctx, HttpRequest::get(url, params, &headers(token), TIMEOUT)).await
}

// --- Repositories ---

fn handler_list_repos(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let url = match optional_string(&args, "username") {
            Some(username) if !username.is_empty() => {
                let Ok(username) = sanitize(&username, "username") else {
                    return error_object("Invalid username: cannot contain '/' or '..'");
                };
                format!("{API_BASE}/users/{username}/repos")
            }
            _ => format!("{API_BASE}/user/repos"),
        };
        let params = vec![
            ("visibility", optional_str(&args, "visibility", "all")),
            ("sort", optional_str(&args, "sort", "updated")),
            (
                "per_page",
                optional_i64(&args, "limit", 30).min(100).to_string(),
            ),
        ];
        get(&ctx, &token, &url, &params).await
    })
}

fn handler_get_repo(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let owner = match path_arg(&args, "owner") {
            Ok(owner) => owner,
            Err(error) => return error,
        };
        let repo = match path_arg(&args, "repo") {
            Ok(repo) => repo,
            Err(error) => return error,
        };
        let url = format!("{API_BASE}/repos/{owner}/{repo}");
        get(&ctx, &token, &url, &[]).await
    })
}

fn handler_search_repos(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let Ok(query) = required_arg(&args, "query") else {
            return error_object("query is required");
        };
        let mut params = vec![
            ("q", query),
            (
                "per_page",
                optional_i64(&args, "limit", 30).min(100).to_string(),
            ),
        ];
        if let Some(sort) = optional_string(&args, "sort")
            && !sort.is_empty()
        {
            params.push(("sort", sort));
        }
        get(
            &ctx,
            &token,
            &format!("{API_BASE}/search/repositories"),
            &params,
        )
        .await
    })
}

// --- Issues ---

fn handler_list_issues(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let owner = match path_arg(&args, "owner") {
            Ok(owner) => owner,
            Err(error) => return error,
        };
        let repo = match path_arg(&args, "repo") {
            Ok(repo) => repo,
            Err(error) => return error,
        };
        let params = vec![
            ("state", optional_str(&args, "state", "open")),
            (
                "per_page",
                optional_i64(&args, "limit", 30).min(100).to_string(),
            ),
            ("page", optional_i64(&args, "page", 1).max(1).to_string()),
        ];
        let url = format!("{API_BASE}/repos/{owner}/{repo}/issues");
        get(&ctx, &token, &url, &params).await
    })
}

fn handler_get_issue(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let owner = match path_arg(&args, "owner") {
            Ok(owner) => owner,
            Err(error) => return error,
        };
        let repo = match path_arg(&args, "repo") {
            Ok(repo) => repo,
            Err(error) => return error,
        };
        let Ok(issue_number) = required_integer(&args, "issue_number") else {
            return error_object("issue_number is required");
        };
        let url = format!("{API_BASE}/repos/{owner}/{repo}/issues/{issue_number}");
        get(&ctx, &token, &url, &[]).await
    })
}

fn handler_create_issue(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let owner = match path_arg(&args, "owner") {
            Ok(owner) => owner,
            Err(error) => return error,
        };
        let repo = match path_arg(&args, "repo") {
            Ok(repo) => repo,
            Err(error) => return error,
        };
        let Ok(title) = required_arg(&args, "title") else {
            return error_object("title is required");
        };
        let mut payload = json!({"title": title});
        insert_truthy(&mut payload, "body", optional_string(&args, "body"));
        if let Some(labels) = optional_array(&args, "labels")
            && !labels.is_empty()
        {
            payload["labels"] = json!(labels);
        }
        if let Some(assignees) = optional_array(&args, "assignees")
            && !assignees.is_empty()
        {
            payload["assignees"] = json!(assignees);
        }
        let url = format!("{API_BASE}/repos/{owner}/{repo}/issues");
        let body = payload.to_string();
        send(
            &ctx,
            HttpRequest::post(&url, &headers(&token), body, TIMEOUT),
        )
        .await
    })
}

fn handler_update_issue(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let owner = match path_arg(&args, "owner") {
            Ok(owner) => owner,
            Err(error) => return error,
        };
        let repo = match path_arg(&args, "repo") {
            Ok(repo) => repo,
            Err(error) => return error,
        };
        let Ok(issue_number) = required_integer(&args, "issue_number") else {
            return error_object("issue_number is required");
        };
        let mut payload = json!({});
        insert_truthy(&mut payload, "title", optional_string(&args, "title"));
        if let Some(body) = optional_string(&args, "body") {
            payload["body"] = json!(body);
        }
        insert_truthy(&mut payload, "state", optional_string(&args, "state"));
        if let Some(labels) = optional_array(&args, "labels") {
            payload["labels"] = json!(labels);
        }
        let url = format!("{API_BASE}/repos/{owner}/{repo}/issues/{issue_number}");
        let body = payload.to_string();
        send(
            &ctx,
            HttpRequest::patch(&url, &headers(&token), body, TIMEOUT),
        )
        .await
    })
}

// --- Pull requests ---

fn handler_list_pull_requests(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let owner = match path_arg(&args, "owner") {
            Ok(owner) => owner,
            Err(error) => return error,
        };
        let repo = match path_arg(&args, "repo") {
            Ok(repo) => repo,
            Err(error) => return error,
        };
        let params = vec![
            ("state", optional_str(&args, "state", "open")),
            (
                "per_page",
                optional_i64(&args, "limit", 30).min(100).to_string(),
            ),
            ("page", optional_i64(&args, "page", 1).max(1).to_string()),
        ];
        let url = format!("{API_BASE}/repos/{owner}/{repo}/pulls");
        get(&ctx, &token, &url, &params).await
    })
}

fn handler_get_pull_request(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let owner = match path_arg(&args, "owner") {
            Ok(owner) => owner,
            Err(error) => return error,
        };
        let repo = match path_arg(&args, "repo") {
            Ok(repo) => repo,
            Err(error) => return error,
        };
        let Ok(pull_number) = required_integer(&args, "pull_number") else {
            return error_object("pull_number is required");
        };
        let url = format!("{API_BASE}/repos/{owner}/{repo}/pulls/{pull_number}");
        get(&ctx, &token, &url, &[]).await
    })
}

fn handler_create_pull_request(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let owner = match path_arg(&args, "owner") {
            Ok(owner) => owner,
            Err(error) => return error,
        };
        let repo = match path_arg(&args, "repo") {
            Ok(repo) => repo,
            Err(error) => return error,
        };
        let Ok(title) = required_arg(&args, "title") else {
            return error_object("title is required");
        };
        let Ok(head) = required_arg(&args, "head") else {
            return error_object("head is required");
        };
        let Ok(base) = required_arg(&args, "base") else {
            return error_object("base is required");
        };
        let mut payload = json!({
            "title": title,
            "head": head,
            "base": base,
            "draft": optional_bool(&args, "draft", false),
        });
        insert_truthy(&mut payload, "body", optional_string(&args, "body"));
        let url = format!("{API_BASE}/repos/{owner}/{repo}/pulls");
        let body = payload.to_string();
        send(
            &ctx,
            HttpRequest::post(&url, &headers(&token), body, TIMEOUT),
        )
        .await
    })
}

// --- Search ---

fn handler_search_code(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let Ok(query) = required_arg(&args, "query") else {
            return error_object("query is required");
        };
        let params = vec![
            ("q", query),
            (
                "per_page",
                optional_i64(&args, "limit", 30).min(100).to_string(),
            ),
        ];
        get(&ctx, &token, &format!("{API_BASE}/search/code"), &params).await
    })
}

// --- Branches ---

fn handler_list_branches(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let owner = match path_arg(&args, "owner") {
            Ok(owner) => owner,
            Err(error) => return error,
        };
        let repo = match path_arg(&args, "repo") {
            Ok(repo) => repo,
            Err(error) => return error,
        };
        let params = vec![(
            "per_page",
            optional_i64(&args, "limit", 30).min(100).to_string(),
        )];
        let url = format!("{API_BASE}/repos/{owner}/{repo}/branches");
        get(&ctx, &token, &url, &params).await
    })
}

fn handler_get_branch(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let owner = match path_arg(&args, "owner") {
            Ok(owner) => owner,
            Err(error) => return error,
        };
        let repo = match path_arg(&args, "repo") {
            Ok(repo) => repo,
            Err(error) => return error,
        };
        let branch = match path_arg(&args, "branch") {
            Ok(branch) => branch,
            Err(error) => return error,
        };
        let url = format!("{API_BASE}/repos/{owner}/{repo}/branches/{branch}");
        get(&ctx, &token, &url, &[]).await
    })
}

// --- Stargazers ---

fn handler_list_stargazers(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let owner = match path_arg(&args, "owner") {
            Ok(owner) => owner,
            Err(error) => return error,
        };
        let repo = match path_arg(&args, "repo") {
            Ok(repo) => repo,
            Err(error) => return error,
        };
        let params = vec![
            (
                "per_page",
                optional_i64(&args, "limit", 30).min(100).to_string(),
            ),
            ("page", optional_i64(&args, "page", 1).max(1).to_string()),
        ];
        let url = format!("{API_BASE}/repos/{owner}/{repo}/stargazers");
        get(&ctx, &token, &url, &params).await
    })
}

// --- Users ---

fn handler_get_user_profile(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let username = match path_arg(&args, "username") {
            Ok(username) => username,
            Err(error) => return error,
        };
        let url = format!("{API_BASE}/users/{username}");
        get(&ctx, &token, &url, &[]).await
    })
}

/// Record an email, updating its source in place when it was already seen
/// (Python dict assignment preserves first-insertion order).
fn add_email(emails: &mut Vec<(String, String)>, email: String, source: &str) {
    if let Some(entry) = emails.iter_mut().find(|(seen, _)| *seen == email) {
        entry.1 = source.to_string();
    } else {
        emails.push((email, source.to_string()));
    }
}

fn handler_get_user_emails(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let username = match path_arg(&args, "username") {
            Ok(username) => username,
            Err(error) => return error,
        };

        let mut emails: Vec<(String, String)> = Vec::new();

        // 1. Profile lookup. Parity: `get_user_profile` returns the
        // `{"success", "data"}` envelope, so the upstream `profile.get("email")`
        // check never sees a top-level `email` (the branch is dead upstream and
        // reproduced as such).
        let profile_url = format!("{API_BASE}/users/{username}");
        let profile = match ctx
            .http
            .get(&profile_url, &[], &headers(&token), TIMEOUT)
            .await
        {
            Ok(response) => handle_response(&response),
            Err(error) => return transport_error(error),
        };
        if profile.get("error").is_none()
            && let Some(email) = profile.get("email").and_then(Value::as_str)
            && !email.is_empty()
        {
            add_email(&mut emails, email.to_string(), "profile");
        }

        // 2. Recent public events for commit-author emails.
        let events_url = format!("{API_BASE}/users/{username}/events/public");
        let params = vec![("per_page", "30".to_string())];
        let response = match ctx
            .http
            .get(&events_url, &params, &headers(&token), TIMEOUT)
            .await
        {
            Ok(response) => response,
            Err(error) => return transport_error(error),
        };
        if response.status == 200 {
            match serde_json::from_str::<Value>(&response.body) {
                Ok(Value::Array(events)) => {
                    for event in &events {
                        if event.get("type").and_then(Value::as_str) != Some("PushEvent") {
                            continue;
                        }
                        let commits = event
                            .get("payload")
                            .and_then(|payload| payload.get("commits"))
                            .and_then(Value::as_array)
                            .cloned()
                            .unwrap_or_default();
                        for commit in &commits {
                            let email = commit
                                .get("author")
                                .and_then(|author| author.get("email"))
                                .and_then(Value::as_str)
                                .unwrap_or_default();
                            if !email.is_empty()
                                && email.contains('@')
                                && !email.to_lowercase().contains("noreply")
                            {
                                add_email(&mut emails, email.to_string(), "commit");
                            }
                        }
                    }
                }
                Ok(_) => {}
                Err(error) => return error_object(format!("Invalid JSON response: {error}")),
            }
        }

        let list: Vec<Value> = emails
            .iter()
            .map(|(email, source)| json!({"email": email, "source": source}))
            .collect();
        let total = list.len();
        json!({"username": username, "emails": list, "total": total})
    })
}

// --- Commits ---

fn handler_list_commits(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let owner = match path_arg(&args, "owner") {
            Ok(owner) => owner,
            Err(error) => return error,
        };
        let repo = match path_arg(&args, "repo") {
            Ok(repo) => repo,
            Err(error) => return error,
        };
        let mut params = vec![(
            "per_page",
            optional_i64(&args, "limit", 30).min(100).to_string(),
        )];
        for name in ["sha", "author", "since", "until"] {
            if let Some(value) = optional_string(&args, name)
                && !value.is_empty()
            {
                params.push((name, value));
            }
        }
        let url = format!("{API_BASE}/repos/{owner}/{repo}/commits");
        get(&ctx, &token, &url, &params).await
    })
}

// --- Releases ---

fn handler_create_release(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let owner = match path_arg(&args, "owner") {
            Ok(owner) => owner,
            Err(error) => return error,
        };
        let repo = match path_arg(&args, "repo") {
            Ok(repo) => repo,
            Err(error) => return error,
        };
        let Ok(tag_name) = required_arg(&args, "tag_name") else {
            return error_object("tag_name is required");
        };
        let mut payload = json!({
            "tag_name": tag_name,
            "draft": optional_bool(&args, "draft", false),
            "prerelease": optional_bool(&args, "prerelease", false),
        });
        insert_truthy(&mut payload, "name", optional_string(&args, "name"));
        insert_truthy(&mut payload, "body", optional_string(&args, "body"));
        insert_truthy(
            &mut payload,
            "target_commitish",
            optional_string(&args, "target_commitish"),
        );
        let url = format!("{API_BASE}/repos/{owner}/{repo}/releases");
        let body = payload.to_string();
        send(
            &ctx,
            HttpRequest::post(&url, &headers(&token), body, TIMEOUT),
        )
        .await
    })
}

// --- Actions / workflow runs ---

fn handler_list_workflow_runs(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let owner = match path_arg(&args, "owner") {
            Ok(owner) => owner,
            Err(error) => return error,
        };
        let repo = match path_arg(&args, "repo") {
            Ok(repo) => repo,
            Err(error) => return error,
        };
        let mut params = vec![(
            "per_page",
            optional_i64(&args, "limit", 20).min(100).to_string(),
        )];
        for name in ["branch", "status"] {
            if let Some(value) = optional_string(&args, name)
                && !value.is_empty()
            {
                params.push((name, value));
            }
        }
        let url = match optional_string(&args, "workflow_id") {
            Some(workflow_id) if !workflow_id.is_empty() => {
                format!("{API_BASE}/repos/{owner}/{repo}/actions/workflows/{workflow_id}/runs")
            }
            _ => format!("{API_BASE}/repos/{owner}/{repo}/actions/runs"),
        };
        get(&ctx, &token, &url, &params).await
    })
}

fn definition(name: &'static str, description: &'static str, params: Vec<ParamDef>) -> ToolDef {
    ToolDef::new(MODULE, name, description, params)
}

fn optional(name: &'static str, json_type: &'static str, default: Value) -> ParamDef {
    ParamDef::optional(name, json_type, default)
}

fn account() -> ParamDef {
    optional("account", "string", json!(""))
}

macro_rules! owner_repo {
    () => {
        vec![
            ParamDef::required("owner", "string"),
            ParamDef::required("repo", "string"),
        ]
    };
}

macro_rules! owner_repo_account {
    () => {{
        let mut params = owner_repo!();
        params.push(account());
        params
    }};
}

/// Every tool in this module, in upstream registration order.
pub fn tools() -> Vec<RegisteredTool> {
    vec![
        RegisteredTool::new(
            definition(
                "github_list_repos",
                "List repositories for a user or the authenticated user.",
                vec![
                    optional("username", "string", json!(null)),
                    optional("visibility", "string", json!("all")),
                    optional("sort", "string", json!("updated")),
                    optional("limit", "integer", json!(30)),
                    account(),
                ],
            ),
            handler_list_repos,
        ),
        RegisteredTool::new(
            definition(
                "github_get_repo",
                "Get information about a specific repository.",
                owner_repo_account!(),
            ),
            handler_get_repo,
        ),
        RegisteredTool::new(
            definition(
                "github_search_repos",
                "Search for repositories on GitHub.",
                vec![
                    ParamDef::required("query", "string"),
                    optional("sort", "string", json!(null)),
                    optional("limit", "integer", json!(30)),
                    account(),
                ],
            ),
            handler_search_repos,
        ),
        RegisteredTool::new(
            definition("github_list_issues", "List issues for a repository.", {
                let mut params = owner_repo!();
                params.push(optional("state", "string", json!("open")));
                params.push(optional("page", "integer", json!(1)));
                params.push(optional("limit", "integer", json!(30)));
                params.push(account());
                params
            }),
            handler_list_issues,
        ),
        RegisteredTool::new(
            definition("github_get_issue", "Get a specific issue.", {
                let mut params = owner_repo!();
                params.push(ParamDef::required("issue_number", "integer"));
                params.push(account());
                params
            }),
            handler_get_issue,
        ),
        RegisteredTool::new(
            definition(
                "github_create_issue",
                "Create a new issue in a repository.",
                {
                    let mut params = owner_repo!();
                    params.push(ParamDef::required("title", "string"));
                    params.push(optional("body", "string", json!(null)));
                    params.push(optional("labels", "array", json!(null)));
                    params.push(optional("assignees", "array", json!(null)));
                    params.push(account());
                    params
                },
            ),
            handler_create_issue,
        ),
        RegisteredTool::new(
            definition("github_update_issue", "Update an existing issue.", {
                let mut params = owner_repo!();
                params.push(ParamDef::required("issue_number", "integer"));
                params.push(optional("title", "string", json!(null)));
                params.push(optional("body", "string", json!(null)));
                params.push(optional("state", "string", json!(null)));
                params.push(optional("labels", "array", json!(null)));
                params.push(account());
                params
            }),
            handler_update_issue,
        ),
        RegisteredTool::new(
            definition(
                "github_list_pull_requests",
                "List pull requests for a repository.",
                {
                    let mut params = owner_repo!();
                    params.push(optional("state", "string", json!("open")));
                    params.push(optional("page", "integer", json!(1)));
                    params.push(optional("limit", "integer", json!(30)));
                    params.push(account());
                    params
                },
            ),
            handler_list_pull_requests,
        ),
        RegisteredTool::new(
            definition("github_get_pull_request", "Get a specific pull request.", {
                let mut params = owner_repo!();
                params.push(ParamDef::required("pull_number", "integer"));
                params.push(account());
                params
            }),
            handler_get_pull_request,
        ),
        RegisteredTool::new(
            definition(
                "github_create_pull_request",
                "Create a new pull request.",
                {
                    let mut params = owner_repo!();
                    params.push(ParamDef::required("title", "string"));
                    params.push(ParamDef::required("head", "string"));
                    params.push(ParamDef::required("base", "string"));
                    params.push(optional("body", "string", json!(null)));
                    params.push(optional("draft", "boolean", json!(false)));
                    params.push(account());
                    params
                },
            ),
            handler_create_pull_request,
        ),
        RegisteredTool::new(
            definition(
                "github_search_code",
                "Search code across GitHub.",
                vec![
                    ParamDef::required("query", "string"),
                    optional("limit", "integer", json!(30)),
                    account(),
                ],
            ),
            handler_search_code,
        ),
        RegisteredTool::new(
            definition("github_list_branches", "List branches for a repository.", {
                let mut params = owner_repo!();
                params.push(optional("limit", "integer", json!(30)));
                params.push(account());
                params
            }),
            handler_list_branches,
        ),
        RegisteredTool::new(
            definition(
                "github_get_branch",
                "Get information about a specific branch.",
                {
                    let mut params = owner_repo!();
                    params.push(ParamDef::required("branch", "string"));
                    params.push(account());
                    params
                },
            ),
            handler_get_branch,
        ),
        RegisteredTool::new(
            definition(
                "github_list_stargazers",
                "List users who starred a repository.",
                {
                    let mut params = owner_repo!();
                    params.push(optional("page", "integer", json!(1)));
                    params.push(optional("limit", "integer", json!(30)));
                    params.push(account());
                    params
                },
            ),
            handler_list_stargazers,
        ),
        RegisteredTool::new(
            definition(
                "github_get_user_profile",
                "Get a GitHub user's public profile including name, bio, company, location, and email.",
                vec![ParamDef::required("username", "string"), account()],
            ),
            handler_get_user_profile,
        ),
        RegisteredTool::new(
            definition(
                "github_get_user_emails",
                "Find a GitHub user's email addresses from their public activity.",
                vec![ParamDef::required("username", "string"), account()],
            ),
            handler_get_user_emails,
        ),
        RegisteredTool::new(
            definition("github_list_commits", "List commits for a repository.", {
                let mut params = owner_repo!();
                params.push(optional("sha", "string", json!(null)));
                params.push(optional("author", "string", json!(null)));
                params.push(optional("since", "string", json!(null)));
                params.push(optional("until", "string", json!(null)));
                params.push(optional("limit", "integer", json!(30)));
                params.push(account());
                params
            }),
            handler_list_commits,
        ),
        RegisteredTool::new(
            definition(
                "github_create_release",
                "Create a new release for a repository.",
                {
                    let mut params = owner_repo!();
                    params.push(ParamDef::required("tag_name", "string"));
                    params.push(optional("name", "string", json!(null)));
                    params.push(optional("body", "string", json!(null)));
                    params.push(optional("draft", "boolean", json!(false)));
                    params.push(optional("prerelease", "boolean", json!(false)));
                    params.push(optional("target_commitish", "string", json!(null)));
                    params.push(account());
                    params
                },
            ),
            handler_create_release,
        ),
        RegisteredTool::new(
            definition(
                "github_list_workflow_runs",
                "List GitHub Actions workflow runs for a repository.",
                {
                    let mut params = owner_repo!();
                    params.push(optional("workflow_id", "string", json!(null)));
                    params.push(optional("branch", "string", json!(null)));
                    params.push(optional("status", "string", json!(null)));
                    params.push(optional("limit", "integer", json!(20)));
                    params.push(account());
                    params
                },
            ),
            handler_list_workflow_runs,
        ),
    ]
}
