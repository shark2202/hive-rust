//! Telegram Bot API messages, media and chat administration (13 actions).
//!
//! Trace: TOOL-08. Upstream:
//! `tools/src/aden_tools/tools/telegram_tool/telegram_tool.py`. Credentials:
//! `tools/src/aden_tools/credentials/telegram.py` (`telegram` →
//! `TELEGRAM_BOT_TOKEN`). Contract: `contracts/integration-tools.json` module
//! `telegram_tool`.
//!
//! Parity: every action POSTs JSON to
//! `https://api.telegram.org/bot<token>/<method>` with the single
//! `Content-Type: application/json` header httpx derives from `json=`, the
//! upstream 30 s timeout (`sendVideo` uses 60 s), bodies in upstream insertion
//! order (optional strings added only when truthy), and the raw Telegram JSON
//! response. `get_chat_member_count` projects
//! `{"chat_id": ..., "member_count": <result>}` like upstream.
//!
//! Errors keep the upstream dictionaries: 401/400/403/404/429 texts, the
//! generic `Telegram API error (HTTP <status>): <description|body>`, and
//! `Telegram request timed out` / `Network error: <message>` for transport
//! failures. The bot token is redacted from surfaced transport messages
//! (R-018).
//!
//! Known differences: an undecodable success body returns
//! `{"error": "Invalid JSON response: ..."}` instead of raising; malformed
//! error bodies fall back to the raw text exactly like the upstream `except`
//! branch; a non-object parsed error body also falls back to the raw text
//! (Python's `.get` would raise and hit the same `except`).

use std::time::Duration;

use serde_json::{Map, Value, json};

use crate::catalog::{
    ParamDef, RegisteredTool, ToolContext, ToolDef, error_object, optional_bool, optional_i64,
    optional_str, required_str,
};
use crate::http::{HttpError, HttpMethod, HttpRequest};
use crate::tools::ToolFuture;

/// Upstream module name.
pub const MODULE: &str = "telegram_tool";
/// Telegram Bot API root (the token is appended immediately after `bot`).
pub const API_BASE: &str = "https://api.telegram.org/bot";
/// Upstream timeout for every call except `sendVideo`.
pub const TIMEOUT: Duration = Duration::from_secs(30);
/// Upstream `sendVideo` timeout (`timeout=60.0`, longer upload window).
pub const VIDEO_TIMEOUT: Duration = Duration::from_secs(60);
/// Credential-store key registered by `credentials/telegram.py`.
pub const CREDENTIAL_NAME: &str = "telegram";
/// Environment variable backing the bot token.
pub const ENV_VAR: &str = "TELEGRAM_BOT_TOKEN";

// ---------------------------------------------------------------------------
// Credentials
// ---------------------------------------------------------------------------

fn env_nonempty(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.is_empty())
}

/// Bot token: credential adapter first, environment fallback.
fn bot_token(ctx: &ToolContext) -> Option<String> {
    match ctx.credentials.get(CREDENTIAL_NAME) {
        Some(value) => (!value.is_empty()).then_some(value),
        None => env_nonempty(ENV_VAR),
    }
}

fn auth_error() -> Value {
    json!({
        "error": "Telegram bot token not configured",
        "help": "Set TELEGRAM_BOT_TOKEN environment variable or configure via credential store. Get your token from @BotFather on Telegram.",
    })
}

// ---------------------------------------------------------------------------
// Requests and response handling
// ---------------------------------------------------------------------------

fn headers() -> Vec<(String, String)> {
    vec![("Content-Type".to_string(), "application/json".to_string())]
}

fn base_url(token: &str) -> String {
    format!("{API_BASE}{token}")
}

fn build_post(token: &str, method: &str, body: &Value, timeout: Duration) -> HttpRequest {
    HttpRequest {
        method: HttpMethod::Post,
        url: format!("{}/{method}", base_url(token)),
        query: Vec::new(),
        headers: headers(),
        body: Some(body.to_string()),
        timeout,
        follow_redirects: false,
    }
}

