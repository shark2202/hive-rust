//! Docker Hub tools (search, repositories, tags).
//!
//! Trace: TOOL-04. Upstream:
//! `tools/src/aden_tools/tools/docker_hub_tool/docker_hub_tool.py`
//! (7 actions; `csv_sql`-style exclusions do not apply here).
//!
//! Parity: Docker Hub API v2 (`https://hub.docker.com/v2`), bearer token from
//! the credential adapter (`docker_hub` → `DOCKER_HUB_TOKEN`), 30 s timeout,
//! `max_results` clamped to `1..=100`, and the upstream error dictionaries
//! (401/404/other/timeout/request failure). `delete_tag` maps `204`/empty
//! bodies to `{"status": "deleted"}`.

use std::time::Duration;

use serde_json::{Map, Value, json};

use crate::catalog::{
    ParamDef, RegisteredTool, ToolContext, ToolDef, error_object, optional_i64, optional_str,
    required_str,
};
use crate::http::HttpError;
use crate::tools::ToolFuture;

/// Upstream module name.
pub const MODULE: &str = "docker_hub_tool";
/// Docker Hub API root.
pub const HUB_API: &str = "https://hub.docker.com/v2";
/// Upstream request timeout (`httpx.get(..., timeout=30.0)`).
pub const TIMEOUT: Duration = Duration::from_secs(30);

fn token(ctx: &ToolContext) -> Option<String> {
    ctx.credentials
        .get("docker_hub")
        .or_else(|| std::env::var("DOCKER_HUB_TOKEN").ok())
}

fn auth_error() -> Value {
    json!({
        "error": "DOCKER_HUB_TOKEN not set",
        "help": "Create a PAT at https://hub.docker.com/settings/security",
    })
}

fn headers(token: &str) -> Vec<(&'static str, String)> {
    vec![
        ("Authorization", format!("Bearer {token}")),
        ("Content-Type", "application/json".to_string()),
    ]
}

/// Map a transport failure onto the upstream `except` dictionaries.
fn transport_error(error: HttpError) -> Value {
    match error {
        HttpError::Timeout => error_object("Request to Docker Hub timed out"),
        HttpError::Network(message) | HttpError::Other(message) => {
            error_object(format!("Docker Hub request failed: {message}"))
        }
    }
}

async fn get_json(
    ctx: &ToolContext,
    token: &str,
    endpoint: &str,
    params: &[(&str, String)],
) -> Value {
    let url = format!("{HUB_API}/{endpoint}");
    let response = match ctx.http.get(&url, params, &headers(token), TIMEOUT).await {
        Ok(response) => response,
        Err(error) => return transport_error(error),
    };
    match response.status {
        401 => error_object("Unauthorized. Check your DOCKER_HUB_TOKEN."),
        404 => error_object("Not found"),
        200 => match serde_json::from_str(&response.body) {
            Ok(value) => value,
            Err(error) => error_object(format!("Docker Hub request failed: {error}")),
        },
        status => error_object(format!(
            "Docker Hub API error {status}: {}",
            truncate(&response.body, 500)
        )),
    }
}

async fn delete_json(ctx: &ToolContext, token: &str, endpoint: &str) -> Value {
    let url = format!("{HUB_API}/{endpoint}");
    let response = match ctx.http.delete(&url, &headers(token), TIMEOUT).await {
        Ok(response) => response,
        Err(error) => return transport_error(error),
    };
    // Parity: upstream checks `204 or not resp.content` *before* `status >= 400`,
    // so an error status with an empty body still reports deletion.
    match response.status {
        401 => error_object("Unauthorized. Check your DOCKER_HUB_TOKEN."),
        404 => error_object("Not found"),
        204 => json!({"status": "deleted"}),
        _ if response.body.is_empty() => json!({"status": "deleted"}),
        status if status >= 400 => error_object(format!(
            "Docker Hub API error {status}: {}",
            truncate(&response.body, 500)
        )),
        _ => serde_json::from_str(&response.body).unwrap_or_else(|_| json!({"status": "deleted"})),
    }
}

fn truncate(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_string();
    }
    text.chars().take(limit).collect()
}

fn string_field(value: &Value, name: &str) -> Value {
    value.get(name).cloned().unwrap_or_else(|| json!(""))
}

fn definition(name: &'static str, description: &'static str, params: Vec<ParamDef>) -> ToolDef {
    ToolDef::new(MODULE, name, description, params)
}

