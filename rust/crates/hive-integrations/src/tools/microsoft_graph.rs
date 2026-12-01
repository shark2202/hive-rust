//! Microsoft Graph Outlook, Teams and OneDrive operations (11 actions).
//!
//! Trace: TOOL-08. Upstream:
//! `tools/src/aden_tools/tools/microsoft_graph_tool/microsoft_graph_tool.py`.
//! Credentials: `tools/src/aden_tools/credentials/microsoft_graph.py`
//! (`microsoft_graph` → `MICROSOFT_GRAPH_ACCESS_TOKEN`). Contract:
//! `contracts/integration-tools.json` module `microsoft_graph_tool`.
//!
//! Parity: every action calls `https://graph.microsoft.com/v1.0` with
//! `Authorization: Bearer <token>` plus `Content-Type: application/json` (the
//! download step sends only `Authorization`), a 30 s timeout (downloads and
//! uploads use 60 s, downloads follow redirects), the upstream query order
//! (`$top`, `$select`, `$orderby`, `$filter`, `$search`), bodies in upstream
//! key order, the GET `/ POST status tables (202 → `{"status":"accepted"}`,
//! empty 2xx body → `{"status":"success"}`), and the upstream projections
//! (`value`, nested `from`/`emailAddress`, `body`, OneDrive `file`/`folder`
//! detection, base64 or text download content).
//!
//! Errors keep the upstream dictionaries: 401/403 texts, `Microsoft Graph API
//! error <status>: <first 500 chars>` for other statuses, the required-argument
//! texts, `Download failed with status <status>`, `Upload failed with status
//! <status>: <first 500 chars>`, `Request to Microsoft Graph API timed out`,
//! `File download timed out`, `File upload timed out`, and the
//! `Microsoft Graph API request failed: ...` / `Download failed: ...` /
//! `Upload failed: ...` transport texts. The access token is redacted from
//! surfaced messages (R-018).
//!
//! Known differences: an undecodable success body returns the upstream
//! `Microsoft Graph API request failed: <serde message>` text instead of
//! raising; malformed members fall back to the projection defaults instead of
//! raising `AttributeError`; UTF-8 decoding of text downloads is lossy.

use std::time::Duration;

use base64::Engine as _;
use serde_json::{Map, Value, json};

use crate::catalog::{
    ParamDef, RegisteredTool, ToolContext, ToolDef, error_object, optional_bool, optional_i64,
    optional_str, required_str,
};
use crate::http::{HttpError, HttpMethod, HttpRequest};
use crate::tools::ToolFuture;

/// Upstream module name.
pub const MODULE: &str = "microsoft_graph_tool";
/// Microsoft Graph v1.0 root.
pub const API_BASE: &str = "https://graph.microsoft.com/v1.0";
/// Upstream API timeout.
pub const TIMEOUT: Duration = Duration::from_secs(30);
/// Upstream download/upload timeout.
pub const FILE_TIMEOUT: Duration = Duration::from_secs(60);
/// Credential-store key registered by `credentials/microsoft_graph.py`.
pub const CREDENTIAL_NAME: &str = "microsoft_graph";
/// Environment variable backing the OAuth access token.
pub const ENV_VAR: &str = "MICROSOFT_GRAPH_ACCESS_TOKEN";

// ---------------------------------------------------------------------------
// Credentials
// ---------------------------------------------------------------------------

fn env_nonempty(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.is_empty())
}

fn access_token(ctx: &ToolContext) -> Option<String> {
    match ctx.credentials.get(CREDENTIAL_NAME) {
        Some(value) => (!value.is_empty()).then_some(value),
        None => env_nonempty(ENV_VAR),
    }
}

fn auth_error() -> Value {
    json!({
        "error": "MICROSOFT_GRAPH_ACCESS_TOKEN not set",
        "help": "Register an app at https://portal.azure.com/#blade/Microsoft_AAD_RegisteredApps/ApplicationsListBlade",
    })
}

fn client(ctx: &ToolContext) -> Result<String, Value> {
    access_token(ctx).ok_or_else(auth_error)
}

