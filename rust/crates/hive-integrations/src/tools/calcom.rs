//! Cal.com bookings, availability, schedules and event types (9 actions).
//!
//! Trace: TOOL-04. Upstream:
//! `tools/src/aden_tools/tools/calcom_tool/calcom_tool.py`. Credentials:
//! `tools/src/aden_tools/credentials/calcom.py` (`calcom` -> `CALCOM_API_KEY`).
//! Contract: `contracts/integration-tools.json` module `calcom_tool`. Python is
//! the parity source.
//!
//! Parity: base `https://api.cal.com/v1`; the API key travels as the first
//! query parameter (`apiKey`) followed by the action parameters in upstream
//! insertion order. Headers are `Content-Type`/`Accept: application/json`.
//! Responses are returned verbatim; 401/403/404/429 map to their texts and
//! other `>= 400` statuses to `Cal.com API error (HTTP <status>): <detail>`
//! where `detail` prefers the JSON `message` field.
//!
//! Known differences: invalid JSON success bodies return
//! `Network error: invalid JSON response` (R-036). The API key is redacted from
//! surfaced transport messages (R-018).

use std::time::Duration;

use serde_json::{Map, Value, json};

use crate::catalog::{
    ParamDef, RegisteredTool, ToolContext, ToolDef, error_object, optional_i64, optional_str,
};
use crate::http::{HttpError, HttpMethod, HttpRequest};
use crate::tools::ToolFuture;

/// Upstream module name.
pub const MODULE: &str = "calcom_tool";
/// Upstream API root.
pub const API_BASE: &str = "https://api.cal.com/v1";
/// Upstream timeout (`DEFAULT_TIMEOUT = 30.0`).
pub const TIMEOUT: Duration = Duration::from_secs(30);
/// Credential-store key registered by `credentials/calcom.py`.
pub const CREDENTIAL_NAME: &str = "calcom";
/// Environment variable backing the API key.
pub const ENV_VAR: &str = "CALCOM_API_KEY";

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
        "error": "Cal.com API key not configured",
        "help": "Set CALCOM_API_KEY environment variable or configure via credential store",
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

fn parse_json(body: &str) -> Value {
    match serde_json::from_str(body) {
        Ok(value) => value,
        Err(_) => error_object("Network error: invalid JSON response"),
    }
}

fn headers() -> Vec<(String, String)> {
    vec![
        ("Content-Type".to_string(), "application/json".to_string()),
        ("Accept".to_string(), "application/json".to_string()),
    ]
}

fn transport_error(error: HttpError, token: &str) -> Value {
    match error {
        HttpError::Timeout => error_object("Request timed out"),
        HttpError::Network(message) | HttpError::Other(message) => {
            let message = message.replace(token, "[REDACTED]");
            error_object(format!("Network error: {message}"))
        }
    }
}

fn handle_response(status: u16, body: &str) -> Value {
    match status {
        401 => error_object("Invalid or expired Cal.com API key"),
        403 => error_object("Access forbidden. Check API key permissions."),
        404 => error_object("Resource not found"),
        429 => error_object("Rate limit exceeded. Try again later."),
        status if status >= 400 => {
            let detail = serde_json::from_str::<Value>(body)
                .ok()
                .and_then(|value| value.get("message").cloned())
                .map_or_else(
                    || body.to_string(),
                    |message| match message {
                        Value::String(text) => text,
                        other => other.to_string(),
                    },
                );
            error_object(format!("Cal.com API error (HTTP {status}): {detail}"))
        }
        _ => parse_json(body),
    }
}

/// `_get_params`: `apiKey` first, then the caller's parameters.
fn with_api_key(token: &str, params: Vec<(String, String)>) -> Vec<(String, String)> {
    let mut query = vec![("apiKey".to_string(), token.to_string())];
    query.extend(params);
    query
}

