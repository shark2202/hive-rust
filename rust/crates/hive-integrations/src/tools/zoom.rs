//! Zoom meeting, recording and user management (9 actions).
//!
//! Trace: TOOL-04. Upstream:
//! `tools/src/aden_tools/tools/zoom_tool/zoom_tool.py`. Credentials:
//! `tools/src/aden_tools/credentials/zoom.py` (`zoom` -> `ZOOM_ACCESS_TOKEN`).
//! Contract: `contracts/integration-tools.json` module `zoom_tool`. Python is
//! the parity source.
//!
//! Parity: base `https://api.zoom.us/v2`; requests carry `Authorization`,
//! `Content-Type` and `Accept` in upstream order. Pagination parameters keep
//! upstream insertion order and `page_size` is capped at 300. The status table
//! maps `204` to `{"success": true}`, 401/403/404/429 to their texts and other
//! `>= 400` statuses to `Zoom API error (HTTP <status>): <message|body>`.
//! Projections (including the nested `settings`) match upstream.
//!
//! Known differences: non-JSON success bodies return
//! `Zoom API error: invalid JSON response` (R-036); missing response fields
//! fall back to null/empty instead of raising (R-036). The access token is
//! redacted from surfaced transport messages (R-018).

use std::time::Duration;

use serde_json::{Map, Value, json};

use crate::catalog::{
    ParamDef, RegisteredTool, ToolContext, ToolDef, error_object, optional_i64, optional_str,
};
use crate::http::{HttpError, HttpMethod, HttpRequest};
use crate::tools::ToolFuture;

/// Upstream module name.
pub const MODULE: &str = "zoom_tool";
/// Zoom REST API v2 root.
pub const API_BASE: &str = "https://api.zoom.us/v2";
/// Upstream request timeout (`httpx.*(..., timeout=30.0)`).
pub const TIMEOUT: Duration = Duration::from_secs(30);
/// Credential-store key registered by `credentials/zoom.py`.
pub const CREDENTIAL_NAME: &str = "zoom";
/// Environment variable backing the access token.
pub const ENV_VAR: &str = "ZOOM_ACCESS_TOKEN";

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
        "error": "Zoom credentials not configured",
        "help": "Set ZOOM_ACCESS_TOKEN environment variable or configure via credential store",
    })
}

// ---------------------------------------------------------------------------
// JSON helpers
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

/// Python `value.get(key, default)` without assuming an object.
fn get_or(value: &Value, key: &str, default: Value) -> Value {
    value.get(key).cloned().unwrap_or(default)
}

fn parse_json(body: &str) -> Value {
    match serde_json::from_str(body) {
        Ok(value) => value,
        Err(_) => error_object("Zoom API error: invalid JSON response"),
    }
}

fn has_error(data: &Value) -> bool {
    data.is_object() && data.get("error").is_some()
}

fn headers(token: &str) -> Vec<(String, String)> {
    vec![
        ("Authorization".to_string(), format!("Bearer {token}")),
        ("Content-Type".to_string(), "application/json".to_string()),
        ("Accept".to_string(), "application/json".to_string()),
    ]
}

fn handle_response(status: u16, body: &str) -> Value {
    match status {
        204 => json!({"success": true}),
        401 => error_object("Invalid or expired Zoom access token"),
        403 => error_object("Insufficient Zoom API scopes for this operation"),
        404 => error_object("Zoom resource not found"),
        429 => error_object("Zoom rate limit exceeded. Try again later."),
        status if status >= 400 => {
            let detail = serde_json::from_str::<Value>(body)
                .ok()
                .and_then(|value| value.get("message").cloned())
                .and_then(|value| value.as_str().map(str::to_string))
                .unwrap_or_else(|| body.to_string());
            error_object(format!("Zoom API error (HTTP {status}): {detail}"))
        }
        _ => parse_json(body),
    }
}