fn handler_search(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let Ok(query) = required_str(&args, "query") else {
            return error_object("query is required");
        };
        if query.is_empty() {
            return error_object("query is required");
        }
        let max_results = optional_i64(&args, "max_results", 25).clamp(1, 100);
        let data = get_json(
            &ctx,
            &token,
            "search/repositories",
            &[
                ("query", query.clone()),
                ("page_size", max_results.to_string()),
            ],
        )
        .await;
        if data.get("error").is_some() {
            return data;
        }
        let results: Vec<Value> = data
            .get("results")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .map(|item| {
                        json!({
                            "repo_name": string_field(item, "repo_name"),
                            "short_description": string_field(item, "short_description"),
                            "star_count": item.get("star_count").cloned().unwrap_or_else(|| json!(0)),
                            "is_official": item.get("is_official").cloned().unwrap_or_else(|| json!(false)),
                            "is_automated": item.get("is_automated").cloned().unwrap_or_else(|| json!(false)),
                            "pull_count": item.get("pull_count").cloned().unwrap_or_else(|| json!(0)),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        json!({"query": query, "results": results})
    })
}

fn handler_list_repos(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let mut namespace = optional_str(&args, "namespace", "");
        if namespace.is_empty() {
            namespace = std::env::var("DOCKER_HUB_USERNAME").unwrap_or_default();
        }
        if namespace.is_empty() {
            return error_object("namespace is required (or set DOCKER_HUB_USERNAME)");
        }
        let max_results = optional_i64(&args, "max_results", 25).clamp(1, 100);
        let data = get_json(
            &ctx,
            &token,
            &format!("repositories/{namespace}"),
            &[("page_size", max_results.to_string())],
        )
        .await;
        if data.get("error").is_some() {
            return data;
        }
        let repos: Vec<Value> = data
            .get("results")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .map(|item| {
                        json!({
                            "name": string_field(item, "name"),
                            "namespace": string_field(item, "namespace"),
                            "description": string_field(item, "description"),
                            "star_count": item.get("star_count").cloned().unwrap_or_else(|| json!(0)),
                            "pull_count": item.get("pull_count").cloned().unwrap_or_else(|| json!(0)),
                            "last_updated": string_field(item, "last_updated"),
                            "is_private": item.get("is_private").cloned().unwrap_or_else(|| json!(false)),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        json!({"namespace": namespace, "repos": repos})
    })
}

fn handler_list_tags(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let Ok(repository) = required_str(&args, "repository") else {
            return error_object("repository is required");
        };
        if repository.is_empty() {
            return error_object("repository is required");
        }
        let max_results = optional_i64(&args, "max_results", 25).clamp(1, 100);
        let data = get_json(
            &ctx,
            &token,
            &format!("repositories/{repository}/tags"),
            &[
                ("page_size", max_results.to_string()),
                ("ordering", "-last_updated".to_string()),
            ],
        )
        .await;
        if data.get("error").is_some() {
            return data;
        }
        let tags: Vec<Value> = data
            .get("results")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .map(|item| {
                        let digest = item
                            .get("images")
                            .and_then(Value::as_array)
                            .and_then(|images| images.first())
                            .map(|image| string_field(image, "digest"))
                            .unwrap_or_else(|| json!(""));
                        json!({
                            "name": string_field(item, "name"),
                            "full_size": item.get("full_size").cloned().unwrap_or_else(|| json!(0)),
                            "last_updated": string_field(item, "last_updated"),
                            "digest": digest,
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        json!({"repository": repository, "tags": tags})
    })
}

fn handler_get_repo(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let Ok(repository) = required_str(&args, "repository") else {
            return error_object("repository is required");
        };
        if repository.is_empty() {
            return error_object("repository is required");
        }
        let data = get_json(&ctx, &token, &format!("repositories/{repository}"), &[]).await;
        if data.get("error").is_some() {
            return data;
        }
        let full_description = data
            .get("full_description")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let full_description = if full_description.chars().count() > 2000 {
            format!("{}...", truncate(&full_description, 2000))
        } else {
            full_description
        };
        json!({
            "name": string_field(&data, "name"),
            "namespace": string_field(&data, "namespace"),
            "description": string_field(&data, "description"),
            "star_count": data.get("star_count").cloned().unwrap_or_else(|| json!(0)),
            "pull_count": data.get("pull_count").cloned().unwrap_or_else(|| json!(0)),
            "last_updated": string_field(&data, "last_updated"),
            "is_private": data.get("is_private").cloned().unwrap_or_else(|| json!(false)),
            "full_description": full_description,
        })
    })
}

fn handler_get_tag_detail(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let (Ok(repository), Ok(tag)) = (
            required_str(&args, "repository"),
            required_str(&args, "tag"),
        ) else {
            return error_object("repository and tag are required");
        };
        if repository.is_empty() || tag.is_empty() {
            return error_object("repository and tag are required");
        }
        let data = get_json(
            &ctx,
            &token,
            &format!("repositories/{repository}/tags/{tag}"),
            &[],
        )
        .await;
        if data.get("error").is_some() {
            return data;
        }
        let images: Vec<Value> = data
            .get("images")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .map(|image| {
                        json!({
                            "architecture": string_field(image, "architecture"),
                            "os": string_field(image, "os"),
                            "size": image.get("size").cloned().unwrap_or_else(|| json!(0)),
                            "digest": string_field(image, "digest"),
                            "status": string_field(image, "status"),
                            "last_pushed": string_field(image, "last_pushed"),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        let name = data
            .get("name")
            .and_then(Value::as_str)
            .map_or_else(|| tag.clone(), str::to_string);
        json!({
            "repository": repository,
            "tag": name,
            "full_size": data.get("full_size").cloned().unwrap_or_else(|| json!(0)),
            "last_updated": string_field(&data, "last_updated"),
            "last_updater_username": string_field(&data, "last_updater_username"),
            "images": images,
            "image_count": images.len(),
        })
    })
}

fn handler_delete_tag(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let (Ok(repository), Ok(tag)) = (
            required_str(&args, "repository"),
            required_str(&args, "tag"),
        ) else {
            return error_object("repository and tag are required");
        };
        if repository.is_empty() || tag.is_empty() {
            return error_object("repository and tag are required");
        }
        let data = delete_json(
            &ctx,
            &token,
            &format!("repositories/{repository}/tags/{tag}"),
        )
        .await;
        if data.get("error").is_some() {
            return data;
        }
        json!({"repository": repository, "tag": tag, "status": "deleted"})
    })
}

fn handler_list_webhooks(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let Ok(repository) = required_str(&args, "repository") else {
            return error_object("repository is required");
        };
        if repository.is_empty() {
            return error_object("repository is required");
        }
        let data = get_json(
            &ctx,
            &token,
            &format!("repositories/{repository}/webhooks"),
            &[],
        )
        .await;
        if data.get("error").is_some() {
            return data;
        }
        let webhooks: Vec<Value> = data
            .get("results")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .map(|webhook| {
                        let hook_urls: Vec<Value> = webhook
                            .get("webhooks")
                            .and_then(Value::as_array)
                            .map(|hooks| {
                                hooks
                                    .iter()
                                    .map(|hook| string_field(hook, "hook_url"))
                                    .collect()
                            })
                            .unwrap_or_default();
                        json!({
                            "id": webhook.get("id").cloned().unwrap_or_else(|| json!("")),
                            "name": string_field(webhook, "name"),
                            "active": webhook.get("active").cloned().unwrap_or_else(|| json!(false)),
                            "expect_final_callback": webhook
                                .get("expect_final_callback")
                                .cloned()
                                .unwrap_or_else(|| json!(false)),
                            "hook_urls": hook_urls,
                            "created_at": string_field(webhook, "created_date"),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        json!({
            "repository": repository,
            "webhooks": webhooks,
            "count": webhooks.len(),
        })
    })
}

/// Every tool in this module.
pub fn tools() -> Vec<RegisteredTool> {
    vec![
        RegisteredTool::new(
            definition(
                "docker_hub_search",
                "Search Docker Hub for repositories.",
                vec![
                    ParamDef::required("query", "string"),
                    ParamDef::optional("max_results", "integer", json!(25)),
                ],
            ),
            handler_search,
        ),
        RegisteredTool::new(
            definition(
                "docker_hub_list_repos",
                "List repositories for a Docker Hub user or organization.",
                vec![
                    ParamDef::optional("namespace", "string", json!("")),
                    ParamDef::optional("max_results", "integer", json!(25)),
                ],
            ),
            handler_list_repos,
        ),
        RegisteredTool::new(
            definition(
                "docker_hub_list_tags",
                "List tags for a Docker Hub repository.",
                vec![
                    ParamDef::required("repository", "string"),
                    ParamDef::optional("max_results", "integer", json!(25)),
                ],
            ),
            handler_list_tags,
        ),
        RegisteredTool::new(
            definition(
                "docker_hub_get_repo",
                "Get detailed information about a Docker Hub repository.",
                vec![ParamDef::required("repository", "string")],
            ),
            handler_get_repo,
        ),
        RegisteredTool::new(
            definition(
                "docker_hub_get_tag_detail",
                "Get detailed information about a specific image tag.",
                vec![
                    ParamDef::required("repository", "string"),
                    ParamDef::required("tag", "string"),
                ],
            ),
            handler_get_tag_detail,
        ),
        RegisteredTool::new(
            definition(
                "docker_hub_delete_tag",
                "Delete a specific tag from a Docker Hub repository.",
                vec![
                    ParamDef::required("repository", "string"),
                    ParamDef::required("tag", "string"),
                ],
            ),
            handler_delete_tag,
        ),
        RegisteredTool::new(
            definition(
                "docker_hub_list_webhooks",
                "List webhooks configured for a Docker Hub repository.",
                vec![ParamDef::required("repository", "string")],
            ),
            handler_list_webhooks,
        ),
    ]
}
