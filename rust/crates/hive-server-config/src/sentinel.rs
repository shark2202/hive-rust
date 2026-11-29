//! Sentinel configuration and channel-connect routes.
//!
//! Trace: SRV-07. Upstream: `framework/server/routes_sentinel.py`.
//! Reference: `go_hive/go-hive/internal/server/routes_sentinel.go`.
//! Contract: `contracts/openapi.json` (`/api/colony/{colony_id}/notifications*`,
//! `/api/sentinel/*`).
//!
//! Tokens are only ever checked for presence or sent to the channel API; no
//! response carries a token, and transport errors are redacted before they can
//! echo a bot token embedded in the request URL (R-018).

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::Response;
use hive_sentinel::store::{NotificationsConfig, NotificationsUpdate, StoreError};
use hive_sentinel::{HttpRequest, Store, SystemClock};
use serde_json::{Map, Value, json};

use crate::py;
use crate::responses::{bad_request, internal, json as json_response, not_found, parse_json};
use crate::state::GroupState;

const VALID_CHANNELS: &[&str] = &["hive", "telegram", "slack"];

fn store(state: &GroupState) -> Store {
    Store::new(state.home().clone(), Arc::new(SystemClock))
}

fn colony_missing(state: &GroupState, colony_id: &str) -> bool {
    !state
        .home()
        .colonies_dir()
        .join(colony_id)
        .join("metadata.json")
        .exists()
}

fn validate_colony(colony_id: &str) -> Option<Response> {
    if hive_sentinel::store::valid_colony_store_id(colony_id) {
        None
    } else {
        Some(bad_request("Invalid colony_id"))
    }
}

fn config_payload(state: &GroupState, colony_id: &str, cfg: &NotificationsConfig) -> Value {
    let target = if cfg.target.is_empty() {
        Value::Object(Map::new())
    } else {
        Value::Object(cfg.target.clone())
    };
    let thread = if cfg.thread.is_empty() {
        Value::Object(Map::new())
    } else {
        Value::Object(cfg.thread.clone())
    };
    let allowlist: Vec<Value> = cfg
        .allowlist
        .iter()
        .map(|entry| Value::String(entry.clone()))
        .collect();
    json!({
        "colony_id": colony_id,
        "sentinel_enabled": cfg.sentinel_enabled,
        "channel": cfg.channel,
        "target": target,
        "allowlist": allowlist,
        "thread": thread,
        "classify_after_seconds": cfg
            .classify_after_seconds
            .map_or(Value::Null, Value::from),
        "credentials": state.channel_status(),
    })
}

fn store_error_response(err: StoreError) -> Response {
    match err {
        StoreError::ColonyNotFound(colony_id) => {
            not_found(format!("Colony '{colony_id}' not found"))
        }
        StoreError::InvalidColonyId(_) => bad_request("Invalid colony_id"),
        StoreError::Io(_) | StoreError::Json(_) => internal(),
    }
}

/// Parity: `handle_get_notifications`.
pub async fn get_notifications(
    State(state): State<GroupState>,
    Path(colony_id): Path<String>,
) -> Response {
    if let Some(response) = validate_colony(&colony_id) {
        return response;
    }
    if colony_missing(&state, &colony_id) {
        return not_found(format!("Colony '{colony_id}' not found"));
    }
    let cfg = store(&state).load_notifications_config(&colony_id);
    json_response(StatusCode::OK, config_payload(&state, &colony_id, &cfg))
}

/// Parity: `handle_put_notifications`.
pub async fn put_notifications(
    State(state): State<GroupState>,
    Path(colony_id): Path<String>,
    body: Bytes,
) -> Response {
    if let Some(response) = validate_colony(&colony_id) {
        return response;
    }
    if colony_missing(&state, &colony_id) {
        return not_found(format!("Colony '{colony_id}' not found"));
    }
    let Some(value) = parse_json(&body) else {
        return bad_request("Invalid JSON body");
    };
    let Value::Object(body) = value else {
        return bad_request("Body must be a JSON object");
    };

    let channel = py::str_or_empty(body.get("channel"));
    let enabled = body.get("sentinel_enabled").is_some_and(py::truthy);
    if enabled && !VALID_CHANNELS.contains(&channel.as_str()) {
        return bad_request("channel must be 'telegram' or 'slack' when enabled");
    }
    let target = match body.get("target") {
        Some(Value::Object(target)) => target.clone(),
        _ => Map::new(),
    };
    let allow = match body.get("allowlist") {
        Some(value) if py::truthy(value) => match value {
            Value::Array(items) => items.iter().map(py::py_str).collect::<Vec<String>>(),
            _ => return bad_request("allowlist must be a list"),
        },
        _ => Vec::new(),
    };
    let classify_after_seconds = match body.get("classify_after_seconds") {
        None | Some(Value::Null) => None,
        Some(raw) => {
            let Some(parsed) = py::python_float(raw) else {
                return bad_request("classify_after_seconds must be a number or null");
            };
            if parsed <= 0.0 {
                return bad_request("classify_after_seconds must be positive");
            }
            Some(parsed)
        }
    };

    let update = NotificationsUpdate {
        sentinel_enabled: enabled,
        channel: (!channel.is_empty()).then_some(channel),
        target,
        allowlist: allow,
        classify_after_seconds,
    };
    if let Err(err) = store(&state).update_notifications_config(&colony_id, update) {
        return store_error_response(err);
    }
    state.runtime().refresh_sentinel_listeners();

    let cfg = store(&state).load_notifications_config(&colony_id);
    json_response(StatusCode::OK, config_payload(&state, &colony_id, &cfg))
}

