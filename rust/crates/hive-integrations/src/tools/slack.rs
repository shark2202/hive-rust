//! Slack Web API (51 actions).
//!
//! Trace: TOOL-05. Upstream:
//! `tools/src/aden_tools/tools/slack_tool/slack_tool.py`. Credentials:
//! `tools/src/aden_tools/credentials/slack.py` (`slack` -> `SLACK_BOT_TOKEN`,
//! `slack_user` -> `SLACK_USER_TOKEN`). Contract:
//! `contracts/integration-tools.json` module `slack_tool`.
//!
//! Parity: every action calls `https://slack.com/api` with the upstream
//! headers (`Authorization: Bearer <token>` and
//! `Content-Type: application/json; charset=utf-8`), a 30 s timeout (the raw
//! upload step uses 60 s), JSON bodies in upstream insertion order, query
//! parameters in upstream insertion order with `limit` clamped to 1000 (100
//! for `search.messages` and `files.list`), booleans rendered as `true`, and
//! the upstream projection of every response (including `.get(...)` defaults).
//!
//! The Slack envelope is handled exactly like `_handle_response`: a non-200
//! status returns `{"error": "HTTP error <status>: <body>"}`; `ok` must be
//! truthy; otherwise the friendly message table produces
//! `{"error": ..., "error_code": ...}`. `search.messages` additionally gets
//! the upstream `not_allowed_token_type` hint. `slack_trigger_workflow` uses
//! no headers (upstream `httpx.post(webhook_url, json=...)`) and reports
//! `{"error": "Workflow trigger failed: <status>"}` for non-200 statuses.
//! Transport failures become the upstream `Request timed out` /
//! `Network error: <message>` objects with the bot/user token (and the
//! workflow webhook URL) redacted (R-018).
//!
//! Known differences: the `account` parameter is accepted but not routed — the
//! credential adapter exposes only `get(name)`, so the `slack` credential is
//! used for every account (as in `github_tool`); an undecodable success body
//! returns `{"error": "Invalid JSON response: <body>"}` instead of raising an
//! uncaught `JSONDecodeError`; library-generated messages (invalid blocks /
//! payload JSON) carry the serde message rather than Python's precise
//! `JSONDecodeError` text (R-036); nested `topic`/`purpose` values that are not
//! objects fall back to the upstream empty-string defaults instead of raising
//! `AttributeError`.

use std::time::Duration;

use serde_json::{Map, Value, json};

use crate::catalog::{
    ParamDef, RegisteredTool, ToolContext, ToolDef, error_object, optional_bool, optional_i64,
    optional_str, required_str,
};
use crate::http::{HttpError, HttpMethod, HttpRequest, HttpResponse};
use crate::tools::ToolFuture;

/// Upstream module name.
pub const MODULE: &str = "slack_tool";
/// Slack Web API root.
pub const API_BASE: &str = "https://slack.com/api";
/// Upstream request timeout (`httpx` calls with `timeout=30.0`).
pub const TIMEOUT: Duration = Duration::from_secs(30);
/// Raw file-upload step timeout (`httpx.post(upload_url, ..., timeout=60.0)`).
pub const UPLOAD_TIMEOUT: Duration = Duration::from_secs(60);
/// Credential-store key for the bot token.
pub const CREDENTIAL_NAME: &str = "slack";
/// Credential-store key for the user token (search / profile APIs).
pub const USER_CREDENTIAL_NAME: &str = "slack_user";
/// Environment variable backing the bot token.
pub const ENV_VAR: &str = "SLACK_BOT_TOKEN";
/// Environment variable backing the user token.
pub const USER_ENV_VAR: &str = "SLACK_USER_TOKEN";
/// The user-token search hint added on `not_allowed_token_type`.
pub const SEARCH_TOKEN_HINT: &str =
    "Search requires User Token (xoxp-). Set SLACK_USER_TOKEN env var.";
/// The follow-up help entry added with [`SEARCH_TOKEN_HINT`].
pub const SEARCH_TOKEN_HELP: &str = "Get user token from Slack App > OAuth > User OAuth Token";

// ---------------------------------------------------------------------------
// Credentials
// ---------------------------------------------------------------------------

/// Bot token: credential adapter first, environment fallback.
///
/// An explicit empty adapter value means "not configured" and does not fall
/// through to the environment (the overwritten token keeps tests hermetic).
fn bot_token(ctx: &ToolContext) -> Option<String> {
    match ctx.credentials.get(CREDENTIAL_NAME) {
        Some(value) => (!value.is_empty()).then_some(value),
        None => std::env::var(ENV_VAR)
            .ok()
            .filter(|value| !value.is_empty()),
    }
}

/// User token used by `search.messages` and `users.profile.set`.
fn user_token(ctx: &ToolContext) -> Option<String> {
    match ctx.credentials.get(USER_CREDENTIAL_NAME) {
        Some(value) => (!value.is_empty()).then_some(value),
        None => std::env::var(USER_ENV_VAR)
            .ok()
            .filter(|value| !value.is_empty()),
    }
}

/// Resolve the client credentials, or `None` when the bot token is missing.
fn credentials(ctx: &ToolContext) -> Option<(String, Option<String>)> {
    let token = bot_token(ctx)?;
    Some((token, user_token(ctx)))
}

fn auth_error() -> Value {
    json!({
        "error": "Slack credentials not configured",
        "help": "Set SLACK_BOT_TOKEN environment variable or configure via credential store",
    })
}

/// The effective header token: user token when available, bot token otherwise.
fn effective_token<'a>(token: &'a str, user_token: &'a Option<String>, use_user: bool) -> &'a str {
    if use_user {
        user_token.as_deref().unwrap_or(token)
    } else {
        token
    }
}

/// Secrets redacted from surfaced transport messages (R-018).
fn secrets<'a>(token: &'a str, user_token: &'a Option<String>) -> Vec<&'a str> {
    let mut values = vec![token];
    if let Some(user) = user_token {
        values.push(user.as_str());
    }
    values
}

// ---------------------------------------------------------------------------
// JSON / Python-semantics helpers
// ---------------------------------------------------------------------------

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

/// Optional string forwarded only when Python's `if value:` holds.
fn optional_truthy_string(args: &Map<String, Value>, name: &str) -> Option<String> {
    match args.get(name) {
        Some(Value::String(value)) if !value.is_empty() => Some(value.clone()),
        Some(Value::String(_)) | None | Some(Value::Null) => None,
        Some(other) => Some(other.to_string()),
    }
}

/// Required integer argument (`post_at`).
fn required_integer(args: &Map<String, Value>, name: &str) -> Result<i64, Value> {
    match args.get(name) {
        Some(Value::Number(number)) => number
            .as_i64()
            .or_else(|| number.as_f64().map(|value| value as i64))
            .ok_or_else(|| error_object(format!("Invalid integer for '{name}'"))),
        Some(Value::String(text)) => text
            .parse()
            .map_err(|_| error_object(format!("Invalid integer for '{name}'"))),
        _ => Err(error_object(format!("Missing required argument: '{name}'"))),
    }
}

/// Python `value.get(key, default)`.
fn get_or(value: &Value, key: &str, default: Value) -> Value {
    value.get(key).cloned().unwrap_or(default)
}

/// Python `value.get(outer, {}).get(inner, default)`.
fn nested_or(value: &Value, outer: &str, inner: &str, default: Value) -> Value {
    value
        .get(outer)
        .and_then(|container| container.get(inner))
        .cloned()
        .unwrap_or(default)
}

/// Python `value.get(key, [])`.
fn array_or(value: &Value, key: &str) -> Vec<Value> {
    value
        .get(key)
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

/// Render a JSON value the way an upstream f-string would for the string
/// values these APIs return.
fn python_str(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null => "None".to_string(),
        other => other.to_string(),
    }
}

/// Python `value > 0` for the numeric `reply_count` field.
fn is_positive(value: &Value) -> bool {
    match value {
        Value::Number(number) => number.as_i64().map_or_else(
            || number.as_f64().is_some_and(|value| value > 0.0),
            |value| value > 0,
        ),
        _ => false,
    }
}

/// Python `int(time.time())`.
fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs() as i64)
}

fn json_headers(token: &str) -> Vec<(String, String)> {
    vec![
        ("Authorization".to_string(), format!("Bearer {token}")),
        (
            "Content-Type".to_string(),
            "application/json; charset=utf-8".to_string(),
        ),
    ]
}

fn query_pairs(query: Vec<(&str, String)>) -> Vec<(String, String)> {
    query
        .into_iter()
        .map(|(name, value)| (name.to_string(), value))
        .collect()
}

fn build_get(token: &str, path: &str, query: Vec<(&str, String)>) -> HttpRequest {
    HttpRequest {
        method: HttpMethod::Get,
        url: format!("{API_BASE}{path}"),
        query: query_pairs(query),
        headers: json_headers(token),
        body: None,
        timeout: TIMEOUT,
        follow_redirects: false,
    }
}

fn build_post(token: &str, path: &str, body: &str) -> HttpRequest {
    HttpRequest {
        method: HttpMethod::Post,
        url: format!("{API_BASE}{path}"),
        query: Vec::new(),
        headers: json_headers(token),
        body: Some(body.to_string()),
        timeout: TIMEOUT,
        follow_redirects: false,
    }
}

// ---------------------------------------------------------------------------
// Response handling
// ---------------------------------------------------------------------------

/// Upstream `_handle_response`.
fn handle_response(status: u16, body: &str) -> Value {
    if status != 200 {
        return error_object(format!("HTTP error {status}: {body}"));
    }
    let Ok(data) = serde_json::from_str::<Value>(body) else {
        // Upstream raises JSONDecodeError; the port reports it (R-021).
        return error_object(format!("Invalid JSON response: {body}"));
    };
    let ok = data.get("ok").is_some_and(is_truthy);
    if !ok {
        let error_code = data
            .get("error")
            .map_or_else(|| "unknown_error".to_string(), python_str);
        let message = match error_code.as_str() {
            "invalid_auth" => "Invalid Slack bot token".to_string(),
            "token_revoked" => "Slack bot token has been revoked".to_string(),
            "channel_not_found" => "Channel not found or bot is not a member".to_string(),
            "not_in_channel" => "Bot is not a member of this channel".to_string(),
            "is_archived" => "Channel is archived".to_string(),
            "msg_too_long" => "Message text is too long".to_string(),
            "ratelimited" => "Rate limit exceeded. Try again later.".to_string(),
            "missing_scope" => {
                let needed = data
                    .get("needed")
                    .map_or_else(|| "unknown".to_string(), python_str);
                format!("Missing required scope: {needed}")
            }
            _ => format!("Slack API error: {error_code}"),
        };
        return json!({"error": message, "error_code": error_code});
    }
    data
}