// ---------------------------------------------------------------------------
// Requests and JSON helpers
// ---------------------------------------------------------------------------

fn headers(token: &str) -> Vec<(String, String)> {
    vec![
        ("Authorization".to_string(), format!("Bearer {token}")),
        ("Content-Type".to_string(), "application/json".to_string()),
    ]
}

fn query_pairs(params: &[(&str, String)]) -> Vec<(String, String)> {
    params
        .iter()
        .map(|(name, value)| ((*name).to_string(), value.clone()))
        .collect()
}

fn build_get(token: &str, endpoint: &str, params: &[(&str, String)]) -> HttpRequest {
    HttpRequest {
        method: HttpMethod::Get,
        url: format!("{API_BASE}/{endpoint}"),
        query: query_pairs(params),
        headers: headers(token),
        body: None,
        timeout: TIMEOUT,
        follow_redirects: false,
    }
}

fn build_post(token: &str, endpoint: &str, body: &Value) -> HttpRequest {
    HttpRequest {
        method: HttpMethod::Post,
        url: format!("{API_BASE}/{endpoint}"),
        query: Vec::new(),
        headers: headers(token),
        body: Some(body.to_string()),
        timeout: TIMEOUT,
        follow_redirects: false,
    }
}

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

fn array_or(value: &Value, key: &str) -> Vec<Value> {
    value
        .get(key)
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

/// Render a JSON scalar the way a Python f-string would.
fn python_str(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null => "None".to_string(),
        other => other.to_string(),
    }
}

/// Python `text[:limit]` on decoded characters.
fn truncate_chars(text: &str, limit: usize) -> String {
    text.chars().take(limit).collect()
}

fn redact(message: String, token: &str) -> String {
    message.replace(token, "[REDACTED]")
}

/// Upstream `_get` status table.
fn handle_get(status: u16, body: &str) -> Value {
    match status {
        401 => error_object("Unauthorized. Access token may be expired or invalid."),
        403 => error_object(format!(
            "Forbidden. Missing required permission scope. Details: {}",
            truncate_chars(body, 300)
        )),
        200 => match serde_json::from_str::<Value>(body) {
            Ok(value) => value,
            Err(error) => error_object(format!("Microsoft Graph API request failed: {error}")),
        },
        status => error_object(format!(
            "Microsoft Graph API error {status}: {}",
            truncate_chars(body, 500)
        )),
    }
}

/// Upstream `_post` status table.
fn handle_post(status: u16, body: &str) -> Value {
    match status {
        401 => error_object("Unauthorized. Access token may be expired or invalid."),
        403 => error_object(format!(
            "Forbidden. Missing required permission scope. Details: {}",
            truncate_chars(body, 300)
        )),
        202 => json!({"status": "accepted"}),
        status if status == 200 || status == 201 => {
            if body.is_empty() {
                return json!({"status": "success"});
            }
            match serde_json::from_str::<Value>(body) {
                Ok(value) => value,
                Err(error) => error_object(format!("Microsoft Graph API request failed: {error}")),
            }
        }
        status => error_object(format!(
            "Microsoft Graph API error {status}: {}",
            truncate_chars(body, 500)
        )),
    }
}

/// Transport failure for `_get` / `_post`.
fn transport_error(error: HttpError, token: &str) -> Value {
    match error {
        HttpError::Timeout => error_object("Request to Microsoft Graph API timed out"),
        HttpError::Network(message) | HttpError::Other(message) => error_object(format!(
            "Microsoft Graph API request failed: {}",
            redact(message, token)
        )),
    }
}

async fn get(ctx: &ToolContext, token: &str, endpoint: &str, params: &[(&str, String)]) -> Value {
    match ctx.http.send(build_get(token, endpoint, params)).await {
        Ok(response) => handle_get(response.status, &response.body),
        Err(error) => transport_error(error, token),
    }
}

async fn post(ctx: &ToolContext, token: &str, endpoint: &str, body: &Value) -> Value {
    match ctx.http.send(build_post(token, endpoint, body)).await {
        Ok(response) => handle_post(response.status, &response.body),
        Err(error) => transport_error(error, token),
    }
}