async fn send(
    ctx: &ToolContext,
    method: HttpMethod,
    url: String,
    query: Vec<(String, String)>,
    body: Option<Value>,
    token: &str,
) -> Result<Value, Value> {
    let request = HttpRequest {
        method,
        url,
        query,
        headers: headers(token),
        body: body.map(|value| value.to_string()),
        timeout: TIMEOUT,
        follow_redirects: false,
    };
    match ctx.http.send(request).await {
        Ok(response) => Ok(handle_response(response.status, &response.body)),
        Err(HttpError::Timeout) => Err(error_object("Request timed out")),
        Err(HttpError::Network(message)) | Err(HttpError::Other(message)) => Err(error_object(
            format!("Network error: {}", message.replace(token, "[REDACTED]")),
        )),
    }
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

fn handler_get_user(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let user_id = optional_str(&args, "user_id", "me");
        let result = match send(
            &ctx,
            HttpMethod::Get,
            format!("{API_BASE}/users/{user_id}"),
            Vec::new(),
            None,
            &token,
        )
        .await
        {
            Ok(result) => result,
            Err(error) => return error,
        };
        if has_error(&result) {
            return result;
        }
        json!({
            "id": get_or(&result, "id", Value::Null),
            "email": get_or(&result, "email", Value::Null),
            "first_name": get_or(&result, "first_name", Value::Null),
            "last_name": get_or(&result, "last_name", Value::Null),
            "display_name": get_or(&result, "display_name", Value::Null),
            "type": get_or(&result, "type", Value::Null),
            "timezone": get_or(&result, "timezone", Value::Null),
            "status": get_or(&result, "status", Value::Null),
            "account_id": get_or(&result, "account_id", Value::Null),
            "created_at": get_or(&result, "created_at", Value::Null),
        })
    })
}

fn handler_list_meetings(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let user_id = optional_str(&args, "user_id", "me");
        let meeting_type = optional_str(&args, "type", "upcoming");
        let page_size = optional_i64(&args, "page_size", 30).min(300);
        let next_page_token = optional_str(&args, "next_page_token", "");

        let mut query = vec![
            ("type".to_string(), meeting_type),
            ("page_size".to_string(), page_size.to_string()),
        ];
        if !next_page_token.is_empty() {
            query.push(("next_page_token".to_string(), next_page_token));
        }

        let result = match send(
            &ctx,
            HttpMethod::Get,
            format!("{API_BASE}/users/{user_id}/meetings"),
            query,
            None,
            &token,
        )
        .await
        {
            Ok(result) => result,
            Err(error) => return error,
        };
        if has_error(&result) {
            return result;
        }

        let meetings: Vec<Value> = result
            .get("meetings")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .map(|meeting| {
                        json!({
                            "id": get_or(meeting, "id", Value::Null),
                            "uuid": get_or(meeting, "uuid", Value::Null),
                            "topic": get_or(meeting, "topic", Value::Null),
                            "type": get_or(meeting, "type", Value::Null),
                            "start_time": get_or(meeting, "start_time", Value::Null),
                            "duration": get_or(meeting, "duration", Value::Null),
                            "timezone": get_or(meeting, "timezone", Value::Null),
                            "join_url": get_or(meeting, "join_url", Value::Null),
                            "created_at": get_or(meeting, "created_at", Value::Null),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();

        let mut output = json!({
            "total_records": get_or(&result, "total_records", json!(0)),
            "count": meetings.len(),
            "meetings": meetings,
        });
        let next = get_or(&result, "next_page_token", json!(""));
        if is_truthy(&next) {
            output["next_page_token"] = next;
        }
        output
    })
}

fn handler_get_meeting(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let meeting_id = optional_str(&args, "meeting_id", "");
        if meeting_id.is_empty() {
            return error_object("meeting_id is required");
        }
        let result = match send(
            &ctx,
            HttpMethod::Get,
            format!("{API_BASE}/meetings/{meeting_id}"),
            Vec::new(),
            None,
            &token,
        )
        .await
        {
            Ok(result) => result,
            Err(error) => return error,
        };
        if has_error(&result) {
            return result;
        }
        let settings = get_or(&result, "settings", json!({}));
        json!({
            "id": get_or(&result, "id", Value::Null),
            "uuid": get_or(&result, "uuid", Value::Null),
            "topic": get_or(&result, "topic", Value::Null),
            "type": get_or(&result, "type", Value::Null),
            "start_time": get_or(&result, "start_time", Value::Null),
            "duration": get_or(&result, "duration", Value::Null),
            "timezone": get_or(&result, "timezone", Value::Null),
            "agenda": get_or(&result, "agenda", Value::Null),
            "join_url": get_or(&result, "join_url", Value::Null),
            "start_url": get_or(&result, "start_url", Value::Null),
            "password": get_or(&result, "password", Value::Null),
            "host_id": get_or(&result, "host_id", Value::Null),
            "created_at": get_or(&result, "created_at", Value::Null),
            "settings": {
                "host_video": get_or(&settings, "host_video", Value::Null),
                "participant_video": get_or(&settings, "participant_video", Value::Null),
                "join_before_host": get_or(&settings, "join_before_host", Value::Null),
                "mute_upon_entry": get_or(&settings, "mute_upon_entry", Value::Null),
                "waiting_room": get_or(&settings, "waiting_room", Value::Null),
                "auto_recording": get_or(&settings, "auto_recording", Value::Null),
            },
        })
    })
}