/// Map a transport failure with secret redaction (R-018).
fn transport_error(error: HttpError, secrets: &[&str]) -> Value {
    match error {
        HttpError::Timeout => error_object("Request timed out"),
        HttpError::Network(message) | HttpError::Other(message) => {
            let mut message = message;
            for secret in secrets.iter().filter(|value| !value.is_empty()) {
                message = message.replace(secret, "[REDACTED]");
            }
            if message.contains("Authorization") || message.contains("Bearer") {
                return error_object("Network error occurred");
            }
            error_object(format!("Network error: {message}"))
        }
    }
}

/// Send one Slack call, decode the envelope.
async fn send_value(ctx: &ToolContext, request: HttpRequest, secrets: &[&str]) -> Value {
    match ctx.http.send(request).await {
        Ok(response) => handle_response(response.status, &response.body),
        Err(error) => transport_error(error, secrets),
    }
}

/// Send one call without envelope decoding (raw upload step).
async fn send_raw(
    ctx: &ToolContext,
    request: HttpRequest,
    secrets: &[&str],
) -> Result<HttpResponse, Value> {
    ctx.http
        .send(request)
        .await
        .map_err(|error| transport_error(error, secrets))
}

// ---------------------------------------------------------------------------
// Messages
// ---------------------------------------------------------------------------

fn handler_send_message(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some((token, user_token)) = credentials(&ctx) else {
            return auth_error();
        };
        let Ok(channel) = required_str(&args, "channel") else {
            return error_object("Missing required argument: 'channel'");
        };
        let Ok(text) = required_str(&args, "text") else {
            return error_object("Missing required argument: 'text'");
        };
        let mut body = Map::new();
        body.insert("channel".to_string(), json!(channel));
        body.insert("text".to_string(), json!(text));
        if let Some(thread_ts) = optional_truthy_string(&args, "thread_ts") {
            body.insert("thread_ts".to_string(), json!(thread_ts));
        }
        let redactions = secrets(&token, &user_token);
        let result = send_value(
            &ctx,
            build_post(
                &token,
                "/chat.postMessage",
                &Value::Object(body).to_string(),
            ),
            &redactions,
        )
        .await;
        if result.get("error").is_some() {
            return result;
        }
        json!({
            "success": true,
            "channel": get_or(&result, "channel", Value::Null),
            "ts": get_or(&result, "ts", Value::Null),
            "message": get_or(&result, "message", json!({})),
        })
    })
}

// ---------------------------------------------------------------------------
// Channels
// ---------------------------------------------------------------------------

fn handler_list_channels(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some((token, user_token)) = credentials(&ctx) else {
            return auth_error();
        };
        let types = optional_str(&args, "types", "public_channel,private_channel");
        let limit = optional_i64(&args, "limit", 100).min(1000);
        let redactions = secrets(&token, &user_token);
        let result = send_value(
            &ctx,
            build_get(
                &token,
                "/conversations.list",
                vec![
                    ("types", types),
                    ("limit", limit.to_string()),
                    ("exclude_archived", "true".to_string()),
                ],
            ),
            &redactions,
        )
        .await;
        if result.get("error").is_some() {
            return result;
        }
        let channels: Vec<Value> = array_or(&result, "channels")
            .iter()
            .map(|channel| {
                json!({
                    "id": get_or(channel, "id", Value::Null),
                    "name": get_or(channel, "name", Value::Null),
                    "is_private": get_or(channel, "is_private", json!(false)),
                    "num_members": get_or(channel, "num_members", json!(0)),
                    "topic": nested_or(channel, "topic", "value", json!("")),
                })
            })
            .collect();
        json!({"success": true, "channels": channels, "count": channels.len()})
    })
}

// ---------------------------------------------------------------------------
// History
// ---------------------------------------------------------------------------

fn handler_get_channel_history(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some((token, user_token)) = credentials(&ctx) else {
            return auth_error();
        };
        let Ok(channel) = required_str(&args, "channel") else {
            return error_object("Missing required argument: 'channel'");
        };
        let limit = optional_i64(&args, "limit", 20).min(1000);
        let redactions = secrets(&token, &user_token);
        let result = send_value(
            &ctx,
            build_get(
                &token,
                "/conversations.history",
                vec![("channel", channel), ("limit", limit.to_string())],
            ),
            &redactions,
        )
        .await;
        if result.get("error").is_some() {
            return result;
        }
        let messages: Vec<Value> = array_or(&result, "messages")
            .iter()
            .map(|message| {
                json!({
                    "ts": get_or(message, "ts", Value::Null),
                    "user": get_or(message, "user", Value::Null),
                    "text": get_or(message, "text", Value::Null),
                    "type": get_or(message, "type", Value::Null),
                    "thread_ts": get_or(message, "thread_ts", Value::Null),
                })
            })
            .collect();
        json!({"success": true, "messages": messages, "count": messages.len()})
    })
}

// ---------------------------------------------------------------------------
// Reactions
// ---------------------------------------------------------------------------

fn handler_add_reaction(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some((token, user_token)) = credentials(&ctx) else {
            return auth_error();
        };
        let Ok(channel) = required_str(&args, "channel") else {
            return error_object("Missing required argument: 'channel'");
        };
        let Ok(timestamp) = required_str(&args, "timestamp") else {
            return error_object("Missing required argument: 'timestamp'");
        };
        let Ok(emoji) = required_str(&args, "emoji") else {
            return error_object("Missing required argument: 'emoji'");
        };
        let body = json!({
            "channel": channel,
            "timestamp": timestamp,
            "name": emoji.trim_matches(':'),
        });
        let redactions = secrets(&token, &user_token);
        let result = send_value(
            &ctx,
            build_post(&token, "/reactions.add", &body.to_string()),
            &redactions,
        )
        .await;
        if result.get("error").is_some() {
            return result;
        }
        json!({"success": true})
    })
}

// ---------------------------------------------------------------------------
// Users
// ---------------------------------------------------------------------------

fn handler_get_user_info(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some((token, user_token)) = credentials(&ctx) else {
            return auth_error();
        };
        let Ok(user_id) = required_str(&args, "user_id") else {
            return error_object("Missing required argument: 'user_id'");
        };
        let redactions = secrets(&token, &user_token);
        let result = send_value(
            &ctx,
            build_get(&token, "/users.info", vec![("user", user_id)]),
            &redactions,
        )
        .await;
        if result.get("error").is_some() {
            return result;
        }
        let user = get_or(&result, "user", json!({}));
        let profile = get_or(&user, "profile", json!({}));
        json!({
            "success": true,
            "user": {
                "id": get_or(&user, "id", Value::Null),
                "name": get_or(&user, "name", Value::Null),
                "real_name": get_or(&user, "real_name", Value::Null),
                "email": get_or(&profile, "email", Value::Null),
                "title": get_or(&profile, "title", Value::Null),
                "is_admin": get_or(&user, "is_admin", json!(false)),
                "is_bot": get_or(&user, "is_bot", json!(false)),
                "tz": get_or(&user, "tz", Value::Null),
            },
        })
    })
}

// ---------------------------------------------------------------------------
// Update / delete messages
// ---------------------------------------------------------------------------

fn handler_update_message(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some((token, user_token)) = credentials(&ctx) else {
            return auth_error();
        };
        let Ok(channel) = required_str(&args, "channel") else {
            return error_object("Missing required argument: 'channel'");
        };
        let Ok(ts) = required_str(&args, "ts") else {
            return error_object("Missing required argument: 'ts'");
        };
        let Ok(text) = required_str(&args, "text") else {
            return error_object("Missing required argument: 'text'");
        };
        let body = json!({"channel": channel, "ts": ts, "text": text});
        let redactions = secrets(&token, &user_token);
        let result = send_value(
            &ctx,
            build_post(&token, "/chat.update", &body.to_string()),
            &redactions,
        )
        .await;
        if result.get("error").is_some() {
            return result;
        }
        json!({
            "success": true,
            "channel": get_or(&result, "channel", Value::Null),
            "ts": get_or(&result, "ts", Value::Null),
        })
    })
}

fn handler_delete_message(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some((token, user_token)) = credentials(&ctx) else {
            return auth_error();
        };
        let Ok(channel) = required_str(&args, "channel") else {
            return error_object("Missing required argument: 'channel'");
        };
        let Ok(ts) = required_str(&args, "ts") else {
            return error_object("Missing required argument: 'ts'");
        };
        let body = json!({"channel": channel, "ts": ts});
        let redactions = secrets(&token, &user_token);
        let result = send_value(
            &ctx,
            build_post(&token, "/chat.delete", &body.to_string()),
            &redactions,
        )
        .await;
        if result.get("error").is_some() {
            return result;
        }
        json!({"success": true})
    })
}

// ---------------------------------------------------------------------------
// Scheduled messages
// ---------------------------------------------------------------------------

fn handler_schedule_message(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some((token, user_token)) = credentials(&ctx) else {
            return auth_error();
        };
        let Ok(channel) = required_str(&args, "channel") else {
            return error_object("Missing required argument: 'channel'");
        };
        let Ok(text) = required_str(&args, "text") else {
            return error_object("Missing required argument: 'text'");
        };
        let Ok(post_at) = required_integer(&args, "post_at") else {
            return error_object("Missing required argument: 'post_at'");
        };
        let mut body = Map::new();
        body.insert("channel".to_string(), json!(channel));
        body.insert("text".to_string(), json!(text));
        body.insert("post_at".to_string(), json!(post_at));
        if let Some(thread_ts) = optional_truthy_string(&args, "thread_ts") {
            body.insert("thread_ts".to_string(), json!(thread_ts));
        }
        let redactions = secrets(&token, &user_token);
        let result = send_value(
            &ctx,
            build_post(
                &token,
                "/chat.scheduleMessage",
                &Value::Object(body).to_string(),
            ),
            &redactions,
        )
        .await;
        if result.get("error").is_some() {
            return result;
        }
        json!({
            "success": true,
            "scheduled_message_id": get_or(&result, "scheduled_message_id", Value::Null),
            "post_at": get_or(&result, "post_at", Value::Null),
        })
    })
}

// ---------------------------------------------------------------------------
// Channel management
// ---------------------------------------------------------------------------

fn handler_create_channel(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some((token, user_token)) = credentials(&ctx) else {
            return auth_error();
        };
        let Ok(name) = required_str(&args, "name") else {
            return error_object("Missing required argument: 'name'");
        };
        let is_private = optional_bool(&args, "is_private", false);
        let body = json!({"name": name, "is_private": is_private});
        let redactions = secrets(&token, &user_token);
        let result = send_value(
            &ctx,
            build_post(&token, "/conversations.create", &body.to_string()),
            &redactions,
        )
        .await;
        if result.get("error").is_some() {
            return result;
        }
        let channel = get_or(&result, "channel", json!({}));
        json!({
            "success": true,
            "channel": {
                "id": get_or(&channel, "id", Value::Null),
                "name": get_or(&channel, "name", Value::Null),
                "is_private": get_or(&channel, "is_private", json!(false)),
            },
        })
    })
}