/// Parity: `handle_test_notification`.
pub async fn test_notification(
    State(state): State<GroupState>,
    Path(colony_id): Path<String>,
    body: Bytes,
) -> Response {
    if let Some(response) = validate_colony(&colony_id) {
        return response;
    }
    if colony_missing(&state, &colony_id) {
        return not_found(format!("Colony '{colony_id}' not found"));
    }
    let cfg = store(&state).load_notifications_config(&colony_id);
    let body = match parse_json(&body) {
        Some(Value::Object(body)) => body,
        _ => Map::new(),
    };
    let channel = {
        let chosen = py::str_or_empty(body.get("channel"));
        if chosen.is_empty() {
            cfg.channel.clone()
        } else {
            chosen
        }
    };
    let target = match body.get("target") {
        Some(Value::Object(target)) if !target.is_empty() => target.clone(),
        _ => cfg.target.clone(),
    };
    if !VALID_CHANNELS.contains(&channel.as_str()) || target.is_empty() {
        return bad_request("channel and target required to send a test");
    }
    let text = format!(
        "✅ Sentinel test for colony \"{colony_id}\". If you can read this, replies will reach the queen."
    );
    let result = state
        .notifier()
        .send(&channel, &target, &text, None, None)
        .await;
    json_response(
        StatusCode::OK,
        json!({
            "ok": result.ok,
            "message_id": result.message_id.map_or(Value::Null, Value::String),
            "error": result.error.map_or(Value::Null, Value::String),
        }),
    )
}

/// Parity: `handle_credential_status`.
pub async fn credential_status(State(state): State<GroupState>) -> Response {
    json_response(StatusCode::OK, state.channel_status())
}

fn object_field<'a>(data: &'a Value, key: &str) -> Option<&'a Map<String, Value>> {
    data.get(key).and_then(Value::as_object)
}

fn field_or(data: &Value, key: &str, fallback: &str) -> Value {
    match data.get(key) {
        Some(value) => value.clone(),
        None => Value::String(fallback.to_string()),
    }
}

async fn http_json(
    state: &GroupState,
    method: &str,
    url: &str,
    headers: Vec<(String, String)>,
    token: &str,
) -> Result<Value, String> {
    let request = HttpRequest {
        method: method.to_string(),
        url: url.to_string(),
        headers,
        body: None,
    };
    let response = state
        .http_transport()
        .send(request)
        .await
        .map_err(|message| py::redact(&message, token))?;
    serde_json::from_slice::<Value>(&response.body).map_err(|_| "response is not JSON".to_string())
}

/// Parity: `handle_telegram_validate`.
pub async fn telegram_validate(State(state): State<GroupState>, body: Bytes) -> Response {
    let body = match parse_json(&body) {
        Some(Value::Object(body)) => body,
        _ => Map::new(),
    };
    let token = match body.get("token").filter(|value| py::truthy(value)) {
        Some(token) => py::py_str(token),
        None => state.telegram_token().unwrap_or_default(),
    };
    if token.is_empty() {
        return json_response(
            StatusCode::BAD_REQUEST,
            json!({"ok": false, "error": "no token provided or saved"}),
        );
    }
    let url = format!("{}/bot{}/getMe", state.telegram_api_base(), token);
    let data = match http_json(&state, "GET", &url, Vec::new(), &token).await {
        Ok(data) => data,
        Err(message) => {
            return json_response(StatusCode::OK, json!({"ok": false, "error": message}));
        }
    };
    if !data.get("ok").is_some_and(py::truthy) {
        return json_response(
            StatusCode::OK,
            json!({"ok": false, "error": field_or(&data, "description", "invalid token")}),
        );
    }
    let result = object_field(&data, "result");
    json_response(
        StatusCode::OK,
        json!({
            "ok": true,
            "bot_username": result
                .and_then(|result| result.get("username"))
                .cloned()
                .unwrap_or(Value::Null),
            "bot_name": result
                .and_then(|result| result.get("first_name"))
                .cloned()
                .unwrap_or(Value::Null),
        }),
    )
}