/// Render a JSON scalar the way a Python f-string would.
fn python_str(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null => "None".to_string(),
        other => other.to_string(),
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

/// Required integer argument (`message_id`).
fn required_i64(args: &Map<String, Value>, name: &str) -> Result<i64, Value> {
    match args.get(name) {
        Some(Value::Number(number)) => number
            .as_i64()
            .or_else(|| number.as_f64().map(|value| value as i64))
            .ok_or_else(|| error_object(format!("Invalid integer for '{name}'"))),
        Some(Value::String(text)) => text
            .parse()
            .map_err(|_| error_object(format!("Invalid integer for '{name}'"))),
        Some(Value::Null) | None => {
            Err(error_object(format!("Missing required argument: '{name}'")))
        }
        Some(other) => Err(error_object(format!(
            "Invalid integer for '{name}': {}",
            other
        ))),
    }
}

/// Python `', '.join(sorted(VALID_ACTIONS))`.
pub const VALID_ACTIONS: &[&str] = &[
    "choose_sticker",
    "find_location",
    "record_video",
    "record_voice",
    "typing",
    "upload_document",
    "upload_photo",
    "upload_video",
    "upload_voice",
];

/// Upstream `{detail!r}` for a string (single quotes, escaped).
fn python_repr(text: &str) -> String {
    let mut repr = String::with_capacity(text.len() + 2);
    repr.push('\'');
    for character in text.chars() {
        match character {
            '\\' => repr.push_str("\\\\"),
            '\'' => repr.push_str("\\'"),
            '\n' => repr.push_str("\\n"),
            '\r' => repr.push_str("\\r"),
            '\t' => repr.push_str("\\t"),
            other => repr.push(other),
        }
    }
    repr.push('\'');
    repr
}

/// Extract the upstream `response.json().get("description", response.text)`
/// fallback used by the 400 and generic `>= 400` branches.
fn error_detail(body: &str) -> String {
    match serde_json::from_str::<Value>(body) {
        Ok(Value::Object(map)) => map
            .get("description")
            .map_or_else(|| body.to_string(), python_str),
        _ => body.to_string(),
    }
}

/// Upstream `_handle_response`.
fn handle_response(status: u16, body: &str) -> Value {
    match status {
        401 => error_object("Invalid Telegram bot token"),
        400 => error_object(format!("Bad request: {}", error_detail(body))),
        403 => error_object("Bot was blocked by the user or lacks permissions"),
        404 => error_object("Chat not found"),
        429 => error_object("Rate limit exceeded. Try again later."),
        status if status >= 400 => error_object(format!(
            "Telegram API error (HTTP {status}): {}",
            error_detail(body)
        )),
        _ => match serde_json::from_str::<Value>(body) {
            Ok(value) => value,
            Err(_) => error_object(format!("Invalid JSON response: {body}")),
        },
    }
}

/// Map a transport failure with token redaction (R-018).
fn transport_error(error: HttpError, token: &str) -> Value {
    match error {
        HttpError::Timeout => error_object("Telegram request timed out"),
        HttpError::Network(message) | HttpError::Other(message) => {
            let message = message.replace(token, "[REDACTED]");
            error_object(format!("Network error: {message}"))
        }
    }
}

async fn send_value(ctx: &ToolContext, request: HttpRequest, token: &str) -> Value {
    match ctx.http.send(request).await {
        Ok(response) => handle_response(response.status, &response.body),
        Err(error) => transport_error(error, token),
    }
}

/// Resolve the token or return the upstream missing-credential object.
fn client(ctx: &ToolContext) -> Result<String, Value> {
    bot_token(ctx).ok_or_else(auth_error)
}

/// Python `result.get("result", ...)`.
fn get_or(value: &Value, key: &str, default: Value) -> Value {
    value.get(key).cloned().unwrap_or(default)
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

fn handler_send_message(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Ok(token) = client(&ctx) else {
            return auth_error();
        };
        let Ok(chat_id) = required_str(&args, "chat_id") else {
            return error_object("Missing required argument: 'chat_id'");
        };
        let Ok(text) = required_str(&args, "text") else {
            return error_object("Missing required argument: 'text'");
        };
        let mut payload = Map::new();
        payload.insert("chat_id".to_string(), json!(chat_id));
        payload.insert("text".to_string(), json!(text));
        payload.insert(
            "disable_notification".to_string(),
            json!(optional_bool(&args, "disable_notification", false)),
        );
        if let Some(parse_mode) = optional_truthy_string(&args, "parse_mode") {
            payload.insert("parse_mode".to_string(), json!(parse_mode));
        }
        let body = Value::Object(payload);
        send_value(
            &ctx,
            build_post(&token, "sendMessage", &body, TIMEOUT),
            &token,
        )
        .await
    })
}