fn handler_archive_channel(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some((token, user_token)) = credentials(&ctx) else {
            return auth_error();
        };
        let Ok(channel) = required_str(&args, "channel") else {
            return error_object("Missing required argument: 'channel'");
        };
        let body = json!({"channel": channel});
        let redactions = secrets(&token, &user_token);
        let result = send_value(
            &ctx,
            build_post(&token, "/conversations.archive", &body.to_string()),
            &redactions,
        )
        .await;
        if result.get("error").is_some() {
            return result;
        }
        json!({"success": true})
    })
}

fn handler_invite_to_channel(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some((token, user_token)) = credentials(&ctx) else {
            return auth_error();
        };
        let Ok(channel) = required_str(&args, "channel") else {
            return error_object("Missing required argument: 'channel'");
        };
        let Ok(user_ids) = required_str(&args, "user_ids") else {
            return error_object("Missing required argument: 'user_ids'");
        };
        let body = json!({"channel": channel, "users": user_ids});
        let redactions = secrets(&token, &user_token);
        let result = send_value(
            &ctx,
            build_post(&token, "/conversations.invite", &body.to_string()),
            &redactions,
        )
        .await;
        if result.get("error").is_some() {
            return result;
        }
        json!({"success": true})
    })
}

fn handler_set_channel_topic(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some((token, user_token)) = credentials(&ctx) else {
            return auth_error();
        };
        let Ok(channel) = required_str(&args, "channel") else {
            return error_object("Missing required argument: 'channel'");
        };
        let Ok(topic) = required_str(&args, "topic") else {
            return error_object("Missing required argument: 'topic'");
        };
        let body = json!({"channel": channel, "topic": topic});
        let redactions = secrets(&token, &user_token);
        let result = send_value(
            &ctx,
            build_post(&token, "/conversations.setTopic", &body.to_string()),
            &redactions,
        )
        .await;
        if result.get("error").is_some() {
            return result;
        }
        json!({"success": true, "topic": get_or(&result, "topic", Value::Null)})
    })
}

// ---------------------------------------------------------------------------
// Remove reaction / list users
// ---------------------------------------------------------------------------

fn handler_remove_reaction(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some((token, user_token)) = credentials(&ctx) else {
            return auth_error();
        };
        let Ok(channel) = required_str(&args, "channel") else {
            return error_object("Missing required argument: 'channel'");
        };
        let Ok(timestamp) = required_str(&args, "timestamp") else {
            return error_object("Missing required argument: 'timestamp'");
        };
        let Ok(emoji) = required_str(&args, "emoji") else {
            return error_object("Missing required argument: 'emoji'");
        };
        let body = json!({
            "channel": channel,
            "timestamp": timestamp,
            "name": emoji.trim_matches(':'),
        });
        let redactions = secrets(&token, &user_token);
        let result = send_value(
            &ctx,
            build_post(&token, "/reactions.remove", &body.to_string()),
            &redactions,
        )
        .await;
        if result.get("error").is_some() {
            return result;
        }
        json!({"success": true})
    })
}

fn handler_list_users(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some((token, user_token)) = credentials(&ctx) else {
            return auth_error();
        };
        let limit = optional_i64(&args, "limit", 100).min(1000);
        let redactions = secrets(&token, &user_token);
        let result = send_value(
            &ctx,
            build_get(&token, "/users.list", vec![("limit", limit.to_string())]),
            &redactions,
        )
        .await;
        if result.get("error").is_some() {
            return result;
        }
        let users: Vec<Value> = array_or(&result, "members")
            .iter()
            .filter(|member| !is_truthy(&get_or(member, "deleted", json!(false))))
            .map(|member| {
                json!({
                    "id": get_or(member, "id", Value::Null),
                    "name": get_or(member, "name", Value::Null),
                    "real_name": get_or(member, "real_name", Value::Null),
                    "is_admin": get_or(member, "is_admin", json!(false)),
                    "is_bot": get_or(member, "is_bot", json!(false)),
                })
            })
            .collect();
        json!({"success": true, "users": users, "count": users.len()})
    })
}

// ---------------------------------------------------------------------------
// Files
// ---------------------------------------------------------------------------

fn handler_upload_file(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some((token, user_token)) = credentials(&ctx) else {
            return auth_error();
        };
        let Ok(channel) = required_str(&args, "channel") else {
            return error_object("Missing required argument: 'channel'");
        };
        let Ok(content) = required_str(&args, "content") else {
            return error_object("Missing required argument: 'content'");
        };
        let Ok(filename) = required_str(&args, "filename") else {
            return error_object("Missing required argument: 'filename'");
        };
        let title = optional_truthy_string(&args, "title");
        let comment = optional_truthy_string(&args, "comment");
        let redactions = secrets(&token, &user_token);
        let length = content.len();

        let url_result = send_value(
            &ctx,
            build_get(
                &token,
                "/files.getUploadURLExternal",
                vec![
                    ("filename", filename.clone()),
                    ("length", length.to_string()),
                ],
            ),
            &redactions,
        )
        .await;
        if url_result.get("error").is_some() {
            return url_result;
        }
        let upload_url = url_result
            .get("upload_url")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let file_id = url_result
            .get("file_id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        if upload_url.is_empty() || file_id.is_empty() {
            return error_object("Failed to get upload URL from Slack");
        }

        let upload_request = HttpRequest {
            method: HttpMethod::Post,
            url: upload_url,
            query: Vec::new(),
            headers: vec![(
                "Content-Type".to_string(),
                "application/octet-stream".to_string(),
            )],
            body: Some(content),
            timeout: UPLOAD_TIMEOUT,
            follow_redirects: false,
        };
        match send_raw(&ctx, upload_request, &redactions).await {
            Ok(response) if response.status == 200 => {}
            Ok(response) => {
                return error_object(format!("File upload failed: {}", response.status));
            }
            Err(error) => return error,
        }

        let mut complete_body = Map::new();
        complete_body.insert(
            "files".to_string(),
            json!([{
                "id": file_id,
                "title": title.clone().unwrap_or_else(|| filename.clone()),
            }]),
        );
        if !channel.is_empty() {
            complete_body.insert("channel_id".to_string(), json!(channel));
        }
        if let Some(initial_comment) = comment {
            complete_body.insert("initial_comment".to_string(), json!(initial_comment));
        }
        let result = send_value(
            &ctx,
            build_post(
                &token,
                "/files.completeUploadExternal",
                &Value::Object(complete_body).to_string(),
            ),
            &redactions,
        )
        .await;
        if result.get("error").is_some() {
            return result;
        }
        let files = array_or(&result, "files");
        let file_info = files.first().cloned().unwrap_or(json!({}));
        json!({
            "success": true,
            "file": {
                "id": get_or(&file_info, "id", Value::Null),
                "name": get_or(&file_info, "name", Value::Null),
                "title": get_or(&file_info, "title", Value::Null),
                "permalink": get_or(&file_info, "permalink", Value::Null),
            },
        })
    })
}

// ---------------------------------------------------------------------------
// Search
// ---------------------------------------------------------------------------

fn handler_search_messages(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some((token, user_token)) = credentials(&ctx) else {
            return auth_error();
        };
        let Ok(query) = required_str(&args, "query") else {
            return error_object("Missing required argument: 'query'");
        };
        let count = optional_i64(&args, "count", 20).min(100);
        let header_token = effective_token(&token, &user_token, true).to_string();
        let redactions = secrets(&token, &user_token);
        let mut result = send_value(
            &ctx,
            build_get(
                &header_token,
                "/search.messages",
                vec![
                    ("query", query),
                    ("count", count.to_string()),
                    ("sort", "timestamp".to_string()),
                    ("sort_dir", "desc".to_string()),
                ],
            ),
            &redactions,
        )
        .await;
        if result
            .get("error_code")
            .and_then(Value::as_str)
            .is_some_and(|code| code == "not_allowed_token_type")
            && let Value::Object(map) = &mut result
        {
            map.insert("error".to_string(), json!(SEARCH_TOKEN_HINT));
            map.insert("help".to_string(), json!(SEARCH_TOKEN_HELP));
        }
        if result.get("error").is_some() {
            return result;
        }
        let messages = get_or(&result, "messages", json!({}));
        let matches = array_or(&messages, "matches");
        let projected: Vec<Value> = matches
            .iter()
            .map(|message| {
                json!({
                    "text": get_or(message, "text", Value::Null),
                    "user": get_or(message, "user", Value::Null),
                    "channel": nested_or(message, "channel", "name", Value::Null),
                    "ts": get_or(message, "ts", Value::Null),
                    "permalink": get_or(message, "permalink", Value::Null),
                })
            })
            .collect();
        json!({
            "success": true,
            "total": get_or(&messages, "total", json!(0)),
            "messages": projected,
        })
    })
}

// ---------------------------------------------------------------------------
// Threads
// ---------------------------------------------------------------------------

fn handler_get_thread_replies(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some((token, user_token)) = credentials(&ctx) else {
            return auth_error();
        };
        let Ok(channel) = required_str(&args, "channel") else {
            return error_object("Missing required argument: 'channel'");
        };
        let Ok(thread_ts) = required_str(&args, "thread_ts") else {
            return error_object("Missing required argument: 'thread_ts'");
        };
        let limit = optional_i64(&args, "limit", 50).min(1000);
        let redactions = secrets(&token, &user_token);
        let result = send_value(
            &ctx,
            build_get(
                &token,
                "/conversations.replies",
                vec![
                    ("channel", channel),
                    ("ts", thread_ts),
                    ("limit", limit.to_string()),
                ],
            ),
            &redactions,
        )
        .await;
        if result.get("error").is_some() {
            return result;
        }
        let messages: Vec<Value> = array_or(&result, "messages")
            .iter()
            .map(|message| {
                json!({
                    "ts": get_or(message, "ts", Value::Null),
                    "user": get_or(message, "user", Value::Null),
                    "text": get_or(message, "text", Value::Null),
                })
            })
            .collect();
        json!({"success": true, "messages": messages, "count": messages.len()})
    })
}

// ---------------------------------------------------------------------------
// Pins
// ---------------------------------------------------------------------------

fn handler_pin_message(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some((token, user_token)) = credentials(&ctx) else {
            return auth_error();
        };
        let Ok(channel) = required_str(&args, "channel") else {
            return error_object("Missing required argument: 'channel'");
        };
        let Ok(timestamp) = required_str(&args, "timestamp") else {
            return error_object("Missing required argument: 'timestamp'");
        };
        let body = json!({"channel": channel, "timestamp": timestamp});
        let redactions = secrets(&token, &user_token);
        let result = send_value(
            &ctx,
            build_post(&token, "/pins.add", &body.to_string()),
            &redactions,
        )
        .await;
        if result.get("error").is_some() {
            return result;
        }
        json!({"success": true})
    })
}