fn handler_create_meeting(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let topic = optional_str(&args, "topic", "");
        if topic.is_empty() {
            return error_object("topic is required");
        }
        let start_time = optional_str(&args, "start_time", "");
        let duration = optional_i64(&args, "duration", 60);
        let timezone = optional_str(&args, "timezone", "");
        let agenda = optional_str(&args, "agenda", "");
        let user_id = optional_str(&args, "user_id", "me");

        let mut body = Map::new();
        body.insert("topic".to_string(), json!(topic));
        body.insert(
            "type".to_string(),
            json!(if start_time.is_empty() { 1 } else { 2 }),
        );
        body.insert("duration".to_string(), json!(duration));
        if !start_time.is_empty() {
            body.insert("start_time".to_string(), json!(start_time));
        }
        if !timezone.is_empty() {
            body.insert("timezone".to_string(), json!(timezone));
        }
        if !agenda.is_empty() {
            body.insert("agenda".to_string(), json!(agenda));
        }

        let result = match send(
            &ctx,
            HttpMethod::Post,
            format!("{API_BASE}/users/{user_id}/meetings"),
            Vec::new(),
            Some(Value::Object(body)),
            &token,
        )
        .await
        {
            Ok(result) => result,
            Err(error) => return error,
        };
        if has_error(&result) {
            return result;
        }
        json!({
            "id": get_or(&result, "id", Value::Null),
            "uuid": get_or(&result, "uuid", Value::Null),
            "topic": get_or(&result, "topic", Value::Null),
            "start_time": get_or(&result, "start_time", Value::Null),
            "duration": get_or(&result, "duration", Value::Null),
            "join_url": get_or(&result, "join_url", Value::Null),
            "start_url": get_or(&result, "start_url", Value::Null),
            "password": get_or(&result, "password", Value::Null),
            "created_at": get_or(&result, "created_at", Value::Null),
        })
    })
}

fn handler_delete_meeting(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let meeting_id = optional_str(&args, "meeting_id", "");
        if meeting_id.is_empty() {
            return error_object("meeting_id is required");
        }
        match send(
            &ctx,
            HttpMethod::Delete,
            format!("{API_BASE}/meetings/{meeting_id}"),
            Vec::new(),
            None,
            &token,
        )
        .await
        {
            Ok(result) => result,
            Err(error) => error,
        }
    })
}

fn handler_list_recordings(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let from_date = optional_str(&args, "from_date", "");
        let to_date = optional_str(&args, "to_date", "");
        if from_date.is_empty() || to_date.is_empty() {
            return error_object("from_date and to_date are required (YYYY-MM-DD)");
        }
        let user_id = optional_str(&args, "user_id", "me");
        let page_size = optional_i64(&args, "page_size", 30).min(300);
        let next_page_token = optional_str(&args, "next_page_token", "");

        let mut query = vec![
            ("from".to_string(), from_date),
            ("to".to_string(), to_date),
            ("page_size".to_string(), page_size.to_string()),
        ];
        if !next_page_token.is_empty() {
            query.push(("next_page_token".to_string(), next_page_token));
        }

        let result = match send(
            &ctx,
            HttpMethod::Get,
            format!("{API_BASE}/users/{user_id}/recordings"),
            query,
            None,
            &token,
        )
        .await
        {
            Ok(result) => result,
            Err(error) => return error,
        };
        if has_error(&result) {
            return result;
        }

        let recordings: Vec<Value> = result
            .get("meetings")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .map(|meeting| {
                        let files: Vec<Value> = meeting
                            .get("recording_files")
                            .and_then(Value::as_array)
                            .map(|items| {
                                items
                                    .iter()
                                    .map(|file| {
                                        json!({
                                            "id": get_or(file, "id", Value::Null),
                                            "file_type": get_or(file, "file_type", Value::Null),
                                            "file_size": get_or(file, "file_size", Value::Null),
                                            "recording_type": get_or(file, "recording_type", Value::Null),
                                            "status": get_or(file, "status", Value::Null),
                                            "play_url": get_or(file, "play_url", Value::Null),
                                        })
                                    })
                                    .collect()
                            })
                            .unwrap_or_default();
                        json!({
                            "meeting_id": get_or(meeting, "id", Value::Null),
                            "topic": get_or(meeting, "topic", Value::Null),
                            "start_time": get_or(meeting, "start_time", Value::Null),
                            "duration": get_or(meeting, "duration", Value::Null),
                            "recording_count": get_or(meeting, "recording_count", Value::Null),
                            "total_size": get_or(meeting, "total_size", Value::Null),
                            "recording_files": files,
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();

        let mut output = json!({
            "total_records": get_or(&result, "total_records", json!(0)),
            "count": recordings.len(),
            "recordings": recordings,
        });
        let next = get_or(&result, "next_page_token", json!(""));
        if is_truthy(&next) {
            output["next_page_token"] = next;
        }
        output
    })
}

fn handler_update_meeting(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let meeting_id = optional_str(&args, "meeting_id", "");
        if meeting_id.is_empty() {
            return error_object("meeting_id is required");
        }
        let topic = optional_str(&args, "topic", "");
        let start_time = optional_str(&args, "start_time", "");
        let duration = optional_i64(&args, "duration", 0);
        let timezone = optional_str(&args, "timezone", "");
        let agenda = optional_str(&args, "agenda", "");

        let mut body = Map::new();
        if !topic.is_empty() {
            body.insert("topic".to_string(), json!(topic));
        }
        if !start_time.is_empty() {
            body.insert("start_time".to_string(), json!(start_time));
        }
        if duration > 0 {
            body.insert("duration".to_string(), json!(duration));
        }
        if !timezone.is_empty() {
            body.insert("timezone".to_string(), json!(timezone));
        }
        if !agenda.is_empty() {
            body.insert("agenda".to_string(), json!(agenda));
        }
        if body.is_empty() {
            return error_object("At least one field to update is required");
        }

        match send(
            &ctx,
            HttpMethod::Patch,
            format!("{API_BASE}/meetings/{meeting_id}"),
            Vec::new(),
            Some(Value::Object(body)),
            &token,
        )
        .await
        {
            Ok(result) => result,
            Err(error) => error,
        }
    })
}