fn handler_send_document(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Ok(token) = client(&ctx) else {
            return auth_error();
        };
        let Ok(chat_id) = required_str(&args, "chat_id") else {
            return error_object("Missing required argument: 'chat_id'");
        };
        let Ok(document) = required_str(&args, "document") else {
            return error_object("Missing required argument: 'document'");
        };
        let mut payload = Map::new();
        payload.insert("chat_id".to_string(), json!(chat_id));
        payload.insert("document".to_string(), json!(document));
        if let Some(caption) = optional_truthy_string(&args, "caption") {
            payload.insert("caption".to_string(), json!(caption));
        }
        if let Some(parse_mode) = optional_truthy_string(&args, "parse_mode") {
            payload.insert("parse_mode".to_string(), json!(parse_mode));
        }
        let body = Value::Object(payload);
        send_value(
            &ctx,
            build_post(&token, "sendDocument", &body, TIMEOUT),
            &token,
        )
        .await
    })
}

fn handler_edit_message(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Ok(token) = client(&ctx) else {
            return auth_error();
        };
        let Ok(chat_id) = required_str(&args, "chat_id") else {
            return error_object("Missing required argument: 'chat_id'");
        };
        let Ok(message_id) = required_i64(&args, "message_id") else {
            return error_object("Missing required argument: 'message_id'");
        };
        let Ok(text) = required_str(&args, "text") else {
            return error_object("Missing required argument: 'text'");
        };
        let mut payload = Map::new();
        payload.insert("chat_id".to_string(), json!(chat_id));
        payload.insert("message_id".to_string(), json!(message_id));
        payload.insert("text".to_string(), json!(text));
        if let Some(parse_mode) = optional_truthy_string(&args, "parse_mode") {
            payload.insert("parse_mode".to_string(), json!(parse_mode));
        }
        let body = Value::Object(payload);
        send_value(
            &ctx,
            build_post(&token, "editMessageText", &body, TIMEOUT),
            &token,
        )
        .await
    })
}

fn handler_delete_message(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Ok(token) = client(&ctx) else {
            return auth_error();
        };
        let Ok(chat_id) = required_str(&args, "chat_id") else {
            return error_object("Missing required argument: 'chat_id'");
        };
        let Ok(message_id) = required_i64(&args, "message_id") else {
            return error_object("Missing required argument: 'message_id'");
        };
        let body = json!({"chat_id": chat_id, "message_id": message_id});
        send_value(
            &ctx,
            build_post(&token, "deleteMessage", &body, TIMEOUT),
            &token,
        )
        .await
    })
}

fn handler_forward_message(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Ok(token) = client(&ctx) else {
            return auth_error();
        };
        let Ok(chat_id) = required_str(&args, "chat_id") else {
            return error_object("Missing required argument: 'chat_id'");
        };
        let Ok(from_chat_id) = required_str(&args, "from_chat_id") else {
            return error_object("Missing required argument: 'from_chat_id'");
        };
        let Ok(message_id) = required_i64(&args, "message_id") else {
            return error_object("Missing required argument: 'message_id'");
        };
        let body = json!({
            "chat_id": chat_id,
            "from_chat_id": from_chat_id,
            "message_id": message_id,
            "disable_notification": optional_bool(&args, "disable_notification", false),
        });
        send_value(
            &ctx,
            build_post(&token, "forwardMessage", &body, TIMEOUT),
            &token,
        )
        .await
    })
}

fn handler_send_photo(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Ok(token) = client(&ctx) else {
            return auth_error();
        };
        let Ok(chat_id) = required_str(&args, "chat_id") else {
            return error_object("Missing required argument: 'chat_id'");
        };
        let Ok(photo) = required_str(&args, "photo") else {
            return error_object("Missing required argument: 'photo'");
        };
        let mut payload = Map::new();
        payload.insert("chat_id".to_string(), json!(chat_id));
        payload.insert("photo".to_string(), json!(photo));
        if let Some(caption) = optional_truthy_string(&args, "caption") {
            payload.insert("caption".to_string(), json!(caption));
        }
        if let Some(parse_mode) = optional_truthy_string(&args, "parse_mode") {
            payload.insert("parse_mode".to_string(), json!(parse_mode));
        }
        let body = Value::Object(payload);
        send_value(
            &ctx,
            build_post(&token, "sendPhoto", &body, TIMEOUT),
            &token,
        )
        .await
    })
}

fn handler_send_chat_action(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let action = optional_str(&args, "action", "typing");
        if !VALID_ACTIONS.contains(&action.as_str()) {
            return json!({
                "error": format!("Invalid action: {}", python_repr(&action)),
                "help": format!("Must be one of: {}", VALID_ACTIONS.join(", ")),
            });
        }
        let Ok(token) = client(&ctx) else {
            return auth_error();
        };
        let Ok(chat_id) = required_str(&args, "chat_id") else {
            return error_object("Missing required argument: 'chat_id'");
        };
        let body = json!({"chat_id": chat_id, "action": action});
        send_value(
            &ctx,
            build_post(&token, "sendChatAction", &body, TIMEOUT),
            &token,
        )
        .await
    })
}