fn is_error(value: &Value) -> bool {
    value
        .as_object()
        .is_some_and(|map| map.contains_key("error"))
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

fn handler_outlook_list_messages(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Ok(token) = client(&ctx) else {
            return auth_error();
        };
        let folder = optional_str(&args, "folder", "inbox");
        let max_results = optional_i64(&args, "max_results", 20).clamp(1, 50);
        let filter_unread = optional_bool(&args, "filter_unread", false);
        let search = optional_str(&args, "search", "");

        let mut params: Vec<(&str, String)> = vec![
            ("$top", max_results.to_string()),
            (
                "$select",
                "id,subject,from,receivedDateTime,isRead,hasAttachments,bodyPreview".to_string(),
            ),
            ("$orderby", "receivedDateTime desc".to_string()),
        ];
        if filter_unread {
            params.push(("$filter", "isRead eq false".to_string()));
        }
        if !search.is_empty() {
            params.push(("$search", format!("\"{search}\"")));
        }

        let data = get(
            &ctx,
            &token,
            &format!("me/mailFolders/{folder}/messages"),
            &params,
        )
        .await;
        if is_error(&data) {
            return data;
        }

        let messages: Vec<Value> = array_or(&data, "value")
            .iter()
            .map(|message| {
                let from_addr = nested_or(message, "from", "emailAddress", json!({}));
                json!({
                    "id": get_or(message, "id", json!("")),
                    "subject": get_or(message, "subject", json!("")),
                    "from_name": get_or(&from_addr, "name", json!("")),
                    "from_email": get_or(&from_addr, "address", json!("")),
                    "receivedDateTime": get_or(message, "receivedDateTime", json!("")),
                    "isRead": get_or(message, "isRead", json!(false)),
                    "hasAttachments": get_or(message, "hasAttachments", json!(false)),
                    "bodyPreview": get_or(message, "bodyPreview", json!("")),
                })
            })
            .collect();
        json!({"folder": folder, "messages": messages})
    })
}

fn handler_outlook_get_message(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Ok(token) = client(&ctx) else {
            return auth_error();
        };
        let Ok(message_id) = required_str(&args, "message_id") else {
            return error_object("Missing required argument: 'message_id'");
        };
        if message_id.is_empty() {
            return error_object("message_id is required");
        }

        let data = get(&ctx, &token, &format!("me/messages/{message_id}"), &[]).await;
        if is_error(&data) {
            return data;
        }

        let from_addr = nested_or(&data, "from", "emailAddress", json!({}));
        let to_list: Vec<Value> = array_or(&data, "toRecipients")
            .iter()
            .map(|recipient| {
                json!({
                    "name": nested_or(recipient, "emailAddress", "name", json!("")),
                    "email": nested_or(recipient, "emailAddress", "address", json!("")),
                })
            })
            .collect();
        json!({
            "id": get_or(&data, "id", json!("")),
            "subject": get_or(&data, "subject", json!("")),
            "from_name": get_or(&from_addr, "name", json!("")),
            "from_email": get_or(&from_addr, "address", json!("")),
            "to": to_list,
            "body": nested_or(&data, "body", "content", json!("")),
            "bodyContentType": nested_or(&data, "body", "contentType", json!("")),
            "receivedDateTime": get_or(&data, "receivedDateTime", json!("")),
            "hasAttachments": get_or(&data, "hasAttachments", json!(false)),
            "importance": get_or(&data, "importance", json!("normal")),
            "categories": get_or(&data, "categories", json!([])),
            "isRead": get_or(&data, "isRead", json!(false)),
        })
    })
}

/// Python `",".split` + `strip()` + empty filtering.
fn recipient_list(value: &str) -> Vec<Value> {
    value
        .split(',')
        .map(str::trim)
        .filter(|address| !address.is_empty())
        .map(|address| json!({"emailAddress": {"address": address}}))
        .collect()
}