fn handler_unpin_message(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some((token, user_token)) = credentials(&ctx) else {
            return auth_error();
        };
        let Ok(channel) = required_str(&args, "channel") else {
            return error_object("Missing required argument: 'channel'");
        };
        let Ok(timestamp) = required_str(&args, "timestamp") else {
            return error_object("Missing required argument: 'timestamp'");
        };
        let body = json!({"channel": channel, "timestamp": timestamp});
        let redactions = secrets(&token, &user_token);
        let result = send_value(
            &ctx,
            build_post(&token, "/pins.remove", &body.to_string()),
            &redactions,
        )
        .await;
        if result.get("error").is_some() {
            return result;
        }
        json!({"success": true})
    })
}

fn handler_list_pins(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some((token, user_token)) = credentials(&ctx) else {
            return auth_error();
        };
        let Ok(channel) = required_str(&args, "channel") else {
            return error_object("Missing required argument: 'channel'");
        };
        let redactions = secrets(&token, &user_token);
        let result = send_value(
            &ctx,
            build_get(&token, "/pins.list", vec![("channel", channel)]),
            &redactions,
        )
        .await;
        if result.get("error").is_some() {
            return result;
        }
        let items = array_or(&result, "items");
        let pins: Vec<Value> = items
            .iter()
            .map(|item| {
                json!({
                    "type": get_or(item, "type", Value::Null),
                    "created": get_or(item, "created", Value::Null),
                    "message": nested_or(item, "message", "text", Value::Null),
                })
            })
            .collect();
        json!({"success": true, "pins": pins, "count": items.len()})
    })
}

// ---------------------------------------------------------------------------
// Bookmarks
// ---------------------------------------------------------------------------

fn handler_add_bookmark(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some((token, user_token)) = credentials(&ctx) else {
            return auth_error();
        };
        let Ok(channel) = required_str(&args, "channel") else {
            return error_object("Missing required argument: 'channel'");
        };
        let Ok(title) = required_str(&args, "title") else {
            return error_object("Missing required argument: 'title'");
        };
        let Ok(link) = required_str(&args, "link") else {
            return error_object("Missing required argument: 'link'");
        };
        let mut body = Map::new();
        body.insert("channel_id".to_string(), json!(channel));
        body.insert("title".to_string(), json!(title));
        body.insert("type".to_string(), json!("link"));
        body.insert("link".to_string(), json!(link));
        if let Some(emoji) = optional_truthy_string(&args, "emoji") {
            body.insert("emoji".to_string(), json!(emoji));
        }
        let redactions = secrets(&token, &user_token);
        let result = send_value(
            &ctx,
            build_post(&token, "/bookmarks.add", &Value::Object(body).to_string()),
            &redactions,
        )
        .await;
        if result.get("error").is_some() {
            return result;
        }
        let bookmark = get_or(&result, "bookmark", json!({}));
        json!({
            "success": true,
            "bookmark": {
                "id": get_or(&bookmark, "id", Value::Null),
                "title": get_or(&bookmark, "title", Value::Null),
                "link": get_or(&bookmark, "link", Value::Null),
            },
        })
    })
}

// ---------------------------------------------------------------------------
// Scheduled message management
// ---------------------------------------------------------------------------

fn handler_list_scheduled_messages(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some((token, user_token)) = credentials(&ctx) else {
            return auth_error();
        };
        let mut body = Map::new();
        if let Some(channel) = optional_truthy_string(&args, "channel") {
            body.insert("channel".to_string(), json!(channel));
        }
        let redactions = secrets(&token, &user_token);
        let result = send_value(
            &ctx,
            build_post(
                &token,
                "/chat.scheduledMessages.list",
                &Value::Object(body).to_string(),
            ),
            &redactions,
        )
        .await;
        if result.get("error").is_some() {
            return result;
        }
        let messages = array_or(&result, "scheduled_messages");
        let projected: Vec<Value> = messages
            .iter()
            .map(|message| {
                json!({
                    "id": get_or(message, "id", Value::Null),
                    "channel_id": get_or(message, "channel_id", Value::Null),
                    "post_at": get_or(message, "post_at", Value::Null),
                    "text": get_or(message, "text", Value::Null),
                })
            })
            .collect();
        json!({
            "success": true,
            "scheduled_messages": projected,
            "count": messages.len(),
        })
    })
}

fn handler_delete_scheduled_message(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some((token, user_token)) = credentials(&ctx) else {
            return auth_error();
        };
        let Ok(channel) = required_str(&args, "channel") else {
            return error_object("Missing required argument: 'channel'");
        };
        let Ok(scheduled_message_id) = required_str(&args, "scheduled_message_id") else {
            return error_object("Missing required argument: 'scheduled_message_id'");
        };
        let body = json!({
            "channel": channel,
            "scheduled_message_id": scheduled_message_id,
        });
        let redactions = secrets(&token, &user_token);
        let result = send_value(
            &ctx,
            build_post(&token, "/chat.deleteScheduledMessage", &body.to_string()),
            &redactions,
        )
        .await;
        if result.get("error").is_some() {
            return result;
        }
        json!({"success": true})
    })
}

// ---------------------------------------------------------------------------
// Direct messages
// ---------------------------------------------------------------------------

fn handler_send_dm(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some((token, user_token)) = credentials(&ctx) else {
            return auth_error();
        };
        let Ok(user_id) = required_str(&args, "user_id") else {
            return error_object("Missing required argument: 'user_id'");
        };
        let Ok(text) = required_str(&args, "text") else {
            return error_object("Missing required argument: 'text'");
        };
        let redactions = secrets(&token, &user_token);
        let opened = send_value(
            &ctx,
            build_post(
                &token,
                "/conversations.open",
                &json!({"users": user_id}).to_string(),
            ),
            &redactions,
        )
        .await;
        if opened.get("error").is_some() {
            return opened;
        }
        let channel_id = opened
            .get("channel")
            .and_then(|channel| channel.get("id"))
            .cloned()
            .unwrap_or(Value::Null);
        if !is_truthy(&channel_id) {
            return error_object("Failed to open DM channel");
        }
        let body = json!({"channel": channel_id.clone(), "text": text});
        let result = send_value(
            &ctx,
            build_post(&token, "/chat.postMessage", &body.to_string()),
            &redactions,
        )
        .await;
        if result.get("error").is_some() {
            return result;
        }
        json!({
            "success": true,
            "channel": channel_id,
            "ts": get_or(&result, "ts", Value::Null),
        })
    })
}

// ---------------------------------------------------------------------------
// Message utilities
// ---------------------------------------------------------------------------

fn handler_get_permalink(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some((token, user_token)) = credentials(&ctx) else {
            return auth_error();
        };
        let Ok(channel) = required_str(&args, "channel") else {
            return error_object("Missing required argument: 'channel'");
        };
        let Ok(message_ts) = required_str(&args, "message_ts") else {
            return error_object("Missing required argument: 'message_ts'");
        };
        let redactions = secrets(&token, &user_token);
        let result = send_value(
            &ctx,
            build_get(
                &token,
                "/chat.getPermalink",
                vec![("channel", channel), ("message_ts", message_ts)],
            ),
            &redactions,
        )
        .await;
        if result.get("error").is_some() {
            return result;
        }
        json!({"success": true, "permalink": get_or(&result, "permalink", Value::Null)})
    })
}

fn handler_send_ephemeral(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some((token, user_token)) = credentials(&ctx) else {
            return auth_error();
        };
        let Ok(channel) = required_str(&args, "channel") else {
            return error_object("Missing required argument: 'channel'");
        };
        let Ok(user_id) = required_str(&args, "user_id") else {
            return error_object("Missing required argument: 'user_id'");
        };
        let Ok(text) = required_str(&args, "text") else {
            return error_object("Missing required argument: 'text'");
        };
        let body = json!({"channel": channel, "user": user_id, "text": text});
        let redactions = secrets(&token, &user_token);
        let result = send_value(
            &ctx,
            build_post(&token, "/chat.postEphemeral", &body.to_string()),
            &redactions,
        )
        .await;
        if result.get("error").is_some() {
            return result;
        }
        json!({
            "success": true,
            "message_ts": get_or(&result, "message_ts", Value::Null),
        })
    })
}

// ---------------------------------------------------------------------------
// Block Kit & views
// ---------------------------------------------------------------------------

fn handler_post_blocks(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some((token, user_token)) = credentials(&ctx) else {
            return auth_error();
        };
        let Ok(channel) = required_str(&args, "channel") else {
            return error_object("Missing required argument: 'channel'");
        };
        let Ok(blocks) = required_str(&args, "blocks") else {
            return error_object("Missing required argument: 'blocks'");
        };
        let text = optional_str(&args, "text", "Message with blocks");
        let blocks_list = match serde_json::from_str::<Value>(&blocks) {
            Ok(value) => value,
            Err(error) => return error_object(format!("Invalid blocks JSON: {error}")),
        };
        let mut body = Map::new();
        body.insert("channel".to_string(), json!(channel));
        body.insert("text".to_string(), json!(text));
        if let Some(thread_ts) = optional_truthy_string(&args, "thread_ts") {
            body.insert("thread_ts".to_string(), json!(thread_ts));
        }
        if is_truthy(&blocks_list) {
            body.insert("blocks".to_string(), blocks_list);
        }
        let redactions = secrets(&token, &user_token);
        let result = send_value(
            &ctx,
            build_post(
                &token,
                "/chat.postMessage",
                &Value::Object(body).to_string(),
            ),
            &redactions,
        )
        .await;
        if result.get("error").is_some() {
            return result;
        }
        json!({
            "success": true,
            "channel": get_or(&result, "channel", Value::Null),
            "ts": get_or(&result, "ts", Value::Null),
        })
    })
}

fn handler_open_modal(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some((token, user_token)) = credentials(&ctx) else {
            return auth_error();
        };
        let Ok(trigger_id) = required_str(&args, "trigger_id") else {
            return error_object("Missing required argument: 'trigger_id'");
        };
        let Ok(title) = required_str(&args, "title") else {
            return error_object("Missing required argument: 'title'");
        };
        let Ok(blocks) = required_str(&args, "blocks") else {
            return error_object("Missing required argument: 'blocks'");
        };
        let submit_label = optional_str(&args, "submit_label", "Submit");
        let close_label = optional_str(&args, "close_label", "Cancel");
        let blocks_list = match serde_json::from_str::<Value>(&blocks) {
            Ok(value) => value,
            Err(error) => return error_object(format!("Invalid blocks JSON: {error}")),
        };
        let mut view = Map::new();
        view.insert("type".to_string(), json!("modal"));
        view.insert(
            "title".to_string(),
            json!({"type": "plain_text", "text": title.chars().take(24).collect::<String>()}),
        );
        view.insert(
            "submit".to_string(),
            json!({"type": "plain_text", "text": submit_label}),
        );
        view.insert(
            "close".to_string(),
            json!({"type": "plain_text", "text": close_label}),
        );
        view.insert("blocks".to_string(), blocks_list);
        if let Some(callback_id) = optional_truthy_string(&args, "callback_id") {
            view.insert("callback_id".to_string(), json!(callback_id));
        }
        let body = json!({"trigger_id": trigger_id, "view": Value::Object(view)});
        let redactions = secrets(&token, &user_token);
        let result = send_value(
            &ctx,
            build_post(&token, "/views.open", &body.to_string()),
            &redactions,
        )
        .await;
        if result.get("error").is_some() {
            return result;
        }
        json!({
            "success": true,
            "view_id": nested_or(&result, "view", "id", Value::Null),
        })
    })
}