async fn send(
    ctx: &ToolContext,
    token: &str,
    method: HttpMethod,
    endpoint: &str,
    params: Vec<(String, String)>,
    body: Option<Value>,
) -> Value {
    let request = HttpRequest {
        method,
        url: format!("{API_BASE}/{endpoint}"),
        query: with_api_key(token, params),
        headers: headers(),
        body: body.map(|value| value.to_string()),
        timeout: TIMEOUT,
        follow_redirects: false,
    };
    match ctx.http.send(request).await {
        Ok(response) => handle_response(response.status, &response.body),
        Err(error) => transport_error(error, token),
    }
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

fn handler_list_bookings(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let limit = optional_i64(&args, "limit", 50);
        let mut params = vec![("limit".to_string(), limit.to_string())];
        let status = optional_str(&args, "status", "");
        if !status.is_empty() {
            params.push(("status".to_string(), status));
        }
        let event_type_id = optional_i64(&args, "event_type_id", 0);
        if event_type_id != 0 {
            params.push(("eventTypeId".to_string(), event_type_id.to_string()));
        }
        let start_date = optional_str(&args, "start_date", "");
        if !start_date.is_empty() {
            params.push(("afterStart".to_string(), start_date));
        }
        let end_date = optional_str(&args, "end_date", "");
        if !end_date.is_empty() {
            params.push(("beforeEnd".to_string(), end_date));
        }
        send(&ctx, &token, HttpMethod::Get, "bookings", params, None).await
    })
}

fn handler_get_booking(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let booking_id = optional_i64(&args, "booking_id", 0);
        if booking_id == 0 {
            return error_object("booking_id is required");
        }
        send(
            &ctx,
            &token,
            HttpMethod::Get,
            &format!("bookings/{booking_id}"),
            Vec::new(),
            None,
        )
        .await
    })
}

fn handler_create_booking(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let event_type_id = optional_i64(&args, "event_type_id", 0);
        let start = optional_str(&args, "start", "");
        let name = optional_str(&args, "name", "");
        let email = optional_str(&args, "email", "");
        if event_type_id == 0 {
            return error_object("event_type_id is required");
        }
        if start.is_empty() {
            return error_object("start time is required");
        }
        if name.is_empty() {
            return error_object("name is required");
        }
        if email.is_empty() {
            return error_object("email is required");
        }

        let timezone = optional_str(&args, "timezone", "UTC");
        let language = optional_str(&args, "language", "en");
        let notes = optional_str(&args, "notes", "");
        let guests = args.get("guests").filter(|value| is_truthy(value)).cloned();

        let mut responses = Map::new();
        responses.insert("name".to_string(), json!(name));
        responses.insert("email".to_string(), json!(email));
        if !notes.is_empty() {
            responses.insert("notes".to_string(), json!(notes));
        }
        if let Some(guests) = guests {
            responses.insert("guests".to_string(), guests);
        }

        let mut body = Map::new();
        body.insert("eventTypeId".to_string(), json!(event_type_id));
        body.insert("start".to_string(), json!(start));
        body.insert("responses".to_string(), Value::Object(responses));
        body.insert("timeZone".to_string(), json!(timezone));
        body.insert("language".to_string(), json!(language));
        body.insert("metadata".to_string(), json!({}));

        send(
            &ctx,
            &token,
            HttpMethod::Post,
            "bookings",
            Vec::new(),
            Some(Value::Object(body)),
        )
        .await
    })
}

fn handler_cancel_booking(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let booking_id = optional_i64(&args, "booking_id", 0);
        if booking_id == 0 {
            return error_object("booking_id is required");
        }
        let reason = optional_str(&args, "reason", "");
        let mut data = Map::new();
        if !reason.is_empty() {
            data.insert("cancellationReason".to_string(), json!(reason));
        }
        let body = if data.is_empty() {
            None
        } else {
            Some(Value::Object(data))
        };
        send(
            &ctx,
            &token,
            HttpMethod::Delete,
            &format!("bookings/{booking_id}"),
            Vec::new(),
            body,
        )
        .await
    })
}

fn handler_get_availability(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let event_type_id = optional_i64(&args, "event_type_id", 0);
        let start_time = optional_str(&args, "start_time", "");
        let end_time = optional_str(&args, "end_time", "");
        if event_type_id == 0 {
            return error_object("event_type_id is required");
        }
        if start_time.is_empty() || end_time.is_empty() {
            return error_object("start_time and end_time are required");
        }
        let timezone = optional_str(&args, "timezone", "UTC");
        let params = vec![
            ("eventTypeId".to_string(), event_type_id.to_string()),
            ("startTime".to_string(), start_time),
            ("endTime".to_string(), end_time),
            ("timeZone".to_string(), timezone),
        ];
        send(&ctx, &token, HttpMethod::Get, "slots", params, None).await
    })
}