fn handler_outlook_send_mail(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Ok(token) = client(&ctx) else {
            return auth_error();
        };
        let Ok(to) = required_str(&args, "to") else {
            return error_object("Missing required argument: 'to'");
        };
        let Ok(subject) = required_str(&args, "subject") else {
            return error_object("Missing required argument: 'subject'");
        };
        let Ok(body) = required_str(&args, "body") else {
            return error_object("Missing required argument: 'body'");
        };
        if to.is_empty() || subject.is_empty() {
            return error_object("to and subject are required");
        }
        let body_type = optional_str(&args, "body_type", "Text");
        let cc = optional_str(&args, "cc", "");
        let save_to_sent = optional_bool(&args, "save_to_sent", true);

        let mut message = Map::new();
        message.insert("subject".to_string(), json!(subject));
        message.insert(
            "body".to_string(),
            json!({"contentType": body_type, "content": body}),
        );
        message.insert("toRecipients".to_string(), json!(recipient_list(&to)));
        if !cc.is_empty() {
            message.insert("ccRecipients".to_string(), json!(recipient_list(&cc)));
        }

        let payload = json!({
            "message": Value::Object(message),
            "saveToSentItems": save_to_sent,
        });
        let result = post(&ctx, &token, "me/sendMail", &payload).await;
        if is_error(&result) {
            return result;
        }
        json!({"status": "sent", "to": to, "subject": subject})
    })
}

fn handler_teams_list_teams(_args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Ok(token) = client(&ctx) else {
            return auth_error();
        };
        let data = get(&ctx, &token, "me/joinedTeams", &[]).await;
        if is_error(&data) {
            return data;
        }
        let teams: Vec<Value> = array_or(&data, "value")
            .iter()
            .map(|team| {
                json!({
                    "id": get_or(team, "id", json!("")),
                    "displayName": get_or(team, "displayName", json!("")),
                    "description": get_or(team, "description", json!("")),
                })
            })
            .collect();
        json!({"teams": teams})
    })
}

fn handler_teams_list_channels(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Ok(token) = client(&ctx) else {
            return auth_error();
        };
        let Ok(team_id) = required_str(&args, "team_id") else {
            return error_object("Missing required argument: 'team_id'");
        };
        if team_id.is_empty() {
            return error_object("team_id is required");
        }
        let data = get(&ctx, &token, &format!("teams/{team_id}/channels"), &[]).await;
        if is_error(&data) {
            return data;
        }
        let channels: Vec<Value> = array_or(&data, "value")
            .iter()
            .map(|channel| {
                json!({
                    "id": get_or(channel, "id", json!("")),
                    "displayName": get_or(channel, "displayName", json!("")),
                    "description": get_or(channel, "description", json!("")),
                    "membershipType": get_or(channel, "membershipType", json!("")),
                })
            })
            .collect();
        json!({"team_id": team_id, "channels": channels})
    })
}

fn handler_teams_send_channel_message(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Ok(token) = client(&ctx) else {
            return auth_error();
        };
        let Ok(team_id) = required_str(&args, "team_id") else {
            return error_object("Missing required argument: 'team_id'");
        };
        let Ok(channel_id) = required_str(&args, "channel_id") else {
            return error_object("Missing required argument: 'channel_id'");
        };
        let Ok(message) = required_str(&args, "message") else {
            return error_object("Missing required argument: 'message'");
        };
        if team_id.is_empty() || channel_id.is_empty() || message.is_empty() {
            return error_object("team_id, channel_id, and message are required");
        }
        let content_type = optional_str(&args, "content_type", "text");
        let payload = json!({"body": {"contentType": content_type, "content": message}});
        let result = post(
            &ctx,
            &token,
            &format!("teams/{team_id}/channels/{channel_id}/messages"),
            &payload,
        )
        .await;
        if is_error(&result) {
            return result;
        }
        json!({
            "status": "sent",
            "messageId": get_or(&result, "id", json!("")),
            "team_id": team_id,
            "channel_id": channel_id,
        })
    })
}