fn handler_update_home_tab(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some((token, user_token)) = credentials(&ctx) else {
            return auth_error();
        };
        let Ok(user_id) = required_str(&args, "user_id") else {
            return error_object("Missing required argument: 'user_id'");
        };
        let Ok(blocks) = required_str(&args, "blocks") else {
            return error_object("Missing required argument: 'blocks'");
        };
        let blocks_list = match serde_json::from_str::<Value>(&blocks) {
            Ok(value) => value,
            Err(error) => return error_object(format!("Invalid blocks JSON: {error}")),
        };
        let view = json!({"type": "home", "blocks": blocks_list});
        let body = json!({"user_id": user_id, "view": view});
        let redactions = secrets(&token, &user_token);
        let result = send_value(
            &ctx,
            build_post(&token, "/views.publish", &body.to_string()),
            &redactions,
        )
        .await;
        if result.get("error").is_some() {
            return result;
        }
        json!({
            "success": true,
            "view_id": nested_or(&result, "view", "id", Value::Null),
        })
    })
}

// ---------------------------------------------------------------------------
// User status & presence
// ---------------------------------------------------------------------------

fn handler_set_status(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some((token, user_token)) = credentials(&ctx) else {
            return auth_error();
        };
        let Ok(status_text) = required_str(&args, "status_text") else {
            return error_object("Missing required argument: 'status_text'");
        };
        let status_emoji_value = args.get("status_emoji").cloned().unwrap_or(Value::Null);
        let status_emoji = optional_truthy_string(&args, "status_emoji");
        let minutes = match args.get("expiration_minutes") {
            Some(Value::Number(number)) => number
                .as_i64()
                .or_else(|| number.as_f64().map(|value| value as i64)),
            Some(Value::String(text)) => text.parse().ok(),
            _ => None,
        };
        let expiration = minutes
            .filter(|value| *value > 0)
            .map(|value| unix_now() + value * 60);
        let mut profile = Map::new();
        profile.insert("status_text".to_string(), json!(status_text.clone()));
        if let Some(emoji) = &status_emoji {
            profile.insert("status_emoji".to_string(), json!(emoji));
        }
        if let Some(expiration) = expiration {
            profile.insert("status_expiration".to_string(), json!(expiration));
        }
        let header_token = effective_token(&token, &user_token, true).to_string();
        let redactions = secrets(&token, &user_token);
        let body = json!({"profile": Value::Object(profile)});
        let result = send_value(
            &ctx,
            build_post(&header_token, "/users.profile.set", &body.to_string()),
            &redactions,
        )
        .await;
        if result.get("error").is_some() {
            return result;
        }
        json!({
            "success": true,
            "status_text": status_text,
            "status_emoji": status_emoji_value,
        })
    })
}

fn handler_set_presence(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some((token, user_token)) = credentials(&ctx) else {
            return auth_error();
        };
        let Ok(presence) = required_str(&args, "presence") else {
            return error_object("Missing required argument: 'presence'");
        };
        if presence != "auto" && presence != "away" {
            return error_object("presence must be 'auto' or 'away'");
        }
        let body = json!({"presence": presence.clone()});
        let redactions = secrets(&token, &user_token);
        let result = send_value(
            &ctx,
            build_post(&token, "/users.setPresence", &body.to_string()),
            &redactions,
        )
        .await;
        if result.get("error").is_some() {
            return result;
        }
        json!({"success": true, "presence": presence})
    })
}

fn handler_get_presence(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some((token, user_token)) = credentials(&ctx) else {
            return auth_error();
        };
        let Ok(user_id) = required_str(&args, "user_id") else {
            return error_object("Missing required argument: 'user_id'");
        };
        let redactions = secrets(&token, &user_token);
        let result = send_value(
            &ctx,
            build_get(
                &token,
                "/users.getPresence",
                vec![("user", user_id.clone())],
            ),
            &redactions,
        )
        .await;
        if result.get("error").is_some() {
            return result;
        }
        json!({
            "user_id": user_id,
            "presence": get_or(&result, "presence", Value::Null),
            "online": get_or(&result, "online", json!(false)),
            "auto_away": get_or(&result, "auto_away", json!(false)),
        })
    })
}

// ---------------------------------------------------------------------------
// Reminders
// ---------------------------------------------------------------------------

fn handler_create_reminder(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some((token, user_token)) = credentials(&ctx) else {
            return auth_error();
        };
        let Ok(text) = required_str(&args, "text") else {
            return error_object("Missing required argument: 'text'");
        };
        let Ok(time) = required_str(&args, "time") else {
            return error_object("Missing required argument: 'time'");
        };
        let mut body = Map::new();
        body.insert("text".to_string(), json!(text));
        body.insert("time".to_string(), json!(time));
        if let Some(user_id) = optional_truthy_string(&args, "user_id") {
            body.insert("user".to_string(), json!(user_id));
        }
        let redactions = secrets(&token, &user_token);
        let result = send_value(
            &ctx,
            build_post(&token, "/reminders.add", &Value::Object(body).to_string()),
            &redactions,
        )
        .await;
        if result.get("error").is_some() {
            return result;
        }
        let reminder = get_or(&result, "reminder", json!({}));
        json!({
            "success": true,
            "reminder_id": get_or(&reminder, "id", Value::Null),
            "text": get_or(&reminder, "text", Value::Null),
            "time": get_or(&reminder, "time", Value::Null),
        })
    })
}

fn handler_list_reminders(_args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some((token, user_token)) = credentials(&ctx) else {
            return auth_error();
        };
        let redactions = secrets(&token, &user_token);
        let result = send_value(
            &ctx,
            build_get(&token, "/reminders.list", Vec::new()),
            &redactions,
        )
        .await;
        if result.get("error").is_some() {
            return result;
        }
        let reminders = array_or(&result, "reminders");
        let projected: Vec<Value> = reminders
            .iter()
            .map(|reminder| {
                json!({
                    "id": get_or(reminder, "id", Value::Null),
                    "text": get_or(reminder, "text", Value::Null),
                    "time": get_or(reminder, "time", Value::Null),
                    "complete_ts": get_or(reminder, "complete_ts", Value::Null),
                })
            })
            .collect();
        json!({"count": projected.len(), "reminders": projected})
    })
}

fn handler_delete_reminder(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some((token, user_token)) = credentials(&ctx) else {
            return auth_error();
        };
        let Ok(reminder_id) = required_str(&args, "reminder_id") else {
            return error_object("Missing required argument: 'reminder_id'");
        };
        let body = json!({"reminder": reminder_id.clone()});
        let redactions = secrets(&token, &user_token);
        let result = send_value(
            &ctx,
            build_post(&token, "/reminders.delete", &body.to_string()),
            &redactions,
        )
        .await;
        if result.get("error").is_some() {
            return result;
        }
        json!({"success": true, "deleted": reminder_id})
    })
}

// ---------------------------------------------------------------------------
// User groups
// ---------------------------------------------------------------------------

fn handler_create_usergroup(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some((token, user_token)) = credentials(&ctx) else {
            return auth_error();
        };
        let Ok(name) = required_str(&args, "name") else {
            return error_object("Missing required argument: 'name'");
        };
        let mut body = Map::new();
        body.insert("name".to_string(), json!(name));
        if let Some(handle) = optional_truthy_string(&args, "handle") {
            body.insert("handle".to_string(), json!(handle));
        }
        if let Some(description) = optional_truthy_string(&args, "description") {
            body.insert("description".to_string(), json!(description));
        }
        let redactions = secrets(&token, &user_token);
        let result = send_value(
            &ctx,
            build_post(
                &token,
                "/usergroups.create",
                &Value::Object(body).to_string(),
            ),
            &redactions,
        )
        .await;
        if result.get("error").is_some() {
            return result;
        }
        let usergroup = get_or(&result, "usergroup", json!({}));
        json!({
            "success": true,
            "usergroup_id": get_or(&usergroup, "id", Value::Null),
            "name": get_or(&usergroup, "name", Value::Null),
            "handle": get_or(&usergroup, "handle", Value::Null),
        })
    })
}

fn handler_update_usergroup_members(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some((token, user_token)) = credentials(&ctx) else {
            return auth_error();
        };
        let Ok(usergroup_id) = required_str(&args, "usergroup_id") else {
            return error_object("Missing required argument: 'usergroup_id'");
        };
        let Ok(user_ids) = required_str(&args, "user_ids") else {
            return error_object("Missing required argument: 'user_ids'");
        };
        let users: Vec<String> = user_ids
            .split(',')
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
            .collect();
        let body = json!({
            "usergroup": usergroup_id.clone(),
            "users": users.join(","),
        });
        let redactions = secrets(&token, &user_token);
        let result = send_value(
            &ctx,
            build_post(&token, "/usergroups.users.update", &body.to_string()),
            &redactions,
        )
        .await;
        if result.get("error").is_some() {
            return result;
        }
        json!({
            "success": true,
            "usergroup_id": usergroup_id,
            "members_count": users.len(),
        })
    })
}

fn handler_list_usergroups(_args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some((token, user_token)) = credentials(&ctx) else {
            return auth_error();
        };
        let redactions = secrets(&token, &user_token);
        let result = send_value(
            &ctx,
            build_get(
                &token,
                "/usergroups.list",
                vec![
                    ("include_count", "true".to_string()),
                    ("include_users", "true".to_string()),
                ],
            ),
            &redactions,
        )
        .await;
        if result.get("error").is_some() {
            return result;
        }
        let groups = array_or(&result, "usergroups");
        let projected: Vec<Value> = groups
            .iter()
            .map(|group| {
                json!({
                    "id": get_or(group, "id", Value::Null),
                    "name": get_or(group, "name", Value::Null),
                    "handle": get_or(group, "handle", Value::Null),
                    "user_count": get_or(group, "user_count", json!(0)),
                })
            })
            .collect();
        json!({"count": projected.len(), "usergroups": projected})
    })
}

// ---------------------------------------------------------------------------
// Emoji
// ---------------------------------------------------------------------------

