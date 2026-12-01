//! Jira Cloud issue tracking (9 actions).
//!
//! Trace: TOOL-06. Upstream:
//! `tools/src/aden_tools/tools/jira_tool/jira_tool.py`. Credentials:
//! `tools/src/aden_tools/credentials/jira.py` (`jira_domain`, `jira_email`,
//! `jira_token` → `JIRA_DOMAIN`, `JIRA_EMAIL`, `JIRA_API_TOKEN`). Contract:
//! `contracts/integration-tools.json` module `jira_tool`.
//!
//! Parity: REST calls to `https://<domain>/rest/api/3` with Basic auth
//! (`base64(email:token)`), `Content-Type`/`Accept: application/json`, a 30 s
//! timeout and the upstream query ordering (`maxResults` clamped to `100`).
//! Plain text is converted to/from Atlassian Document Format exactly like
//! upstream. Errors keep the upstream dictionaries: 401/403/404/429 texts,
//! `Jira API error <status>: <body[:500]>`, `Request to Jira timed out` and
//! `Jira request failed: <message>`; `204` maps to `{"status": "success"}`.
//!
//! Known differences: a success body that is not JSON reports the serde parse
//! message instead of Python's `JSONDecodeError` repr.

use std::time::Duration;

use base64::Engine;
use serde_json::{Map, Value, json};

use crate::catalog::{
    ParamDef, RegisteredTool, ToolContext, ToolDef, error_object, optional_i64, optional_str,
    required_str,
};
use crate::http::{HttpError, HttpMethod, HttpRequest};
use crate::tools::ToolFuture;

/// Upstream module name.
pub const MODULE: &str = "jira_tool";
/// Upstream request timeout (`httpx` calls with `timeout=30.0`).
pub const TIMEOUT: Duration = Duration::from_secs(30);

fn lookup(ctx: &ToolContext, name: &str, env: &str) -> Option<String> {
    match ctx.credentials.get(name) {
        Some(value) => (!value.is_empty()).then_some(value),
        None => std::env::var(env).ok().filter(|value| !value.is_empty()),
    }
}

fn credentials(ctx: &ToolContext) -> Option<(String, String, String)> {
    Some((
        lookup(ctx, "jira_domain", "JIRA_DOMAIN")?,
        lookup(ctx, "jira_email", "JIRA_EMAIL")?,
        lookup(ctx, "jira_token", "JIRA_API_TOKEN")?,
    ))
}

fn auth_error() -> Value {
    json!({
        "error": "JIRA_DOMAIN, JIRA_EMAIL, and JIRA_API_TOKEN not set",
        "help": "Create an API token at https://id.atlassian.com/manage/api-tokens",
    })
}

/// `https://<domain>/rest/api/3`.
pub fn base_url(domain: &str) -> String {
    format!("https://{domain}/rest/api/3")
}

/// `Basic base64(email:token)`.
fn auth_header(email: &str, token: &str) -> String {
    let encoded = base64::engine::general_purpose::STANDARD.encode(format!("{email}:{token}"));
    format!("Basic {encoded}")
}

fn headers(email: &str, token: &str) -> Vec<(&'static str, String)> {
    vec![
        ("Authorization", auth_header(email, token)),
        ("Content-Type", "application/json".to_string()),
        ("Accept", "application/json".to_string()),
    ]
}

/// Python slicing by character (R-013).
fn truncate(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_string();
    }
    text.chars().take(limit).collect()
}

/// Map a transport failure onto the upstream `except` dictionaries.
fn transport_error(error: HttpError) -> Value {
    match error {
        HttpError::Timeout => error_object("Request to Jira timed out"),
        HttpError::Network(message) | HttpError::Other(message) => {
            error_object(format!("Jira request failed: {message}"))
        }
    }
}