fn handler_teams_get_channel_messages(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Ok(token) = client(&ctx) else {
            return auth_error();
        };
        let Ok(team_id) = required_str(&args, "team_id") else {
            return error_object("Missing required argument: 'team_id'");
        };
        let Ok(channel_id) = required_str(&args, "channel_id") else {
            return error_object("Missing required argument: 'channel_id'");
        };
        if team_id.is_empty() || channel_id.is_empty() {
            return error_object("team_id and channel_id are required");
        }
        let max_results = optional_i64(&args, "max_results", 20).clamp(1, 50);
        let data = get(
            &ctx,
            &token,
            &format!("teams/{team_id}/channels/{channel_id}/messages"),
            &[("$top", max_results.to_string())],
        )
        .await;
        if is_error(&data) {
            return data;
        }
        let messages: Vec<Value> = array_or(&data, "value")
            .iter()
            .map(|message| {
                let from_user = nested_or(message, "from", "user", json!({}));
                json!({
                    "id": get_or(message, "id", json!("")),
                    "from_name": get_or(&from_user, "displayName", json!("")),
                    "body": nested_or(message, "body", "content", json!("")),
                    "contentType": nested_or(message, "body", "contentType", json!("")),
                    "createdDateTime": get_or(message, "createdDateTime", json!("")),
                })
            })
            .collect();
        json!({"team_id": team_id, "channel_id": channel_id, "messages": messages})
    })
}

fn handler_onedrive_search_files(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Ok(token) = client(&ctx) else {
            return auth_error();
        };
        let Ok(query) = required_str(&args, "query") else {
            return error_object("Missing required argument: 'query'");
        };
        if query.is_empty() {
            return error_object("query is required");
        }
        let max_results = optional_i64(&args, "max_results", 20).clamp(1, 50);
        let data = get(
            &ctx,
            &token,
            &format!("me/drive/root/search(q='{query}')"),
            &[("$top", max_results.to_string())],
        )
        .await;
        if is_error(&data) {
            return data;
        }
        let files: Vec<Value> = array_or(&data, "value")
            .iter()
            .map(|item| {
                json!({
                    "id": get_or(item, "id", json!("")),
                    "name": get_or(item, "name", json!("")),
                    "size": get_or(item, "size", json!(0)),
                    "lastModifiedDateTime": get_or(item, "lastModifiedDateTime", json!("")),
                    "webUrl": get_or(item, "webUrl", json!("")),
                    "mimeType": nested_or(item, "file", "mimeType", json!("")),
                    "path": nested_or(item, "parentReference", "path", json!("")),
                })
            })
            .collect();
        json!({"query": query, "files": files})
    })
}

fn handler_onedrive_list_files(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Ok(token) = client(&ctx) else {
            return auth_error();
        };
        let folder_path = optional_str(&args, "folder_path", "");
        let max_results = optional_i64(&args, "max_results", 50).clamp(1, 200);
        let endpoint = if folder_path.is_empty() {
            "me/drive/root/children".to_string()
        } else {
            format!("me/drive/root:/{folder_path}:/children")
        };
        let data = get(
            &ctx,
            &token,
            &endpoint,
            &[("$top", max_results.to_string())],
        )
        .await;
        if is_error(&data) {
            return data;
        }
        let items: Vec<Value> = array_or(&data, "value")
            .iter()
            .map(|item| {
                let item_type = if item
                    .as_object()
                    .is_some_and(|map| map.contains_key("folder"))
                {
                    "folder"
                } else {
                    "file"
                };
                json!({
                    "id": get_or(item, "id", json!("")),
                    "name": get_or(item, "name", json!("")),
                    "size": get_or(item, "size", json!(0)),
                    "type": item_type,
                    "lastModifiedDateTime": get_or(item, "lastModifiedDateTime", json!("")),
                    "webUrl": get_or(item, "webUrl", json!("")),
                })
            })
            .collect();
        let path = if folder_path.is_empty() {
            "/".to_string()
        } else {
            folder_path
        };
        json!({"path": path, "items": items})
    })
}