fn handler_list_emoji(_args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some((token, user_token)) = credentials(&ctx) else {
            return auth_error();
        };
        let redactions = secrets(&token, &user_token);
        let result = send_value(
            &ctx,
            build_get(&token, "/emoji.list", Vec::new()),
            &redactions,
        )
        .await;
        if result.get("error").is_some() {
            return result;
        }
        let emoji = get_or(&result, "emoji", json!({}));
        let (count, names, sample) = match emoji.as_object() {
            Some(map) => (
                map.len(),
                map.keys()
                    .take(100)
                    .map(|key| json!(key))
                    .collect::<Vec<_>>(),
                Value::Object(
                    map.iter()
                        .take(10)
                        .map(|(k, v)| (k.clone(), v.clone()))
                        .collect(),
                ),
            ),
            None => (0, Vec::new(), json!({})),
        };
        json!({"count": count, "emoji": names, "sample": sample})
    })
}

// ---------------------------------------------------------------------------
// Canvas
// ---------------------------------------------------------------------------

fn handler_create_canvas(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some((token, user_token)) = credentials(&ctx) else {
            return auth_error();
        };
        let Ok(title) = required_str(&args, "title") else {
            return error_object("Missing required argument: 'title'");
        };
        let mut body = Map::new();
        body.insert("title".to_string(), json!(title.clone()));
        if let Some(markdown) = optional_truthy_string(&args, "markdown_content") {
            body.insert(
                "document_content".to_string(),
                json!({"type": "markdown", "markdown": markdown}),
            );
        }
        let redactions = secrets(&token, &user_token);
        let result = send_value(
            &ctx,
            build_post(&token, "/canvases.create", &Value::Object(body).to_string()),
            &redactions,
        )
        .await;
        if result.get("error").is_some() {
            return result;
        }
        json!({
            "success": true,
            "canvas_id": get_or(&result, "canvas_id", Value::Null),
            "title": title,
        })
    })
}

fn handler_edit_canvas(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some((token, user_token)) = credentials(&ctx) else {
            return auth_error();
        };
        let Ok(canvas_id) = required_str(&args, "canvas_id") else {
            return error_object("Missing required argument: 'canvas_id'");
        };
        let Ok(markdown) = required_str(&args, "markdown_content") else {
            return error_object("Missing required argument: 'markdown_content'");
        };
        let operation = optional_str(&args, "operation", "insert_at_end");
        let changes = json!([{
            "operation": operation.clone(),
            "document_content": {"type": "markdown", "markdown": markdown},
        }]);
        let body = json!({"canvas_id": canvas_id.clone(), "changes": changes});
        let redactions = secrets(&token, &user_token);
        let result = send_value(
            &ctx,
            build_post(&token, "/canvases.edit", &body.to_string()),
            &redactions,
        )
        .await;
        if result.get("error").is_some() {
            return result;
        }
        json!({
            "success": true,
            "canvas_id": canvas_id,
            "operation": operation,
        })
    })
}

// ---------------------------------------------------------------------------
// Analytics
// ---------------------------------------------------------------------------

fn handler_get_messages_for_analysis(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some((token, user_token)) = credentials(&ctx) else {
            return auth_error();
        };
        let Ok(channel) = required_str(&args, "channel") else {
            return error_object("Missing required argument: 'channel'");
        };
        let limit = optional_i64(&args, "limit", 100).min(100);
        let include_threads = optional_bool(&args, "include_threads", true);
        let redactions = secrets(&token, &user_token);
        let history = send_value(
            &ctx,
            build_get(
                &token,
                "/conversations.history",
                vec![("channel", channel.clone()), ("limit", limit.to_string())],
            ),
            &redactions,
        )
        .await;
        if history.get("error").is_some() {
            return history;
        }
        let messages = array_or(&history, "messages");
        if messages.is_empty() {
            return json!({"channel": channel, "messages": [], "count": 0});
        }
        let mut enriched = Vec::new();
        for message in &messages {
            let reply_count = get_or(message, "reply_count", json!(0));
            let has_replies = is_positive(&reply_count);
            let thread_ts = get_or(message, "thread_ts", Value::Null);
            let parent_user_id = get_or(message, "parent_user_id", Value::Null);
            let reactions: Vec<Value> = array_or(message, "reactions")
                .iter()
                .map(|reaction| {
                    json!({
                        "emoji": get_or(reaction, "name", Value::Null),
                        "count": get_or(reaction, "count", json!(0)),
                    })
                })
                .collect();
            let mut enriched_message = json!({
                "text": get_or(message, "text", json!("")),
                "user": get_or(message, "user", Value::Null),
                "ts": get_or(message, "ts", Value::Null),
                "is_bot": is_truthy(&get_or(message, "bot_id", Value::Null)),
                "reactions": reactions,
                "reply_count": reply_count,
                "is_thread_parent": is_truthy(&thread_ts) && has_replies,
                "is_thread_reply": is_truthy(&parent_user_id),
            });
            if include_threads && has_replies {
                let ts = get_or(message, "ts", json!(""));
                let thread_data = send_value(
                    &ctx,
                    build_get(
                        &token,
                        "/conversations.replies",
                        vec![
                            ("channel", channel.clone()),
                            ("ts", python_str(&ts)),
                            ("limit", "50".to_string()),
                        ],
                    ),
                    &redactions,
                )
                .await;
                if let Some(thread_messages) = thread_data.get("messages").and_then(Value::as_array)
                {
                    let replies: Vec<Value> = thread_messages
                        .iter()
                        .skip(1)
                        .map(|reply| {
                            json!({
                                "text": get_or(reply, "text", json!("")),
                                "user": get_or(reply, "user", Value::Null),
                            })
                        })
                        .collect();
                    if let Value::Object(map) = &mut enriched_message {
                        map.insert("thread_replies".to_string(), Value::Array(replies));
                    }
                }
            }
            enriched.push(enriched_message);
        }
        json!({
            "channel": channel,
            "count": enriched.len(),
            "messages": enriched,
            "note": "Use your intelligence to analyze this data. Look for patterns, unanswered questions, engagement levels, sentiment and anything user asks for.",
        })
    })
}

// ---------------------------------------------------------------------------
// Workflow automation
// ---------------------------------------------------------------------------

fn handler_trigger_workflow(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some((token, user_token)) = credentials(&ctx) else {
            return auth_error();
        };
        let Ok(webhook_url) = required_str(&args, "webhook_url") else {
            return error_object("Missing required argument: 'webhook_url'");
        };
        let payload = match optional_truthy_string(&args, "payload") {
            Some(text) => match serde_json::from_str::<Value>(&text) {
                Ok(value) => value,
                Err(error) => return error_object(format!("Invalid payload JSON: {error}")),
            },
            None => Value::Null,
        };
        let body = if is_truthy(&payload) {
            payload
        } else {
            json!({})
        };
        let mut redactions = secrets(&token, &user_token);
        redactions.push(&webhook_url);
        let request = HttpRequest {
            method: HttpMethod::Post,
            url: webhook_url.clone(),
            query: Vec::new(),
            headers: Vec::new(),
            body: Some(body.to_string()),
            timeout: TIMEOUT,
            follow_redirects: false,
        };
        match ctx.http.send(request).await {
            Ok(response) => {
                if response.status != 200 {
                    error_object(format!("Workflow trigger failed: {}", response.status))
                } else {
                    json!({"success": true, "status_code": response.status})
                }
            }
            Err(error) => transport_error(error, &redactions),
        }
    })
}

// ---------------------------------------------------------------------------
// Power tools
// ---------------------------------------------------------------------------

fn handler_get_conversation_context(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some((token, user_token)) = credentials(&ctx) else {
            return auth_error();
        };
        let Ok(channel) = required_str(&args, "channel") else {
            return error_object("Missing required argument: 'channel'");
        };
        let limit = optional_i64(&args, "limit", 20).min(1000);
        let include_user_info = optional_bool(&args, "include_user_info", true);
        let redactions = secrets(&token, &user_token);
        let history = send_value(
            &ctx,
            build_get(
                &token,
                "/conversations.history",
                vec![("channel", channel.clone()), ("limit", limit.to_string())],
            ),
            &redactions,
        )
        .await;
        if history.get("error").is_some() {
            return history;
        }
        let messages = array_or(&history, "messages");
        let mut cache: Vec<(String, Value)> = Vec::new();
        let mut context_messages = Vec::new();
        for message in &messages {
            let user_id = get_or(message, "user", json!("unknown"));
            let user_id_text = user_id
                .as_str()
                .map_or_else(|| python_str(&user_id), str::to_string);
            let mut user_name = user_id.clone();
            if include_user_info && user_id.is_string() && user_id_text != "unknown" {
                if let Some((_, name)) = cache
                    .iter()
                    .find(|(cached_id, _)| cached_id == &user_id_text)
                {
                    user_name = name.clone();
                } else {
                    let info = send_value(
                        &ctx,
                        build_get(&token, "/users.info", vec![("user", user_id_text.clone())]),
                        &redactions,
                    )
                    .await;
                    let resolved = if info.get("user").is_some() {
                        let user = get_or(&info, "user", json!({}));
                        get_or(&user, "real_name", json!(user_id_text))
                    } else {
                        json!(user_id_text)
                    };
                    cache.push((user_id_text.clone(), resolved.clone()));
                    user_name = resolved;
                }
            }
            let reply_count = get_or(message, "reply_count", json!(0));
            let has_replies = is_positive(&reply_count);
            context_messages.push(json!({
                "user_id": user_id,
                "user_name": user_name,
                "text": get_or(message, "text", json!("")),
                "ts": get_or(message, "ts", Value::Null),
                "has_replies": has_replies,
            }));
        }
        let users: Vec<Value> = cache.into_iter().map(|(_, name)| name).collect();
        json!({
            "channel": channel,
            "message_count": context_messages.len(),
            "messages": context_messages,
            "users_in_conversation": users,
        })
    })
}

fn handler_find_user_by_email(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some((token, user_token)) = credentials(&ctx) else {
            return auth_error();
        };
        let Ok(email) = required_str(&args, "email") else {
            return error_object("Missing required argument: 'email'");
        };
        let redactions = secrets(&token, &user_token);
        send_value(
            &ctx,
            build_get(&token, "/users.lookupByEmail", vec![("email", email)]),
            &redactions,
        )
        .await
    })
}

fn handler_kick_user_from_channel(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some((token, user_token)) = credentials(&ctx) else {
            return auth_error();
        };
        let Ok(channel) = required_str(&args, "channel") else {
            return error_object("Missing required argument: 'channel'");
        };
        let Ok(user) = required_str(&args, "user") else {
            return error_object("Missing required argument: 'user'");
        };
        let body = json!({"channel": channel, "user": user});
        let redactions = secrets(&token, &user_token);
        send_value(
            &ctx,
            build_post(&token, "/conversations.kick", &body.to_string()),
            &redactions,
        )
        .await
    })
}

fn handler_delete_file(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some((token, user_token)) = credentials(&ctx) else {
            return auth_error();
        };
        let Ok(file_id) = required_str(&args, "file_id") else {
            return error_object("Missing required argument: 'file_id'");
        };
        let body = json!({"file": file_id});
        let redactions = secrets(&token, &user_token);
        send_value(
            &ctx,
            build_post(&token, "/files.delete", &body.to_string()),
            &redactions,
        )
        .await
    })
}