fn string_id(value: Option<&Value>) -> Value {
    match value {
        None | Some(Value::Null) => Value::Null,
        Some(value) => Value::String(py::py_str(value)),
    }
}

/// Parity: `handle_telegram_detect_chat`.
pub async fn telegram_detect_chat(State(state): State<GroupState>) -> Response {
    let Some(token) = state.telegram_token().filter(|token| !token.is_empty()) else {
        return json_response(
            StatusCode::BAD_REQUEST,
            json!({"ok": false, "error": "save the bot token first"}),
        );
    };
    // `offset=-1&limit=1&allowed_updates=["message"]`, percent-encoded.
    let url = format!(
        "{}/bot{}/getUpdates?offset=-1&limit=1&allowed_updates=%5B%22message%22%5D",
        state.telegram_api_base(),
        token
    );
    let data = match http_json(&state, "GET", &url, Vec::new(), &token).await {
        Ok(data) => data,
        Err(message) => {
            return json_response(StatusCode::OK, json!({"ok": false, "error": message}));
        }
    };
    if !data.get("ok").is_some_and(py::truthy) {
        return json_response(
            StatusCode::OK,
            json!({"ok": false, "error": field_or(&data, "description", "getUpdates failed")}),
        );
    }
    let updates = data.get("result").and_then(Value::as_array);
    let Some(update) = updates.and_then(|updates| updates.last()) else {
        return json_response(
            StatusCode::OK,
            json!({
                "ok": false,
                "pending": true,
                "error": "No message yet — send any message to your bot, then retry.",
            }),
        );
    };
    let message = update.get("message").and_then(Value::as_object);
    let chat = message
        .and_then(|message| message.get("chat"))
        .and_then(Value::as_object);
    let sender = message
        .and_then(|message| message.get("from"))
        .and_then(Value::as_object);
    let chat_title = chat
        .and_then(|chat| {
            ["title", "first_name", "username"]
                .iter()
                .find_map(|key| chat.get(*key).filter(|value| py::truthy(value)).cloned())
        })
        .unwrap_or(Value::Null);
    let sender_name = sender
        .and_then(|sender| {
            ["username", "first_name"]
                .iter()
                .find_map(|key| sender.get(*key).filter(|value| py::truthy(value)).cloned())
        })
        .unwrap_or(Value::Null);
    json_response(
        StatusCode::OK,
        json!({
            "ok": true,
            "chat_id": string_id(chat.and_then(|chat| chat.get("id"))),
            "chat_title": chat_title,
            "sender_id": string_id(sender.and_then(|sender| sender.get("id"))),
            "sender_name": sender_name,
        }),
    )
}

/// Parity: `handle_slack_validate`.
pub async fn slack_validate(State(state): State<GroupState>, body: Bytes) -> Response {
    let body = match parse_json(&body) {
        Some(Value::Object(body)) => body,
        _ => Map::new(),
    };
    let token = match body.get("token").filter(|value| py::truthy(value)) {
        Some(token) => py::py_str(token),
        None => state.slack_bot_token().unwrap_or_default(),
    };
    if token.is_empty() {
        return json_response(
            StatusCode::BAD_REQUEST,
            json!({"ok": false, "error": "no token provided or saved"}),
        );
    }
    let url = format!("{}/auth.test", state.slack_api_base());
    let data = match http_json(
        &state,
        "POST",
        &url,
        vec![("Authorization".to_string(), format!("Bearer {token}"))],
        &token,
    )
    .await
    {
        Ok(data) => data,
        Err(message) => {
            return json_response(StatusCode::OK, json!({"ok": false, "error": message}));
        }
    };
    if !data.get("ok").is_some_and(py::truthy) {
        return json_response(
            StatusCode::OK,
            json!({"ok": false, "error": field_or(&data, "error", "invalid token")}),
        );
    }
    json_response(
        StatusCode::OK,
        json!({
            "ok": true,
            "team": data.get("team").cloned().unwrap_or(Value::Null),
            "bot_user": data.get("user").cloned().unwrap_or(Value::Null),
        }),
    )
}