fn handler_get_chat(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Ok(token) = client(&ctx) else {
            return auth_error();
        };
        let Ok(chat_id) = required_str(&args, "chat_id") else {
            return error_object("Missing required argument: 'chat_id'");
        };
        let body = json!({"chat_id": chat_id});
        send_value(&ctx, build_post(&token, "getChat", &body, TIMEOUT), &token).await
    })
}

fn handler_pin_message(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Ok(token) = client(&ctx) else {
            return auth_error();
        };
        let Ok(chat_id) = required_str(&args, "chat_id") else {
            return error_object("Missing required argument: 'chat_id'");
        };
        let Ok(message_id) = required_i64(&args, "message_id") else {
            return error_object("Missing required argument: 'message_id'");
        };
        let body = json!({
            "chat_id": chat_id,
            "message_id": message_id,
            "disable_notification": optional_bool(&args, "disable_notification", false),
        });
        send_value(
            &ctx,
            build_post(&token, "pinChatMessage", &body, TIMEOUT),
            &token,
        )
        .await
    })
}

fn handler_unpin_message(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Ok(token) = client(&ctx) else {
            return auth_error();
        };
        let Ok(chat_id) = required_str(&args, "chat_id") else {
            return error_object("Missing required argument: 'chat_id'");
        };
        let message_id = optional_i64(&args, "message_id", 0);
        let mut payload = Map::new();
        payload.insert("chat_id".to_string(), json!(chat_id));
        if message_id != 0 {
            payload.insert("message_id".to_string(), json!(message_id));
        }
        let body = Value::Object(payload);
        send_value(
            &ctx,
            build_post(&token, "unpinChatMessage", &body, TIMEOUT),
            &token,
        )
        .await
    })
}

fn handler_get_chat_member_count(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Ok(token) = client(&ctx) else {
            return auth_error();
        };
        let Ok(chat_id) = required_str(&args, "chat_id") else {
            return error_object("Missing required argument: 'chat_id'");
        };
        let body = json!({"chat_id": chat_id});
        let result = send_value(
            &ctx,
            build_post(&token, "getChatMemberCount", &body, TIMEOUT),
            &token,
        )
        .await;
        if result.get("error").is_some() {
            return result;
        }
        let count = if result.is_object() {
            get_or(&result, "result", json!(0))
        } else {
            result
        };
        json!({"chat_id": chat_id, "member_count": count})
    })
}

fn handler_send_video(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Ok(token) = client(&ctx) else {
            return auth_error();
        };
        let Ok(chat_id) = required_str(&args, "chat_id") else {
            return error_object("Missing required argument: 'chat_id'");
        };
        let Ok(video) = required_str(&args, "video") else {
            return error_object("Missing required argument: 'video'");
        };
        let mut payload = Map::new();
        payload.insert("chat_id".to_string(), json!(chat_id));
        payload.insert("video".to_string(), json!(video));
        if let Some(caption) = optional_truthy_string(&args, "caption") {
            payload.insert("caption".to_string(), json!(caption));
        }
        if let Some(parse_mode) = optional_truthy_string(&args, "parse_mode") {
            payload.insert("parse_mode".to_string(), json!(parse_mode));
        }
        let duration = optional_i64(&args, "duration", 0);
        if duration > 0 {
            payload.insert("duration".to_string(), json!(duration));
        }
        let body = Value::Object(payload);
        send_value(
            &ctx,
            build_post(&token, "sendVideo", &body, VIDEO_TIMEOUT),
            &token,
        )
        .await
    })
}