fn handler_get_team_stats(_args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some((token, user_token)) = credentials(&ctx) else {
            return auth_error();
        };
        let redactions = secrets(&token, &user_token);
        let team_data = send_value(
            &ctx,
            build_get(&token, "/team.info", Vec::new()),
            &redactions,
        )
        .await;
        let users_data = send_value(
            &ctx,
            build_get(&token, "/users.list", vec![("limit", "1".to_string())]),
            &redactions,
        )
        .await;
        if team_data.get("error").is_some() {
            return team_data;
        }
        let team = get_or(&team_data, "team", json!({}));
        let members = array_or(&users_data, "members");
        json!({
            "team_name": get_or(&team, "name", Value::Null),
            "team_domain": get_or(&team, "domain", Value::Null),
            "team_id": get_or(&team, "id", Value::Null),
            "member_count_sample": members.len(),
            "note": "For exact member count, paginate through users.list",
        })
    })
}

fn handler_get_channel_info(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some((token, user_token)) = credentials(&ctx) else {
            return auth_error();
        };
        let Ok(channel) = required_str(&args, "channel") else {
            return error_object("Missing required argument: 'channel'");
        };
        if channel.is_empty() {
            return error_object("channel is required");
        }
        let redactions = secrets(&token, &user_token);
        let data = send_value(
            &ctx,
            build_get(&token, "/conversations.info", vec![("channel", channel)]),
            &redactions,
        )
        .await;
        if data.get("error").is_some() {
            return data;
        }
        let channel = get_or(&data, "channel", json!({}));
        json!({
            "id": get_or(&channel, "id", Value::Null),
            "name": get_or(&channel, "name", Value::Null),
            "is_channel": get_or(&channel, "is_channel", Value::Null),
            "is_private": get_or(&channel, "is_private", Value::Null),
            "is_archived": get_or(&channel, "is_archived", Value::Null),
            "is_general": get_or(&channel, "is_general", Value::Null),
            "topic": nested_or(&channel, "topic", "value", json!("")),
            "purpose": nested_or(&channel, "purpose", "value", json!("")),
            "num_members": get_or(&channel, "num_members", Value::Null),
            "creator": get_or(&channel, "creator", Value::Null),
            "created": get_or(&channel, "created", Value::Null),
        })
    })
}

fn handler_list_files(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some((token, user_token)) = credentials(&ctx) else {
            return auth_error();
        };
        let count = optional_i64(&args, "count", 20).min(100);
        let page = optional_i64(&args, "page", 1);
        let mut query = vec![("count", count.to_string()), ("page", page.to_string())];
        for (name, key) in [("channel", "channel"), ("user", "user"), ("types", "types")] {
            if let Some(value) = optional_truthy_string(&args, key) {
                query.push((name, value));
            }
        }
        let redactions = secrets(&token, &user_token);
        let data = send_value(&ctx, build_get(&token, "/files.list", query), &redactions).await;
        if data.get("error").is_some() {
            return data;
        }
        let files: Vec<Value> = array_or(&data, "files")
            .iter()
            .map(|file| {
                json!({
                    "id": get_or(file, "id", Value::Null),
                    "name": get_or(file, "name", Value::Null),
                    "title": get_or(file, "title", Value::Null),
                    "mimetype": get_or(file, "mimetype", Value::Null),
                    "filetype": get_or(file, "filetype", Value::Null),
                    "size": get_or(file, "size", Value::Null),
                    "user": get_or(file, "user", Value::Null),
                    "created": get_or(file, "created", Value::Null),
                    "permalink": get_or(file, "permalink", Value::Null),
                })
            })
            .collect();
        let paging = get_or(&data, "paging", json!({}));
        let count = files.len();
        json!({
            "files": files,
            "count": count,
            "total": get_or(&paging, "total", json!(count)),
            "page": get_or(&paging, "page", json!(1)),
            "pages": get_or(&paging, "pages", json!(1)),
        })
    })
}

fn handler_get_file_info(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some((token, user_token)) = credentials(&ctx) else {
            return auth_error();
        };
        let Ok(file_id) = required_str(&args, "file_id") else {
            return error_object("Missing required argument: 'file_id'");
        };
        if file_id.is_empty() {
            return error_object("file_id is required");
        }
        let redactions = secrets(&token, &user_token);
        let data = send_value(
            &ctx,
            build_get(&token, "/files.info", vec![("file", file_id)]),
            &redactions,
        )
        .await;
        if data.get("error").is_some() {
            return data;
        }
        let file = get_or(&data, "file", json!({}));
        let shares = get_or(&file, "shares", Value::Null);
        let public = if is_truthy(&shares) {
            get_or(&shares, "public", json!({}))
        } else {
            json!({})
        };
        let shared_channels: Vec<Value> = public.as_object().map_or_else(Vec::new, |map| {
            map.keys().take(10).map(|key| json!(key)).collect()
        });
        json!({
            "id": get_or(&file, "id", Value::Null),
            "name": get_or(&file, "name", Value::Null),
            "title": get_or(&file, "title", Value::Null),
            "mimetype": get_or(&file, "mimetype", Value::Null),
            "filetype": get_or(&file, "filetype", Value::Null),
            "size": get_or(&file, "size", Value::Null),
            "user": get_or(&file, "user", Value::Null),
            "created": get_or(&file, "created", Value::Null),
            "permalink": get_or(&file, "permalink", Value::Null),
            "url_private": get_or(&file, "url_private", Value::Null),
            "channels": get_or(&file, "channels", json!([])),
            "shares": shared_channels,
            "comments_count": get_or(&file, "comments_count", json!(0)),
        })
    })
}

// ---------------------------------------------------------------------------
// Registry
// ---------------------------------------------------------------------------

fn account() -> ParamDef {
    ParamDef::optional("account", "string", json!(""))
}

fn definition(name: &'static str, description: &'static str, params: Vec<ParamDef>) -> ToolDef {
    ToolDef::new(MODULE, name, description, params)
}