fn handler_list_meeting_participants(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let meeting_id = optional_str(&args, "meeting_id", "");
        if meeting_id.is_empty() {
            return error_object("meeting_id is required");
        }
        let page_size = optional_i64(&args, "page_size", 30).min(300);
        let next_page_token = optional_str(&args, "next_page_token", "");

        let mut query = vec![("page_size".to_string(), page_size.to_string())];
        if !next_page_token.is_empty() {
            query.push(("next_page_token".to_string(), next_page_token));
        }

        let result = match send(
            &ctx,
            HttpMethod::Get,
            format!("{API_BASE}/past_meetings/{meeting_id}/participants"),
            query,
            None,
            &token,
        )
        .await
        {
            Ok(result) => result,
            Err(error) => return error,
        };
        if has_error(&result) {
            return result;
        }

        let participants: Vec<Value> = result
            .get("participants")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .map(|participant| {
                        json!({
                            "id": get_or(participant, "id", Value::Null),
                            "name": get_or(participant, "name", Value::Null),
                            "user_email": get_or(participant, "user_email", Value::Null),
                            "join_time": get_or(participant, "join_time", Value::Null),
                            "leave_time": get_or(participant, "leave_time", Value::Null),
                            "duration": get_or(participant, "duration", Value::Null),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();

        let mut output = json!({
            "total_records": get_or(&result, "total_records", json!(0)),
            "count": participants.len(),
            "participants": participants,
        });
        let next = get_or(&result, "next_page_token", json!(""));
        if is_truthy(&next) {
            output["next_page_token"] = next;
        }
        output
    })
}

fn handler_list_meeting_registrants(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let meeting_id = optional_str(&args, "meeting_id", "");
        if meeting_id.is_empty() {
            return error_object("meeting_id is required");
        }
        let status = optional_str(&args, "status", "approved");
        let page_size = optional_i64(&args, "page_size", 30).min(300);
        let next_page_token = optional_str(&args, "next_page_token", "");

        let mut query = vec![
            ("status".to_string(), status),
            ("page_size".to_string(), page_size.to_string()),
        ];
        if !next_page_token.is_empty() {
            query.push(("next_page_token".to_string(), next_page_token));
        }

        let result = match send(
            &ctx,
            HttpMethod::Get,
            format!("{API_BASE}/meetings/{meeting_id}/registrants"),
            query,
            None,
            &token,
        )
        .await
        {
            Ok(result) => result,
            Err(error) => return error,
        };
        if has_error(&result) {
            return result;
        }

        let registrants: Vec<Value> = result
            .get("registrants")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .map(|registrant| {
                        json!({
                            "id": get_or(registrant, "id", Value::Null),
                            "email": get_or(registrant, "email", Value::Null),
                            "first_name": get_or(registrant, "first_name", Value::Null),
                            "last_name": get_or(registrant, "last_name", Value::Null),
                            "status": get_or(registrant, "status", Value::Null),
                            "create_time": get_or(registrant, "create_time", Value::Null),
                            "join_url": get_or(registrant, "join_url", Value::Null),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();

        let mut output = json!({
            "total_records": get_or(&result, "total_records", json!(0)),
            "count": registrants.len(),
            "registrants": registrants,
        });
        let next = get_or(&result, "next_page_token", json!(""));
        if is_truthy(&next) {
            output["next_page_token"] = next;
        }
        output
    })
}

// ---------------------------------------------------------------------------
// Registry
// ---------------------------------------------------------------------------

fn definition(name: &'static str, description: &'static str, params: Vec<ParamDef>) -> ToolDef {
    ToolDef::new(MODULE, name, description, params)
}

fn optional(name: &'static str, json_type: &'static str, default: Value) -> ParamDef {
    ParamDef::optional(name, json_type, default)
}

/// Every tool in this module, in contract order.
pub fn tools() -> Vec<RegisteredTool> {
    vec![
        RegisteredTool::new(
            definition(
                "zoom_create_meeting",
                "Create a new Zoom meeting.",
                vec![
                    ParamDef::required("topic", "string"),
                    optional("start_time", "string", json!("")),
                    optional("duration", "integer", json!(60)),
                    optional("timezone", "string", json!("")),
                    optional("agenda", "string", json!("")),
                    optional("user_id", "string", json!("me")),
                ],
            ),
            handler_create_meeting,
        ),
        RegisteredTool::new(
            definition(
                "zoom_delete_meeting",
                "Delete/cancel a Zoom meeting.",
                vec![ParamDef::required("meeting_id", "string")],
            ),
            handler_delete_meeting,
        ),
        RegisteredTool::new(
            definition(
                "zoom_get_meeting",
                "Get details of a specific Zoom meeting.",
                vec![ParamDef::required("meeting_id", "string")],
            ),
            handler_get_meeting,
        ),
        RegisteredTool::new(
            definition(
                "zoom_get_user",
                "Get Zoom user information.",
                vec![optional("user_id", "string", json!("me"))],
            ),
            handler_get_user,
        ),
        RegisteredTool::new(
            definition(
                "zoom_list_meeting_participants",
                "List participants from a past Zoom meeting.",
                vec![
                    ParamDef::required("meeting_id", "string"),
                    optional("page_size", "integer", json!(30)),
                    optional("next_page_token", "string", json!("")),
                ],
            ),
            handler_list_meeting_participants,
        ),
        RegisteredTool::new(
            definition(
                "zoom_list_meeting_registrants",
                "List registrants for a Zoom meeting (requires registration-enabled meeting).",
                vec![
                    ParamDef::required("meeting_id", "string"),
                    optional("status", "string", json!("approved")),
                    optional("page_size", "integer", json!(30)),
                    optional("next_page_token", "string", json!("")),
                ],
            ),
            handler_list_meeting_registrants,
        ),
        RegisteredTool::new(
            definition(
                "zoom_list_meetings",
                "List Zoom meetings for a user.",
                vec![
                    optional("user_id", "string", json!("me")),
                    optional("type", "string", json!("upcoming")),
                    optional("page_size", "integer", json!(30)),
                    optional("next_page_token", "string", json!("")),
                ],
            ),
            handler_list_meetings,
        ),
        RegisteredTool::new(
            definition(
                "zoom_list_recordings",
                "List cloud recordings for a Zoom user within a date range.",
                vec![
                    ParamDef::required("from_date", "string"),
                    ParamDef::required("to_date", "string"),
                    optional("user_id", "string", json!("me")),
                    optional("page_size", "integer", json!(30)),
                    optional("next_page_token", "string", json!("")),
                ],
            ),
            handler_list_recordings,
        ),
        RegisteredTool::new(
            definition(
                "zoom_update_meeting",
                "Update an existing Zoom meeting.",
                vec![
                    ParamDef::required("meeting_id", "string"),
                    optional("topic", "string", json!("")),
                    optional("start_time", "string", json!("")),
                    optional("duration", "integer", json!(0)),
                    optional("timezone", "string", json!("")),
                    optional("agenda", "string", json!("")),
                ],
            ),
            handler_update_meeting,
        ),
    ]
}