fn handler_set_chat_description(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Ok(chat_id) = required_str(&args, "chat_id") else {
            return error_object("Missing required argument: 'chat_id'");
        };
        let Ok(description) = required_str(&args, "description") else {
            return error_object("Missing required argument: 'description'");
        };
        // Python `len()` counts characters (R-014/R-013).
        if description.chars().count() > 255 {
            return error_object("Description cannot exceed 255 characters");
        }
        let Ok(token) = client(&ctx) else {
            return auth_error();
        };
        let body = json!({"chat_id": chat_id, "description": description});
        send_value(
            &ctx,
            build_post(&token, "setChatDescription", &body, TIMEOUT),
            &token,
        )
        .await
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
                "telegram_send_message",
                "Send a message to a Telegram chat.",
                vec![
                    ParamDef::required("chat_id", "string"),
                    ParamDef::required("text", "string"),
                    ParamDef::optional("parse_mode", "string", json!("")),
                    ParamDef::optional("disable_notification", "boolean", json!(false)),
                ],
            ),
            handler_send_message,
        ),
        RegisteredTool::new(
            definition(
                "telegram_send_document",
                "Send a document to a Telegram chat.",
                vec![
                    ParamDef::required("chat_id", "string"),
                    ParamDef::required("document", "string"),
                    ParamDef::optional("caption", "string", json!("")),
                    ParamDef::optional("parse_mode", "string", json!("")),
                ],
            ),
            handler_send_document,
        ),
        RegisteredTool::new(
            definition(
                "telegram_edit_message",
                "Edit a previously sent message.",
                vec![
                    ParamDef::required("chat_id", "string"),
                    ParamDef::required("message_id", "integer"),
                    ParamDef::required("text", "string"),
                    ParamDef::optional("parse_mode", "string", json!("")),
                ],
            ),
            handler_edit_message,
        ),
        RegisteredTool::new(
            definition(
                "telegram_delete_message",
                "Delete a message from a Telegram chat.",
                vec![
                    ParamDef::required("chat_id", "string"),
                    ParamDef::required("message_id", "integer"),
                ],
            ),
            handler_delete_message,
        ),
        RegisteredTool::new(
            definition(
                "telegram_forward_message",
                "Forward a message from one chat to another.",
                vec![
                    ParamDef::required("chat_id", "string"),
                    ParamDef::required("from_chat_id", "string"),
                    ParamDef::required("message_id", "integer"),
                    ParamDef::optional("disable_notification", "boolean", json!(false)),
                ],
            ),
            handler_forward_message,
        ),
        RegisteredTool::new(
            definition(
                "telegram_send_photo",
                "Send a photo to a Telegram chat.",
                vec![
                    ParamDef::required("chat_id", "string"),
                    ParamDef::required("photo", "string"),
                    ParamDef::optional("caption", "string", json!("")),
                    ParamDef::optional("parse_mode", "string", json!("")),
                ],
            ),
            handler_send_photo,
        ),
        RegisteredTool::new(
            definition(
                "telegram_send_chat_action",
                "Show a chat action indicator (e.g. \"typing...\") to the user.",
                vec![
                    ParamDef::required("chat_id", "string"),
                    ParamDef::optional("action", "string", json!("typing")),
                ],
            ),
            handler_send_chat_action,
        ),
        RegisteredTool::new(
            definition(
                "telegram_get_chat",
                "Get information about a Telegram chat.",
                vec![ParamDef::required("chat_id", "string")],
            ),
            handler_get_chat,
        ),
        RegisteredTool::new(
            definition(
                "telegram_pin_message",
                "Pin a message in a Telegram chat.",
                vec![
                    ParamDef::required("chat_id", "string"),
                    ParamDef::required("message_id", "integer"),
                    ParamDef::optional("disable_notification", "boolean", json!(false)),
                ],
            ),
            handler_pin_message,
        ),
        RegisteredTool::new(
            definition(
                "telegram_unpin_message",
                "Unpin a message in a Telegram chat.",
                vec![
                    ParamDef::required("chat_id", "string"),
                    ParamDef::optional("message_id", "integer", json!(0)),
                ],
            ),
            handler_unpin_message,
        ),
        RegisteredTool::new(
            definition(
                "telegram_get_chat_member_count",
                "Get the number of members in a Telegram chat.",
                vec![ParamDef::required("chat_id", "string")],
            ),
            handler_get_chat_member_count,
        ),
        RegisteredTool::new(
            definition(
                "telegram_send_video",
                "Send a video to a Telegram chat.",
                vec![
                    ParamDef::required("chat_id", "string"),
                    ParamDef::required("video", "string"),
                    ParamDef::optional("caption", "string", json!("")),
                    ParamDef::optional("parse_mode", "string", json!("")),
                    ParamDef::optional("duration", "integer", json!(0)),
                ],
            ),
            handler_send_video,
        ),
        RegisteredTool::new(
            definition(
                "telegram_set_chat_description",
                "Change the description of a Telegram group, supergroup, or channel.",
                vec![
                    ParamDef::required("chat_id", "string"),
                    ParamDef::required("description", "string"),
                ],
            ),
            handler_set_chat_description,
        ),
    ]
}