async fn request(
    ctx: &ToolContext,
    email: &str,
    token: &str,
    method: HttpMethod,
    url: &str,
    query: Vec<(String, String)>,
    body: Option<Value>,
) -> Value {
    let http_request = HttpRequest {
        method,
        url: url.to_string(),
        query,
        headers: headers(email, token)
            .into_iter()
            .map(|(name, value)| (name.to_string(), value))
            .collect(),
        body: body.map(|value| value.to_string()),
        timeout: TIMEOUT,
        follow_redirects: false,
    };
    let response = match ctx.http.send(http_request).await {
        Ok(response) => response,
        Err(error) => return transport_error(error),
    };
    match response.status {
        401 => error_object("Unauthorized. Check your Jira credentials."),
        403 => error_object("Forbidden. Check your Jira permissions."),
        404 => error_object("Not found."),
        429 => error_object("Rate limited. Try again shortly."),
        status if status != 200 && status != 201 && status != 204 => error_object(format!(
            "Jira API error {status}: {}",
            truncate(&response.body, 500)
        )),
        204 => json!({"status": "success"}),
        _ => match serde_json::from_str(&response.body) {
            Ok(value) => value,
            Err(error) => error_object(format!("Jira request failed: {error}")),
        },
    }
}

fn string_field(value: &Value, name: &str) -> String {
    value
        .get(name)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

fn object_or_empty(value: Option<&Value>) -> Value {
    match value {
        Some(value) if value.is_object() => value.clone(),
        _ => json!({}),
    }
}

/// Plain text to Atlassian Document Format.
fn text_to_adf(text: &str) -> Value {
    json!({
        "type": "doc",
        "version": 1,
        "content": [{
            "type": "paragraph",
            "content": [{"type": "text", "text": text}],
        }],
    })
}

/// Atlassian Document Format to plain text (`_adf_to_text`).
fn adf_to_text(adf: Option<&Value>) -> String {
    let Some(adf) = adf.filter(|value| value.is_object()) else {
        return String::new();
    };
    let mut parts = String::new();
    if let Some(blocks) = adf.get("content").and_then(Value::as_array) {
        for block in blocks {
            if let Some(inline) = block.get("content").and_then(Value::as_array) {
                for item in inline {
                    if item.get("type").and_then(Value::as_str) == Some("text") {
                        parts
                            .push_str(item.get("text").and_then(Value::as_str).unwrap_or_default());
                    }
                }
            }
            parts.push('\n');
        }
    }
    parts.trim().to_string()
}

/// Comma-separated labels (`id.strip() for id in labels.split(",") if ...`).
fn split_labels(labels: &str) -> Vec<Value> {
    labels
        .split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(|item| json!(item))
        .collect()
}

fn definition(name: &'static str, description: &'static str, params: Vec<ParamDef>) -> ToolDef {
    ToolDef::new(MODULE, name, description, params)
}

fn handler_search_issues(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some((domain, email, token)) = credentials(&ctx) else {
            return auth_error();
        };
        let Ok(jql) = required_str(&args, "jql") else {
            return error_object("jql is required");
        };
        if jql.is_empty() {
            return error_object("jql is required");
        }
        let max_results = optional_i64(&args, "max_results", 25).clamp(1, 100);
        let fields = optional_str(
            &args,
            "fields",
            "summary,status,assignee,priority,issuetype",
        );

        let data = request(
            &ctx,
            &email,
            &token,
            HttpMethod::Get,
            &format!("{}/search/jql", base_url(&domain)),
            vec![
                ("jql".to_string(), jql),
                ("maxResults".to_string(), max_results.to_string()),
                ("fields".to_string(), fields),
            ],
            None,
        )
        .await;
        if data.get("error").is_some() {
            return data;
        }

        let issues: Vec<Value> = data
            .get("issues")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .map(|issue| {
                        let fields = object_or_empty(issue.get("fields"));
                        let status = object_or_empty(fields.get("status"));
                        let assignee = object_or_empty(fields.get("assignee"));
                        let priority = object_or_empty(fields.get("priority"));
                        let issuetype = object_or_empty(fields.get("issuetype"));
                        json!({
                            "key": string_field(issue, "key"),
                            "summary": string_field(&fields, "summary"),
                            "status": string_field(&status, "name"),
                            "assignee": string_field(&assignee, "displayName"),
                            "priority": string_field(&priority, "name"),
                            "issuetype": string_field(&issuetype, "name"),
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
        let Some((domain, email, token)) = credentials(&ctx) else {
            return auth_error();
        };
        let Ok(issue_key) = required_str(&args, "issue_key") else {
            return error_object("issue_key is required");
        };
        if issue_key.is_empty() {
            return error_object("issue_key is required");
        }

        let data = request(
            &ctx,
            &email,
            &token,
            HttpMethod::Get,
            &format!("{}/issue/{issue_key}", base_url(&domain)),
            Vec::new(),
            None,
        )
        .await;
        if data.get("error").is_some() {
            return data;
        }

        let fields = object_or_empty(data.get("fields"));
        let status = object_or_empty(fields.get("status"));
        let assignee = object_or_empty(fields.get("assignee"));
        let reporter = object_or_empty(fields.get("reporter"));
        let priority = object_or_empty(fields.get("priority"));
        let issuetype = object_or_empty(fields.get("issuetype"));
        let project = object_or_empty(fields.get("project"));

        json!({
            "key": string_field(&data, "key"),
            "summary": string_field(&fields, "summary"),
            "description": adf_to_text(fields.get("description")),
            "status": string_field(&status, "name"),
            "assignee": string_field(&assignee, "displayName"),
            "reporter": string_field(&reporter, "displayName"),
            "priority": string_field(&priority, "name"),
            "issuetype": string_field(&issuetype, "name"),
            "project": string_field(&project, "name"),
            "labels": fields.get("labels").cloned().unwrap_or_else(|| json!([])),
            "created": string_field(&fields, "created"),
            "updated": string_field(&fields, "updated"),
        })
    })
}

fn handler_create_issue(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some((domain, email, token)) = credentials(&ctx) else {
            return auth_error();
        };
        let project_key = required_str(&args, "project_key").unwrap_or_default();
        let summary = required_str(&args, "summary").unwrap_or_default();
        if project_key.is_empty() || summary.is_empty() {
            return error_object("project_key and summary are required");
        }
        let issue_type = optional_str(&args, "issue_type", "Task");
        let description = optional_str(&args, "description", "");
        let priority = optional_str(&args, "priority", "");
        let labels = optional_str(&args, "labels", "");

        let mut fields = Map::new();
        fields.insert("project".into(), json!({"key": project_key}));
        fields.insert("summary".into(), json!(summary));
        fields.insert("issuetype".into(), json!({"name": issue_type}));
        if !description.is_empty() {
            fields.insert("description".into(), text_to_adf(&description));
        }
        if !priority.is_empty() {
            fields.insert("priority".into(), json!({"name": priority}));
        }
        if !labels.is_empty() {
            fields.insert("labels".into(), Value::Array(split_labels(&labels)));
        }

        let data = request(
            &ctx,
            &email,
            &token,
            HttpMethod::Post,
            &format!("{}/issue", base_url(&domain)),
            Vec::new(),
            Some(json!({"fields": fields})),
        )
        .await;
        if data.get("error").is_some() {
            return data;
        }

        let key = string_field(&data, "key");
        json!({
            "key": key,
            "id": string_field(&data, "id"),
            "url": format!("https://{domain}/browse/{key}"),
            "status": "created",
        })
    })
}

fn handler_list_projects(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some((domain, email, token)) = credentials(&ctx) else {
            return auth_error();
        };
        let max_results = optional_i64(&args, "max_results", 50).clamp(1, 100);
        let query = optional_str(&args, "query", "");

        let mut params = vec![("maxResults".to_string(), max_results.to_string())];
        if !query.is_empty() {
            params.push(("query".to_string(), query));
        }

        let data = request(
            &ctx,
            &email,
            &token,
            HttpMethod::Get,
            &format!("{}/project/search", base_url(&domain)),
            params,
            None,
        )
        .await;
        if data.get("error").is_some() {
            return data;
        }

        let projects: Vec<Value> = data
            .get("values")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .map(|project| {
                        json!({
                            "key": string_field(project, "key"),
                            "name": string_field(project, "name"),
                            "id": string_field(project, "id"),
                            "project_type": string_field(project, "projectTypeKey"),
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
        let Some((domain, email, token)) = credentials(&ctx) else {
            return auth_error();
        };
        let Ok(project_key) = required_str(&args, "project_key") else {
            return error_object("project_key is required");
        };
        if project_key.is_empty() {
            return error_object("project_key is required");
        }

        let data = request(
            &ctx,
            &email,
            &token,
            HttpMethod::Get,
            &format!("{}/project/{project_key}", base_url(&domain)),
            vec![(
                "expand".to_string(),
                "description,lead,issueTypes".to_string(),
            )],
            None,
        )
        .await;
        if data.get("error").is_some() {
            return data;
        }

        let lead = object_or_empty(data.get("lead"));
        let issue_types: Vec<Value> = data
            .get("issueTypes")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .map(|issue_type| {
                        json!({
                            "name": string_field(issue_type, "name"),
                            "subtask": issue_type
                                .get("subtask")
                                .cloned()
                                .unwrap_or_else(|| json!(false)),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();

        json!({
            "key": string_field(&data, "key"),
            "name": string_field(&data, "name"),
            "id": string_field(&data, "id"),
            "description": string_field(&data, "description"),
            "lead": string_field(&lead, "displayName"),
            "project_type": string_field(&data, "projectTypeKey"),
            "issue_types": issue_types,
        })
    })
}

fn handler_add_comment(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some((domain, email, token)) = credentials(&ctx) else {
            return auth_error();
        };
        let issue_key = required_str(&args, "issue_key").unwrap_or_default();
        let body = required_str(&args, "body").unwrap_or_default();
        if issue_key.is_empty() || body.is_empty() {
            return error_object("issue_key and body are required");
        }

        let data = request(
            &ctx,
            &email,
            &token,
            HttpMethod::Post,
            &format!("{}/issue/{issue_key}/comment", base_url(&domain)),
            Vec::new(),
            Some(json!({"body": text_to_adf(&body)})),
        )
        .await;
        if data.get("error").is_some() {
            return data;
        }

        let author = object_or_empty(data.get("author"));
        json!({
            "id": string_field(&data, "id"),
            "author": string_field(&author, "displayName"),
            "created": string_field(&data, "created"),
            "status": "created",
        })
    })
}

fn handler_update_issue(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some((domain, email, token)) = credentials(&ctx) else {
            return auth_error();
        };
        let Ok(issue_key) = required_str(&args, "issue_key") else {
            return error_object("issue_key is required");
        };
        if issue_key.is_empty() {
            return error_object("issue_key is required");
        }
        let summary = optional_str(&args, "summary", "");
        let description = optional_str(&args, "description", "");
        let priority = optional_str(&args, "priority", "");
        let labels = optional_str(&args, "labels", "");
        let assignee_account_id = optional_str(&args, "assignee_account_id", "");

        let mut fields = Map::new();
        if !summary.is_empty() {
            fields.insert("summary".into(), json!(summary));
        }
        if !description.is_empty() {
            fields.insert("description".into(), text_to_adf(&description));
        }
        if !priority.is_empty() {
            fields.insert("priority".into(), json!({"name": priority}));
        }
        if !labels.is_empty() {
            fields.insert("labels".into(), Value::Array(split_labels(&labels)));
        }
        if !assignee_account_id.is_empty() {
            fields.insert("assignee".into(), json!({"accountId": assignee_account_id}));
        }
        if fields.is_empty() {
            return error_object("At least one field to update is required");
        }

        let data = request(
            &ctx,
            &email,
            &token,
            HttpMethod::Put,
            &format!("{}/issue/{issue_key}", base_url(&domain)),
            Vec::new(),
            Some(json!({"fields": fields})),
        )
        .await;
        if data.get("error").is_some() {
            return data;
        }

        json!({
            "key": issue_key,
            "status": "updated",
            "url": format!("https://{domain}/browse/{issue_key}"),
        })
    })
}

fn handler_list_transitions(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some((domain, email, token)) = credentials(&ctx) else {
            return auth_error();
        };
        let Ok(issue_key) = required_str(&args, "issue_key") else {
            return error_object("issue_key is required");
        };
        if issue_key.is_empty() {
            return error_object("issue_key is required");
        }

        let data = request(
            &ctx,
            &email,
            &token,
            HttpMethod::Get,
            &format!("{}/issue/{issue_key}/transitions", base_url(&domain)),
            Vec::new(),
            None,
        )
        .await;
        if data.get("error").is_some() {
            return data;
        }

        let transitions: Vec<Value> = data
            .get("transitions")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .map(|transition| {
                        let to_status = object_or_empty(transition.get("to"));
                        json!({
                            "id": string_field(transition, "id"),
                            "name": string_field(transition, "name"),
                            "to_status": string_field(&to_status, "name"),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        json!({"transitions": transitions, "count": transitions.len()})
    })
}

fn handler_transition_issue(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some((domain, email, token)) = credentials(&ctx) else {
            return auth_error();
        };
        let issue_key = required_str(&args, "issue_key").unwrap_or_default();
        let transition_id = required_str(&args, "transition_id").unwrap_or_default();
        if issue_key.is_empty() || transition_id.is_empty() {
            return error_object("issue_key and transition_id are required");
        }
        let comment = optional_str(&args, "comment", "");

        let mut body = Map::new();
        body.insert("transition".into(), json!({"id": transition_id}));
        if !comment.is_empty() {
            body.insert(
                "update".into(),
                json!({"comment": [{"add": {"body": text_to_adf(&comment)}}]}),
            );
        }

        let data = request(
            &ctx,
            &email,
            &token,
            HttpMethod::Post,
            &format!("{}/issue/{issue_key}/transitions", base_url(&domain)),
            Vec::new(),
            Some(Value::Object(body)),
        )
        .await;
        if data.get("error").is_some() {
            return data;
        }

        json!({
            "key": issue_key,
            "status": "transitioned",
            "url": format!("https://{domain}/browse/{issue_key}"),
        })
    })
}

/// Every tool in this module, in upstream registration order.
pub fn tools() -> Vec<RegisteredTool> {
    vec![
        RegisteredTool::new(
            definition(
                "jira_search_issues",
                "Search Jira issues using JQL.",
                vec![
                    ParamDef::required("jql", "string"),
                    ParamDef::optional("max_results", "integer", json!(25)),
                    ParamDef::optional(
                        "fields",
                        "string",
                        json!("summary,status,assignee,priority,issuetype"),
                    ),
                ],
            ),
            handler_search_issues,
        ),
        RegisteredTool::new(
            definition(
                "jira_get_issue",
                "Get details about a Jira issue.",
                vec![ParamDef::required("issue_key", "string")],
            ),
            handler_get_issue,
        ),
        RegisteredTool::new(
            definition(
                "jira_create_issue",
                "Create a new Jira issue.",
                vec![
                    ParamDef::required("project_key", "string"),
                    ParamDef::required("summary", "string"),
                    ParamDef::optional("issue_type", "string", json!("Task")),
                    ParamDef::optional("description", "string", json!("")),
                    ParamDef::optional("priority", "string", json!("")),
                    ParamDef::optional("labels", "string", json!("")),
                ],
            ),
            handler_create_issue,
        ),
        RegisteredTool::new(
            definition(
                "jira_list_projects",
                "List Jira projects.",
                vec![
                    ParamDef::optional("max_results", "integer", json!(50)),
                    ParamDef::optional("query", "string", json!("")),
                ],
            ),
            handler_list_projects,
        ),
        RegisteredTool::new(
            definition(
                "jira_get_project",
                "Get details about a Jira project.",
                vec![ParamDef::required("project_key", "string")],
            ),
            handler_get_project,
        ),
        RegisteredTool::new(
            definition(
                "jira_add_comment",
                "Add a comment to a Jira issue.",
                vec![
                    ParamDef::required("issue_key", "string"),
                    ParamDef::required("body", "string"),
                ],
            ),
            handler_add_comment,
        ),
        RegisteredTool::new(
            definition(
                "jira_update_issue",
                "Update fields on an existing Jira issue.",
                vec![
                    ParamDef::required("issue_key", "string"),
                    ParamDef::optional("summary", "string", json!("")),
                    ParamDef::optional("description", "string", json!("")),
                    ParamDef::optional("priority", "string", json!("")),
                    ParamDef::optional("labels", "string", json!("")),
                    ParamDef::optional("assignee_account_id", "string", json!("")),
                ],
            ),
            handler_update_issue,
        ),
        RegisteredTool::new(
            definition(
                "jira_list_transitions",
                "List available status transitions for a Jira issue.",
                vec![ParamDef::required("issue_key", "string")],
            ),
            handler_list_transitions,
        ),
        RegisteredTool::new(
            definition(
                "jira_transition_issue",
                "Transition a Jira issue to a new status.",
                vec![
                    ParamDef::required("issue_key", "string"),
                    ParamDef::required("transition_id", "string"),
                    ParamDef::optional("comment", "string", json!("")),
                ],
            ),
            handler_transition_issue,
        ),
    ]
}