fn handler_update_schedule(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let schedule_id = optional_i64(&args, "schedule_id", 0);
        if schedule_id == 0 {
            return error_object("schedule_id is required");
        }
        let name = optional_str(&args, "name", "");
        let timezone = optional_str(&args, "timezone", "");
        let mut data = Map::new();
        if !name.is_empty() {
            data.insert("name".to_string(), json!(name));
        }
        if !timezone.is_empty() {
            data.insert("timeZone".to_string(), json!(timezone));
        }
        if let Some(availability) = args.get("availability").filter(|value| is_truthy(value)) {
            data.insert("availability".to_string(), availability.clone());
        }
        send(
            &ctx,
            &token,
            HttpMethod::Patch,
            &format!("schedules/{schedule_id}"),
            Vec::new(),
            Some(Value::Object(data)),
        )
        .await
    })
}

fn handler_list_schedules(_args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        send(&ctx, &token, HttpMethod::Get, "schedules", Vec::new(), None).await
    })
}

fn handler_list_event_types(_args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        send(
            &ctx,
            &token,
            HttpMethod::Get,
            "event-types",
            Vec::new(),
            None,
        )
        .await
    })
}

fn handler_get_event_type(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let event_type_id = optional_i64(&args, "event_type_id", 0);
        if event_type_id == 0 {
            return error_object("event_type_id is required");
        }
        send(
            &ctx,
            &token,
            HttpMethod::Get,
            &format!("event-types/{event_type_id}"),
            Vec::new(),
            None,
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
                "calcom_list_bookings",
                "List Cal.com bookings with optional filters.",
                vec![
                    ParamDef::optional("status", "string", Value::Null),
                    ParamDef::optional("event_type_id", "integer", Value::Null),
                    ParamDef::optional("start_date", "string", Value::Null),
                    ParamDef::optional("end_date", "string", Value::Null),
                    ParamDef::optional("limit", "integer", json!(50)),
                ],
            ),
            handler_list_bookings,
        ),
        RegisteredTool::new(
            definition(
                "calcom_get_booking",
                "Get detailed information about a specific booking.",
                vec![ParamDef::required("booking_id", "integer")],
            ),
            handler_get_booking,
        ),
        RegisteredTool::new(
            definition(
                "calcom_create_booking",
                "Create a new booking for an event type.",
                vec![
                    ParamDef::required("event_type_id", "integer"),
                    ParamDef::required("start", "string"),
                    ParamDef::required("name", "string"),
                    ParamDef::required("email", "string"),
                    ParamDef::optional("timezone", "string", json!("UTC")),
                    ParamDef::optional("language", "string", json!("en")),
                    ParamDef::optional("notes", "string", Value::Null),
                    ParamDef::optional("guests", "array", Value::Null),
                ],
            ),
            handler_create_booking,
        ),
        RegisteredTool::new(
            definition(
                "calcom_cancel_booking",
                "Cancel an existing booking.",
                vec![
                    ParamDef::required("booking_id", "integer"),
                    ParamDef::optional("reason", "string", Value::Null),
                ],
            ),
            handler_cancel_booking,
        ),
        RegisteredTool::new(
            definition(
                "calcom_get_availability",
                "Get available time slots for booking.",
                vec![
                    ParamDef::required("event_type_id", "integer"),
                    ParamDef::required("start_time", "string"),
                    ParamDef::required("end_time", "string"),
                    ParamDef::optional("timezone", "string", json!("UTC")),
                ],
            ),
            handler_get_availability,
        ),
        RegisteredTool::new(
            definition(
                "calcom_update_schedule",
                "Update a user's availability schedule.",
                vec![
                    ParamDef::required("schedule_id", "integer"),
                    ParamDef::optional("name", "string", Value::Null),
                    ParamDef::optional("timezone", "string", Value::Null),
                    ParamDef::optional("availability", "array", Value::Null),
                ],
            ),
            handler_update_schedule,
        ),
        RegisteredTool::new(
            definition(
                "calcom_list_schedules",
                "List all availability schedules for the authenticated user.",
                vec![],
            ),
            handler_list_schedules,
        ),
        RegisteredTool::new(
            definition(
                "calcom_list_event_types",
                "List all configured event types.",
                vec![],
            ),
            handler_list_event_types,
        ),
        RegisteredTool::new(
            definition(
                "calcom_get_event_type",
                "Get detailed information about an event type.",
                vec![ParamDef::required("event_type_id", "integer")],
            ),
            handler_get_event_type,
        ),
    ]
}