fn handler_onedrive_download_file(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Ok(token) = client(&ctx) else {
            return auth_error();
        };
        let item_id = optional_str(&args, "item_id", "");
        let file_path = optional_str(&args, "file_path", "");
        let meta_endpoint = if !item_id.is_empty() {
            format!("me/drive/items/{item_id}")
        } else if !file_path.is_empty() {
            format!("me/drive/root:/{file_path}")
        } else {
            return error_object("Provide one of: item_id or file_path");
        };

        let meta = get(&ctx, &token, &meta_endpoint, &[]).await;
        if is_error(&meta) {
            return meta;
        }

        let download_url = match meta.get("@microsoft.graph.downloadUrl") {
            Some(Value::String(url)) if !url.is_empty() => url.clone(),
            _ if !item_id.is_empty() => {
                format!("{API_BASE}/me/drive/items/{item_id}/content")
            }
            _ => format!("{API_BASE}/me/drive/root:/{file_path}:/content"),
        };

        let request = HttpRequest {
            method: HttpMethod::Get,
            url: download_url,
            query: Vec::new(),
            headers: vec![("Authorization".to_string(), format!("Bearer {token}"))],
            body: None,
            timeout: FILE_TIMEOUT,
            follow_redirects: true,
        };
        let response = match ctx.http.send_bytes(request).await {
            Ok(response) => response,
            Err(HttpError::Timeout) => return error_object("File download timed out"),
            Err(HttpError::Network(message)) | Err(HttpError::Other(message)) => {
                return error_object(format!("Download failed: {}", redact(message, &token)));
            }
        };
        if response.status != 200 {
            return error_object(format!("Download failed with status {}", response.status));
        }

        let content_type_value =
            nested_or(&meta, "file", "mimeType", json!("application/octet-stream"));
        let content_type = python_str(&content_type_value);
        let is_text = content_type.starts_with("text/")
            || matches!(
                content_type.as_str(),
                "application/json" | "application/xml" | "application/javascript"
            );
        let content = if is_text {
            String::from_utf8_lossy(&response.body).into_owned()
        } else {
            base64::engine::general_purpose::STANDARD.encode(&response.body)
        };
        json!({
            "name": get_or(&meta, "name", json!("")),
            "size": get_or(&meta, "size", json!(0)),
            "content_type": content_type,
            "content": content,
            "encoding": if is_text { "text" } else { "base64" },
        })
    })
}

fn handler_onedrive_upload_file(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Ok(token) = client(&ctx) else {
            return auth_error();
        };
        let Ok(file_path) = required_str(&args, "file_path") else {
            return error_object("Missing required argument: 'file_path'");
        };
        let Ok(content) = required_str(&args, "content") else {
            return error_object("Missing required argument: 'content'");
        };
        if file_path.is_empty() || content.is_empty() {
            return error_object("file_path and content are required");
        }
        let content_type = optional_str(&args, "content_type", "text/plain");
        let request = HttpRequest {
            method: HttpMethod::Put,
            url: format!("{API_BASE}/me/drive/root:/{file_path}:/content"),
            query: Vec::new(),
            headers: vec![
                ("Authorization".to_string(), format!("Bearer {token}")),
                ("Content-Type".to_string(), content_type),
            ],
            body: Some(content),
            timeout: FILE_TIMEOUT,
            follow_redirects: false,
        };
        let response = match ctx.http.send(request).await {
            Ok(response) => response,
            Err(HttpError::Timeout) => return error_object("File upload timed out"),
            Err(HttpError::Network(message)) | Err(HttpError::Other(message)) => {
                return error_object(format!("Upload failed: {}", redact(message, &token)));
            }
        };
        if response.status != 200 && response.status != 201 {
            return error_object(format!(
                "Upload failed with status {}: {}",
                response.status,
                truncate_chars(&response.body, 500)
            ));
        }
        let data = match serde_json::from_str::<Value>(&response.body) {
            Ok(data) => data,
            Err(error) => return error_object(format!("Upload failed: {error}")),
        };
        json!({
            "status": "uploaded",
            "name": get_or(&data, "name", json!("")),
            "id": get_or(&data, "id", json!("")),
            "size": get_or(&data, "size", json!(0)),
            "webUrl": get_or(&data, "webUrl", json!("")),
        })
    })
}

// ---------------------------------------------------------------------------
// Registry
// ---------------------------------------------------------------------------