/// Every tool in this module, in upstream registration order.
pub fn tools() -> Vec<RegisteredTool> {
    vec![
        RegisteredTool::new(
            definition(
                "slack_send_message",
                "Send a message to a Slack channel.",
                vec![
                    ParamDef::required("channel", "string"),
                    ParamDef::required("text", "string"),
                    ParamDef::optional("thread_ts", "string", json!(null)),
                    account(),
                ],
            ),
            handler_send_message,
        ),
        RegisteredTool::new(
            definition(
                "slack_list_channels",
                "List channels in the Slack workspace.",
                vec![
                    ParamDef::optional("types", "string", json!("public_channel,private_channel")),
                    ParamDef::optional("limit", "integer", json!(100)),
                    account(),
                ],
            ),
            handler_list_channels,
        ),
        RegisteredTool::new(
            definition(
                "slack_get_channel_history",
                "Get recent messages from a Slack channel.",
                vec![
                    ParamDef::required("channel", "string"),
                    ParamDef::optional("limit", "integer", json!(20)),
                    account(),
                ],
            ),
            handler_get_channel_history,
        ),
        RegisteredTool::new(
            definition(
                "slack_add_reaction",
                "Add an emoji reaction to a message.",
                vec![
                    ParamDef::required("channel", "string"),
                    ParamDef::required("timestamp", "string"),
                    ParamDef::required("emoji", "string"),
                    account(),
                ],
            ),
            handler_add_reaction,
        ),
        RegisteredTool::new(
            definition(
                "slack_get_user_info",
                "Get information about a Slack user.",
                vec![ParamDef::required("user_id", "string"), account()],
            ),
            handler_get_user_info,
        ),
        RegisteredTool::new(
            definition(
                "slack_update_message",
                "Update an existing Slack message.",
                vec![
                    ParamDef::required("channel", "string"),
                    ParamDef::required("ts", "string"),
                    ParamDef::required("text", "string"),
                    account(),
                ],
            ),
            handler_update_message,
        ),
        RegisteredTool::new(
            definition(
                "slack_delete_message",
                "Delete a Slack message.",
                vec![
                    ParamDef::required("channel", "string"),
                    ParamDef::required("ts", "string"),
                    account(),
                ],
            ),
            handler_delete_message,
        ),
        RegisteredTool::new(
            definition(
                "slack_schedule_message",
                "Schedule a message for future delivery.",
                vec![
                    ParamDef::required("channel", "string"),
                    ParamDef::required("text", "string"),
                    ParamDef::required("post_at", "integer"),
                    ParamDef::optional("thread_ts", "string", json!(null)),
                    account(),
                ],
            ),
            handler_schedule_message,
        ),
        RegisteredTool::new(
            definition(
                "slack_create_channel",
                "Create a new Slack channel.",
                vec![
                    ParamDef::required("name", "string"),
                    ParamDef::optional("is_private", "boolean", json!(false)),
                    account(),
                ],
            ),
            handler_create_channel,
        ),
        RegisteredTool::new(
            definition(
                "slack_archive_channel",
                "Archive a Slack channel.",
                vec![ParamDef::required("channel", "string"), account()],
            ),
            handler_archive_channel,
        ),
        RegisteredTool::new(
            definition(
                "slack_invite_to_channel",
                "Invite users to a Slack channel.",
                vec![
                    ParamDef::required("channel", "string"),
                    ParamDef::required("user_ids", "string"),
                    account(),
                ],
            ),
            handler_invite_to_channel,
        ),
        RegisteredTool::new(
            definition(
                "slack_set_channel_topic",
                "Set the topic for a Slack channel.",
                vec![
                    ParamDef::required("channel", "string"),
                    ParamDef::required("topic", "string"),
                    account(),
                ],
            ),
            handler_set_channel_topic,
        ),
        RegisteredTool::new(
            definition(
                "slack_remove_reaction",
                "Remove an emoji reaction from a message.",
                vec![
                    ParamDef::required("channel", "string"),
                    ParamDef::required("timestamp", "string"),
                    ParamDef::required("emoji", "string"),
                    account(),
                ],
            ),
            handler_remove_reaction,
        ),
        RegisteredTool::new(
            definition(
                "slack_list_users",
                "List users in the Slack workspace.",
                vec![
                    ParamDef::optional("limit", "integer", json!(100)),
                    account(),
                ],
            ),
            handler_list_users,
        ),
        RegisteredTool::new(
            definition(
                "slack_upload_file",
                "Upload a text file to a Slack channel.",
                vec![
                    ParamDef::required("channel", "string"),
                    ParamDef::required("content", "string"),
                    ParamDef::required("filename", "string"),
                    ParamDef::optional("title", "string", json!(null)),
                    ParamDef::optional("comment", "string", json!(null)),
                    account(),
                ],
            ),
            handler_upload_file,
        ),
        RegisteredTool::new(
            definition(
                "slack_search_messages",
                "Search for messages across the Slack workspace.",
                vec![
                    ParamDef::required("query", "string"),
                    ParamDef::optional("count", "integer", json!(20)),
                    account(),
                ],
            ),
            handler_search_messages,
        ),
        RegisteredTool::new(
            definition(
                "slack_get_thread_replies",
                "Get all replies in a message thread.",
                vec![
                    ParamDef::required("channel", "string"),
                    ParamDef::required("thread_ts", "string"),
                    ParamDef::optional("limit", "integer", json!(50)),
                    account(),
                ],
            ),
            handler_get_thread_replies,
        ),
        RegisteredTool::new(
            definition(
                "slack_pin_message",
                "Pin a message to a channel.",
                vec![
                    ParamDef::required("channel", "string"),
                    ParamDef::required("timestamp", "string"),
                    account(),
                ],
            ),
            handler_pin_message,
        ),
        RegisteredTool::new(
            definition(
                "slack_unpin_message",
                "Unpin a message from a channel.",
                vec![
                    ParamDef::required("channel", "string"),
                    ParamDef::required("timestamp", "string"),
                    account(),
                ],
            ),
            handler_unpin_message,
        ),
        RegisteredTool::new(
            definition(
                "slack_list_pins",
                "List all pinned items in a channel.",
                vec![ParamDef::required("channel", "string"), account()],
            ),
            handler_list_pins,
        ),
        RegisteredTool::new(
            definition(
                "slack_add_bookmark",
                "Add a bookmark/link to a channel.",
                vec![
                    ParamDef::required("channel", "string"),
                    ParamDef::required("title", "string"),
                    ParamDef::required("link", "string"),
                    ParamDef::optional("emoji", "string", json!(null)),
                    account(),
                ],
            ),
            handler_add_bookmark,
        ),
        RegisteredTool::new(
            definition(
                "slack_list_scheduled_messages",
                "List all scheduled messages.",
                vec![
                    ParamDef::optional("channel", "string", json!(null)),
                    account(),
                ],
            ),
            handler_list_scheduled_messages,
        ),
        RegisteredTool::new(
            definition(
                "slack_delete_scheduled_message",
                "Delete/cancel a scheduled message.",
                vec![
                    ParamDef::required("channel", "string"),
                    ParamDef::required("scheduled_message_id", "string"),
                    account(),
                ],
            ),
            handler_delete_scheduled_message,
        ),
        RegisteredTool::new(
            definition(
                "slack_send_dm",
                "Send a direct message to a user.",
                vec![
                    ParamDef::required("user_id", "string"),
                    ParamDef::required("text", "string"),
                    account(),
                ],
            ),
            handler_send_dm,
        ),
        RegisteredTool::new(
            definition(
                "slack_get_permalink",
                "Get a permanent link to a message.",
                vec![
                    ParamDef::required("channel", "string"),
                    ParamDef::required("message_ts", "string"),
                    account(),
                ],
            ),
            handler_get_permalink,
        ),
        RegisteredTool::new(
            definition(
                "slack_send_ephemeral",
                "Send an ephemeral message visible only to one user.",
                vec![
                    ParamDef::required("channel", "string"),
                    ParamDef::required("user_id", "string"),
                    ParamDef::required("text", "string"),
                    account(),
                ],
            ),
            handler_send_ephemeral,
        ),
        RegisteredTool::new(
            definition(
                "slack_post_blocks",
                "Send a rich Block Kit message to a channel.",
                vec![
                    ParamDef::required("channel", "string"),
                    ParamDef::required("blocks", "string"),
                    ParamDef::optional("text", "string", json!("Message with blocks")),
                    ParamDef::optional("thread_ts", "string", json!(null)),
                    account(),
                ],
            ),
            handler_post_blocks,
        ),
        RegisteredTool::new(
            definition(
                "slack_open_modal",
                "Open a modal dialog. Requires a trigger_id from a slash command or button click.",
                vec![
                    ParamDef::required("trigger_id", "string"),
                    ParamDef::required("title", "string"),
                    ParamDef::required("blocks", "string"),
                    ParamDef::optional("submit_label", "string", json!("Submit")),
                    ParamDef::optional("close_label", "string", json!("Cancel")),
                    ParamDef::optional("callback_id", "string", json!(null)),
                    account(),
                ],
            ),
            handler_open_modal,
        ),
        RegisteredTool::new(
            definition(
                "slack_update_home_tab",
                "Publish/update a user's App Home tab.",
                vec![
                    ParamDef::required("user_id", "string"),
                    ParamDef::required("blocks", "string"),
                    account(),
                ],
            ),
            handler_update_home_tab,
        ),
        RegisteredTool::new(
            definition(
                "slack_set_status",
                "Set the authenticated user's status message and emoji.",
                vec![
                    ParamDef::required("status_text", "string"),
                    ParamDef::optional("status_emoji", "string", json!(null)),
                    ParamDef::optional("expiration_minutes", "integer", json!(null)),
                    account(),
                ],
            ),
            handler_set_status,
        ),
        RegisteredTool::new(
            definition(
                "slack_set_presence",
                "Set the bot's presence status.",
                vec![ParamDef::required("presence", "string"), account()],
            ),
            handler_set_presence,
        ),
        RegisteredTool::new(
            definition(
                "slack_get_presence",
                "Get a user's current presence status.",
                vec![ParamDef::required("user_id", "string"), account()],
            ),
            handler_get_presence,
        ),
        RegisteredTool::new(
            definition(
                "slack_create_reminder",
                "Create a reminder for yourself or another user.",
                vec![
                    ParamDef::required("text", "string"),
                    ParamDef::required("time", "string"),
                    ParamDef::optional("user_id", "string", json!(null)),
                    account(),
                ],
            ),
            handler_create_reminder,
        ),
        RegisteredTool::new(
            definition(
                "slack_list_reminders",
                "List all pending reminders for the authenticated user.",
                vec![account()],
            ),
            handler_list_reminders,
        ),
        RegisteredTool::new(
            definition(
                "slack_delete_reminder",
                "Delete/cancel a reminder.",
                vec![ParamDef::required("reminder_id", "string"), account()],
            ),
            handler_delete_reminder,
        ),
        RegisteredTool::new(
            definition(
                "slack_create_usergroup",
                "Create a user group for @mentions.",
                vec![
                    ParamDef::required("name", "string"),
                    ParamDef::optional("handle", "string", json!(null)),
                    ParamDef::optional("description", "string", json!(null)),
                    account(),
                ],
            ),
            handler_create_usergroup,
        ),
        RegisteredTool::new(
            definition(
                "slack_update_usergroup_members",
                "Set the members of a user group.",
                vec![
                    ParamDef::required("usergroup_id", "string"),
                    ParamDef::required("user_ids", "string"),
                    account(),
                ],
            ),
            handler_update_usergroup_members,
        ),
        RegisteredTool::new(
            definition(
                "slack_list_usergroups",
                "List all user groups in the workspace.",
                vec![account()],
            ),
            handler_list_usergroups,
        ),
        RegisteredTool::new(
            definition(
                "slack_list_emoji",
                "List all custom emoji in the workspace.",
                vec![account()],
            ),
            handler_list_emoji,
        ),
        RegisteredTool::new(
            definition(
                "slack_create_canvas",
                "Create a new Slack Canvas (collaborative document).",
                vec![
                    ParamDef::required("title", "string"),
                    ParamDef::optional("markdown_content", "string", json!(null)),
                    account(),
                ],
            ),
            handler_create_canvas,
        ),
        RegisteredTool::new(
            definition(
                "slack_edit_canvas",
                "Edit a Slack Canvas document.",
                vec![
                    ParamDef::required("canvas_id", "string"),
                    ParamDef::required("markdown_content", "string"),
                    ParamDef::optional("operation", "string", json!("insert_at_end")),
                    account(),
                ],
            ),
            handler_edit_canvas,
        ),
        RegisteredTool::new(
            definition(
                "slack_get_messages_for_analysis",
                "Fetch rich message data from a channel for AI-powered analysis.",
                vec![
                    ParamDef::required("channel", "string"),
                    ParamDef::optional("limit", "integer", json!(100)),
                    ParamDef::optional("include_threads", "boolean", json!(true)),
                    account(),
                ],
            ),
            handler_get_messages_for_analysis,
        ),
        RegisteredTool::new(
            definition(
                "slack_trigger_workflow",
                "Trigger a Slack Workflow via its webhook URL.",
                vec![
                    ParamDef::required("webhook_url", "string"),
                    ParamDef::optional("payload", "string", json!(null)),
                    account(),
                ],
            ),
            handler_trigger_workflow,
        ),
        RegisteredTool::new(
            definition(
                "slack_get_conversation_context",
                "Get rich conversation context with user names resolved.",
                vec![
                    ParamDef::required("channel", "string"),
                    ParamDef::optional("limit", "integer", json!(20)),
                    ParamDef::optional("include_user_info", "boolean", json!(true)),
                    account(),
                ],
            ),
            handler_get_conversation_context,
        ),
        RegisteredTool::new(
            definition(
                "slack_find_user_by_email",
                "Find a Slack user by their email address.",
                vec![ParamDef::required("email", "string"), account()],
            ),
            handler_find_user_by_email,
        ),
        RegisteredTool::new(
            definition(
                "slack_kick_user_from_channel",
                "Remove a user from a channel.",
                vec![
                    ParamDef::required("channel", "string"),
                    ParamDef::required("user", "string"),
                    account(),
                ],
            ),
            handler_kick_user_from_channel,
        ),
        RegisteredTool::new(
            definition(
                "slack_delete_file",
                "Delete a file from Slack.",
                vec![ParamDef::required("file_id", "string"), account()],
            ),
            handler_delete_file,
        ),
        RegisteredTool::new(
            definition(
                "slack_get_team_stats",
                "Get high-level workspace statistics.",
                vec![account()],
            ),
            handler_get_team_stats,
        ),
        RegisteredTool::new(
            definition(
                "slack_get_channel_info",
                "Get detailed information about a Slack channel.",
                vec![ParamDef::required("channel", "string"), account()],
            ),
            handler_get_channel_info,
        ),
        RegisteredTool::new(
            definition(
                "slack_list_files",
                "List files shared in the Slack workspace.",
                vec![
                    ParamDef::optional("channel", "string", json!("")),
                    ParamDef::optional("user", "string", json!("")),
                    ParamDef::optional("types", "string", json!("")),
                    ParamDef::optional("count", "integer", json!(20)),
                    ParamDef::optional("page", "integer", json!(1)),
                    account(),
                ],
            ),
            handler_list_files,
        ),
        RegisteredTool::new(
            definition(
                "slack_get_file_info",
                "Get detailed information about a Slack file.",
                vec![ParamDef::required("file_id", "string"), account()],
            ),
            handler_get_file_info,
        ),
    ]
}