fn optional(name: &'static str, json_type: &'static str, default: Value) -> ParamDef {
    ParamDef::optional(name, json_type, default)
}

fn definition(name: &'static str, description: &'static str, params: Vec<ParamDef>) -> ToolDef {
    ToolDef::new(MODULE, name, description, params)
}

/// Every tool in this module, in upstream registration order.
pub fn tools() -> Vec<RegisteredTool> {
    vec![
        RegisteredTool::new(
            definition(
                "outlook_list_messages",
                "List email messages from an Outlook mailbox folder.",
                vec![
                    optional("folder", "string", json!("inbox")),
                    optional("max_results", "integer", json!(20)),
                    optional("filter_unread", "boolean", json!(false)),
                    optional("search", "string", json!("")),
                ],
            ),
            handler_outlook_list_messages,
        ),
        RegisteredTool::new(
            definition(
                "outlook_get_message",
                "Get full details of an Outlook email message.",
                vec![ParamDef::required("message_id", "string")],
            ),
            handler_outlook_get_message,
        ),
        RegisteredTool::new(
            definition(
                "outlook_send_mail",
                "Send an email via Outlook.",
                vec![
                    ParamDef::required("to", "string"),
                    ParamDef::required("subject", "string"),
                    ParamDef::required("body", "string"),
                    optional("body_type", "string", json!("Text")),
                    optional("cc", "string", json!("")),
                    optional("save_to_sent", "boolean", json!(true)),
                ],
            ),
            handler_outlook_send_mail,
        ),
        RegisteredTool::new(
            definition(
                "teams_list_teams",
                "List all Teams the current user is a member of.",
                vec![],
            ),
            handler_teams_list_teams,
        ),
        RegisteredTool::new(
            definition(
                "teams_list_channels",
                "List channels in a Microsoft Teams team.",
                vec![ParamDef::required("team_id", "string")],
            ),
            handler_teams_list_channels,
        ),
        RegisteredTool::new(
            definition(
                "teams_send_channel_message",
                "Send a message to a Microsoft Teams channel.",
                vec![
                    ParamDef::required("team_id", "string"),
                    ParamDef::required("channel_id", "string"),
                    ParamDef::required("message", "string"),
                    optional("content_type", "string", json!("text")),
                ],
            ),
            handler_teams_send_channel_message,
        ),
        RegisteredTool::new(
            definition(
                "teams_get_channel_messages",
                "Get recent messages from a Microsoft Teams channel.",
                vec![
                    ParamDef::required("team_id", "string"),
                    ParamDef::required("channel_id", "string"),
                    optional("max_results", "integer", json!(20)),
                ],
            ),
            handler_teams_get_channel_messages,
        ),
        RegisteredTool::new(
            definition(
                "onedrive_search_files",
                "Search for files in the user's OneDrive.",
                vec![
                    ParamDef::required("query", "string"),
                    optional("max_results", "integer", json!(20)),
                ],
            ),
            handler_onedrive_search_files,
        ),
        RegisteredTool::new(
            definition(
                "onedrive_list_files",
                "List files and folders in a OneDrive directory.",
                vec![
                    optional("folder_path", "string", json!("")),
                    optional("max_results", "integer", json!(50)),
                ],
            ),
            handler_onedrive_list_files,
        ),
        RegisteredTool::new(
            definition(
                "onedrive_download_file",
                "Download a file from OneDrive. Returns the file content as base64 \
                 for binary files or as text for text files.",
                vec![
                    optional("item_id", "string", json!("")),
                    optional("file_path", "string", json!("")),
                ],
            ),
            handler_onedrive_download_file,
        ),
        RegisteredTool::new(
            definition(
                "onedrive_upload_file",
                "Upload a small file to OneDrive (up to 4MB). For larger files, use \
                 the upload session API.",
                vec![
                    ParamDef::required("file_path", "string"),
                    ParamDef::required("content", "string"),
                    optional("content_type", "string", json!("text/plain")),
                ],
            ),
            handler_onedrive_upload_file,
        ),
    ]
}
