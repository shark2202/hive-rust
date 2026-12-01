//! Google Calendar event, calendar and availability management (8 actions).
//!
//! Trace: TOOL-04. Upstream:
//! `tools/src/aden_tools/tools/calendar_tool/calendar_tool.py`. Credentials:
//! `tools/src/aden_tools/credentials/google_calendar.py` (`google` ->
//! `GOOGLE_ACCESS_TOKEN`). Contract: `contracts/integration-tools.json` module
//! `calendar_tool`. Python is the parity source.
//!
//! Parity: base `https://www.googleapis.com/calendar/v3`, `Authorization:
//! Bearer <token>` plus `Content-Type: application/json` on every request.
//! Query parameters keep upstream insertion order (`maxResults`, `singleEvents`,
//! `orderBy`, `timeMin`, `timeMax`, `q` / `sendUpdates`,
//! `conferenceDataVersion`), calendar and event IDs are percent-encoded with
//! `urllib.parse.quote(value, safe="")`, and the response status table
//! (401/403/404/429, parsed `error.message`) matches upstream. `all_day`
//! bodies use date-only strings, timezone names are validated with
//! `chrono-tz` (the `zoneinfo.available_timezones()` analogue), and
//! `calendar_check_availability` reproduces the upstream busy/free/conflict
//! merge and Python `datetime.isoformat()` rendering.
//!
//! Known differences: the `account` alias is accepted but not routed — the
//! credential adapter exposes only `get(name)` (same as `hubspot_tool`); the
//! Meet `requestId` is a deterministic-per-call 12-hex random string instead of
//! `uuid.uuid4()`; unparseable timestamps yield an error dictionary instead of
//! raising (R-036). The OAuth token is redacted from surfaced transport
//! messages (R-018).

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use chrono::{DateTime, FixedOffset, NaiveDate, NaiveDateTime, SecondsFormat, TimeZone, Utc};
use serde_json::{Map, Value, json};

use crate::catalog::{
    ParamDef, RegisteredTool, ToolContext, ToolDef, error_object, optional_bool, optional_i64,
    optional_str,
};
use crate::http::{HttpError, HttpMethod, HttpRequest, HttpResponse};
use crate::tools::ToolFuture;

/// Upstream module name.
pub const MODULE: &str = "calendar_tool";
/// Google Calendar API root.
pub const API_BASE: &str = "https://www.googleapis.com/calendar/v3";
/// Upstream request timeout (`httpx.*(..., timeout=30.0)`).
pub const TIMEOUT: Duration = Duration::from_secs(30);
/// Credential-store key registered by the Google Calendar credentials.
pub const CREDENTIAL_NAME: &str = "google";
/// Environment variable backing the OAuth token.
pub const ENV_VAR: &str = "GOOGLE_ACCESS_TOKEN";

// ---------------------------------------------------------------------------
// Credentials
// ---------------------------------------------------------------------------

/// Resolve the OAuth token: credential adapter first, environment fallback.
///
/// `account` is accepted for signature parity; the adapter has no alias
/// lookup, so every account resolves the default `google` credential.
fn token(ctx: &ToolContext, _account: &str) -> Option<String> {
    match ctx.credentials.get(CREDENTIAL_NAME) {
        Some(value) => (!value.is_empty()).then_some(value),
        None => std::env::var(ENV_VAR)
            .ok()
            .filter(|value| !value.is_empty()),
    }
}

fn auth_error() -> Value {
    json!({
        "error": "Calendar credentials not configured",
        "help": "Set GOOGLE_ACCESS_TOKEN environment variable",
    })
}

fn headers(token: &str) -> Vec<(String, String)> {
    vec![
        ("Authorization".to_string(), format!("Bearer {token}")),
        ("Content-Type".to_string(), "application/json".to_string()),
    ]
}

// ---------------------------------------------------------------------------
// JSON helpers
// ---------------------------------------------------------------------------

/// Python `value.get(key, default)` without assuming an object.
fn get_or(value: &Value, key: &str, default: Value) -> Value {
    value.get(key).cloned().unwrap_or(default)
}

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

/// `Optional[str]` argument: absent or `null` is `None`.
fn optional_text(args: &Map<String, Value>, name: &str) -> Option<String> {
    match args.get(name) {
        Some(Value::String(value)) => Some(value.clone()),
        Some(Value::Null) | None => None,
        Some(other) => Some(other.to_string()),
    }
}

/// `Optional[list[str]]` argument: absent or `null` is `None`.
fn optional_array(args: &Map<String, Value>, name: &str) -> Option<Vec<Value>> {
    match args.get(name) {
        Some(Value::Array(items)) => Some(items.clone()),
        _ => None,
    }
}

fn string_list(items: &[Value]) -> Vec<String> {
    items
        .iter()
        .map(|item| match item {
            Value::String(text) => text.clone(),
            other => other.to_string(),
        })
        .collect()
}

/// `urllib.parse.quote(value, safe="")`.
fn encode_id(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());
    for byte in value.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'-' | b'~') {
            encoded.push(*byte as char);
        } else {
            use std::fmt::Write as _;
            // INFALLIBLE: writing to a String cannot fail.
            let _ = write!(encoded, "%{byte:02X}");
        }
    }
    encoded
}

fn truncate(text: &str, limit: usize) -> String {
    text.chars().take(limit).collect()
}

/// Upstream `_sanitize_error`: redact bearer-token details, truncate at 200.
fn sanitize_error(message: &str) -> String {
    if message.contains("Bearer") || message.contains("Authorization") {
        return "Request failed (details redacted for security)".to_string();
    }
    if message.chars().count() > 200 {
        return format!("{}...", truncate(message, 200));
    }
    message.to_string()
}

fn parse_json(body: &str) -> Value {
    match serde_json::from_str(body) {
        Ok(value) => value,
        Err(_) => error_object("API request failed: invalid JSON response"),
    }
}

fn handle_response(status: u16, body: &str) -> Value {
    match status {
        401 => json!({
            "error": "Invalid or expired OAuth token",
            "help": "Get a new token from https://developers.google.com/oauthplayground/",
        }),
        403 => json!({
            "error": "Access denied. Check calendar permissions.",
            "help": "Ensure the OAuth token has calendar.events scope",
        }),
        404 => error_object("Resource not found"),
        429 => error_object("Rate limit exceeded. Try again later."),
        status if status >= 400 => match serde_json::from_str::<Value>(body) {
            // Upstream: `error_data.get("error", {}).get("message", "Unknown
            // error")`; any non-object body falls back to the HTTP text.
            Ok(Value::Object(data)) => match data.get("error") {
                Some(Value::Object(error)) => {
                    let message = match error.get("message") {
                        Some(Value::String(message)) => message.clone(),
                        Some(other) => other.to_string(),
                        None => "Unknown error".to_string(),
                    };
                    error_object(format!("API error: {message}"))
                }
                Some(_) => error_object(format!("API request failed: HTTP {status}")),
                None => error_object("API error: Unknown error"),
            },
            _ => error_object(format!("API request failed: HTTP {status}")),
        },
        _ => parse_json(body),
    }
}

async fn request(
    ctx: &ToolContext,
    method: HttpMethod,
    url: String,
    query: Vec<(String, String)>,
    body: Option<Value>,
    token: &str,
) -> Result<HttpResponse, Value> {
    let http_request = HttpRequest {
        method,
        url,
        query,
        headers: headers(token),
        body: body.map(|value| value.to_string()),
        timeout: TIMEOUT,
        follow_redirects: false,
    };
    match ctx.http.send(http_request).await {
        Ok(response) => Ok(response),
        Err(HttpError::Timeout) => Err(error_object("Request timed out")),
        Err(HttpError::Network(message)) | Err(HttpError::Other(message)) => {
            Err(error_object(format!(
                "Network error: {}",
                sanitize_error(&message.replace(token, "[REDACTED]"))
            )))
        }
    }
}

// ---------------------------------------------------------------------------
// Date/time helpers
// ---------------------------------------------------------------------------

fn is_date_only(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() == 10
        && bytes[..4].iter().all(u8::is_ascii_digit)
        && bytes[4] == b'-'
        && bytes[5..7].iter().all(u8::is_ascii_digit)
        && bytes[7] == b'-'
        && bytes[8..10].iter().all(u8::is_ascii_digit)
}

fn parse_event_dt(value: &str) -> Option<DateTime<FixedOffset>> {
    if let Ok(parsed) = DateTime::parse_from_rfc3339(value) {
        return Some(parsed);
    }
    const DATETIME_FORMATS: &[&str] = &[
        "%Y-%m-%dT%H:%M:%S%.f",
        "%Y-%m-%d %H:%M:%S%.f",
        "%Y-%m-%dT%H:%M",
        "%Y-%m-%d %H:%M",
    ];
    for format in DATETIME_FORMATS {
        if let Ok(naive) = NaiveDateTime::parse_from_str(value, format) {
            return FixedOffset::east_opt(0)
                .and_then(|offset| offset.from_local_datetime(&naive).single());
        }
    }
    if let Ok(date) = NaiveDate::parse_from_str(value, "%Y-%m-%d") {
        let naive = date.and_hms_opt(0, 0, 0)?;
        return FixedOffset::east_opt(0)?
            .from_local_datetime(&naive)
            .single();
    }
    None
}

/// Python `datetime.isoformat()` (microseconds only when non-zero, `+HH:MM`).
fn isoformat(value: &DateTime<FixedOffset>) -> String {
    let mut rendered = value.format("%Y-%m-%dT%H:%M:%S").to_string();
    let nanos = value.timestamp_subsec_nanos();
    if nanos != 0 {
        use std::fmt::Write as _;
        // INFALLIBLE: writing to a String cannot fail.
        let _ = write!(rendered, ".{:06}", nanos / 1000);
    }
    let offset = value.offset().local_minus_utc();
    let sign = if offset < 0 { '-' } else { '+' };
    let absolute = offset.abs();
    use std::fmt::Write as _;
    // INFALLIBLE: writing to a String cannot fail.
    let _ = write!(
        rendered,
        "{sign}{:02}:{:02}",
        absolute / 3600,
        (absolute % 3600) / 60
    );
    rendered
}

/// A 12-hex-character Meet request id (upstream `uuid.uuid4().hex[:12]`).
fn meet_request_id() -> String {
    use std::hash::{Hash as _, Hasher as _};
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let counter = COUNTER.fetch_add(1, Ordering::Relaxed);
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos()
        .hash(&mut hasher);
    counter.hash(&mut hasher);
    std::process::id().hash(&mut hasher);
    format!("meet-{:012x}", hasher.finish() & 0xffff_ffff_ffff)
}

fn timezone_error(timezone: &str) -> Value {
    error_object(format!(
        "Invalid timezone '{timezone}'. Use IANA format (e.g., 'America/New_York')"
    ))
}

/// Validate an IANA timezone (`zoneinfo.available_timezones()` analogue).
fn timezone_is_valid(timezone: &str) -> bool {
    timezone.parse::<chrono_tz::Tz>().is_ok()
}

fn start_map(value: &str, all_day: bool, timezone: Option<&str>) -> Value {
    let mut map = Map::new();
    if all_day {
        map.insert("date".to_string(), json!(value));
    } else {
        map.insert("dateTime".to_string(), json!(value));
        if let Some(timezone) = timezone {
            map.insert("timeZone".to_string(), json!(timezone));
        }
    }
    Value::Object(map)
}

fn conference_data() -> Value {
    json!({
        "createRequest": {
            "requestId": meet_request_id(),
            "conferenceSolutionKey": {"type": "hangoutsMeet"},
        }
    })
}

/// Python `start.get("dateTime") or start.get("date")`.
fn date_value(container: &Value) -> Value {
    match container.get("dateTime") {
        Some(value) if is_truthy(value) => value.clone(),
        _ => container.get("date").cloned().unwrap_or(Value::Null),
    }
}

fn event_projection(item: &Value, include_attendees: bool) -> Value {
    let start = get_or(item, "start", json!({}));
    let end = get_or(item, "end", json!({}));
    let start_value = date_value(&start);
    let end_value = date_value(&end);
    let mut projected = Map::new();
    projected.insert("id".to_string(), get_or(item, "id", Value::Null));
    projected.insert(
        "summary".to_string(),
        get_or(item, "summary", json!("(No title)")),
    );
    projected.insert("start".to_string(), start_value);
    projected.insert("end".to_string(), end_value);
    projected.insert(
        "location".to_string(),
        get_or(item, "location", Value::Null),
    );
    projected.insert("status".to_string(), get_or(item, "status", Value::Null));
    projected.insert(
        "html_link".to_string(),
        get_or(item, "htmlLink", Value::Null),
    );
    projected.insert(
        "description".to_string(),
        get_or(item, "description", Value::Null),
    );
    projected.insert(
        "hangoutLink".to_string(),
        get_or(item, "hangoutLink", Value::Null),
    );
    if include_attendees
        && let Some(attendees) = item.get("attendees")
        && is_truthy(attendees)
    {
        let emails: Vec<Value> = attendees
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .map(|attendee| get_or(attendee, "email", Value::Null))
                    .collect()
            })
            .unwrap_or_default();
        projected.insert("attendees".to_string(), Value::Array(emails));
    }
    Value::Object(projected)
}

// ---------------------------------------------------------------------------
// Availability computation
// ---------------------------------------------------------------------------

struct Interval {
    start: DateTime<FixedOffset>,
    end: DateTime<FixedOffset>,
    name: Value,
}

fn compute_busy_free_conflicts(
    events: &[Value],
    window_start: &DateTime<FixedOffset>,
    window_end: &DateTime<FixedOffset>,
) -> (Vec<Value>, Vec<Value>, Vec<Value>) {
    let mut intervals: Vec<Interval> = Vec::new();
    for event in events {
        if event.get("transparency").and_then(Value::as_str) == Some("transparent")
            || event.get("status").and_then(Value::as_str) == Some("cancelled")
        {
            continue;
        }
        let (Some(start_text), Some(end_text)) = (
            event.get("start").and_then(Value::as_str),
            event.get("end").and_then(Value::as_str),
        ) else {
            continue;
        };
        if is_date_only(start_text) || is_date_only(end_text) {
            continue;
        }
        let (Some(start), Some(end)) = (parse_event_dt(start_text), parse_event_dt(end_text))
        else {
            continue;
        };
        intervals.push(Interval {
            start,
            end,
            name: get_or(event, "summary", json!("(No title)")),
        });
    }
    intervals.sort_by_key(|interval| interval.start);

    let mut busy: Vec<Value> = Vec::new();
    let mut conflicts: Vec<Value> = Vec::new();
    if let Some(first) = intervals.first() {
        let mut current_start = first.start;
        let mut current_end = first.end;
        let mut current_names = vec![first.name.clone()];
        for interval in intervals.iter().skip(1) {
            if interval.start < current_end {
                current_names.push(interval.name.clone());
                if interval.end > current_end {
                    current_end = interval.end;
                }
            } else {
                if current_names.len() > 1 {
                    conflicts.push(json!({
                        "events": current_names,
                        "overlap_start": isoformat(&current_start),
                        "overlap_end": isoformat(&current_end),
                    }));
                }
                busy.push(json!({
                    "start": isoformat(&current_start),
                    "end": isoformat(&current_end),
                }));
                current_start = interval.start;
                current_end = interval.end;
                current_names = vec![interval.name.clone()];
            }
        }
        if current_names.len() > 1 {
            conflicts.push(json!({
                "events": current_names,
                "overlap_start": isoformat(&current_start),
                "overlap_end": isoformat(&current_end),
            }));
        }
        busy.push(json!({
            "start": isoformat(&current_start),
            "end": isoformat(&current_end),
        }));
    }

    let mut free_slots: Vec<Value> = Vec::new();
    let mut cursor = *window_start;
    for block in &busy {
        let Some(block_start) = block.get("start").and_then(Value::as_str) else {
            continue;
        };
        let Some(block_end) = block.get("end").and_then(Value::as_str) else {
            continue;
        };
        let (Some(block_start), Some(block_end)) =
            (parse_event_dt(block_start), parse_event_dt(block_end))
        else {
            continue;
        };
        if block_start > cursor {
            free_slots.push(json!({
                "start": isoformat(&cursor),
                "end": isoformat(&block_start),
            }));
        }
        if block_end > cursor {
            cursor = block_end;
        }
    }
    if cursor < *window_end {
        free_slots.push(json!({
            "start": isoformat(&cursor),
            "end": isoformat(window_end),
        }));
    }

    (busy, free_slots, conflicts)
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

fn handler_list_events(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let account = optional_str(&args, "account", "");
        let Some(token) = token(&ctx, &account) else {
            return auth_error();
        };
        let calendar_id = optional_str(&args, "calendar_id", "primary");
        let max_results = optional_i64(&args, "max_results", 10);
        if !(1..=2500).contains(&max_results) {
            return error_object("max_results must be between 1 and 2500");
        }
        let time_min = optional_text(&args, "time_min")
            .unwrap_or_else(|| Utc::now().to_rfc3339_opts(SecondsFormat::Micros, false));
        let time_max = optional_text(&args, "time_max");
        let query_text = optional_text(&args, "query");

        let mut query = vec![
            ("maxResults".to_string(), max_results.to_string()),
            ("singleEvents".to_string(), "true".to_string()),
            ("orderBy".to_string(), "startTime".to_string()),
            ("timeMin".to_string(), time_min),
        ];
        if let Some(time_max) = time_max
            && !time_max.is_empty()
        {
            query.push(("timeMax".to_string(), time_max));
        }
        if let Some(query_text) = query_text
            && !query_text.is_empty()
        {
            query.push(("q".to_string(), query_text));
        }

        let response = match request(
            &ctx,
            HttpMethod::Get,
            format!("{API_BASE}/calendars/{}/events", encode_id(&calendar_id)),
            query,
            None,
            &token,
        )
        .await
        {
            Ok(response) => response,
            Err(error) => return error,
        };
        let result = handle_response(response.status, &response.body);
        if result.get("error").is_some() {
            return result;
        }

        let events: Vec<Value> = result
            .get("items")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .map(|item| event_projection(item, true))
                    .collect()
            })
            .unwrap_or_default();
        json!({
            "calendar_id": calendar_id,
            "events": events,
            "total": events.len(),
        })
    })
}

fn handler_get_event(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let account = optional_str(&args, "account", "");
        let Some(token) = token(&ctx, &account) else {
            return auth_error();
        };
        let event_id = optional_str(&args, "event_id", "");
        if event_id.is_empty() {
            return error_object("event_id is required");
        }
        let calendar_id = optional_str(&args, "calendar_id", "primary");
        match request(
            &ctx,
            HttpMethod::Get,
            format!(
                "{API_BASE}/calendars/{}/events/{}",
                encode_id(&calendar_id),
                encode_id(&event_id)
            ),
            Vec::new(),
            None,
            &token,
        )
        .await
        {
            Ok(response) => handle_response(response.status, &response.body),
            Err(error) => error,
        }
    })
}

#[allow(clippy::too_many_arguments)] // Mirrors the upstream signature.
fn handler_create_event(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let account = optional_str(&args, "account", "");
        let Some(token) = token(&ctx, &account) else {
            return auth_error();
        };
        let summary = optional_str(&args, "summary", "");
        if summary.is_empty() {
            return error_object("summary is required");
        }
        let start_time = optional_str(&args, "start_time", "");
        if start_time.is_empty() {
            return error_object("start_time is required");
        }
        let end_time = optional_str(&args, "end_time", "");
        if end_time.is_empty() {
            return error_object("end_time is required");
        }
        let calendar_id = optional_str(&args, "calendar_id", "primary");
        let description = optional_text(&args, "description");
        let location = optional_text(&args, "location");
        let attendees = optional_array(&args, "attendees");
        let send_notifications = optional_bool(&args, "send_notifications", true);
        // Python `if timezone:` treats an empty string as absent.
        let timezone = optional_text(&args, "timezone").filter(|text| !text.is_empty());
        let all_day = optional_bool(&args, "all_day", false);

        if !all_day
            && let Some(timezone) = &timezone
            && !timezone_is_valid(timezone)
        {
            return timezone_error(timezone);
        }

        if all_day {
            if !is_date_only(&start_time) {
                return error_object(
                    "all-day events require date-only format for start_time (YYYY-MM-DD)",
                );
            }
            if !is_date_only(&end_time) {
                return error_object(
                    "all-day events require date-only format for end_time (YYYY-MM-DD)",
                );
            }
        }

        let timezone_for_body = if all_day { None } else { timezone.as_deref() };
        let mut body = Map::new();
        body.insert("summary".to_string(), json!(summary));
        body.insert(
            "start".to_string(),
            start_map(&start_time, all_day, timezone_for_body),
        );
        body.insert(
            "end".to_string(),
            start_map(&end_time, all_day, timezone_for_body),
        );
        if let Some(description) = description {
            body.insert("description".to_string(), json!(description));
        }
        if let Some(location) = location {
            body.insert("location".to_string(), json!(location));
        }
        if let Some(attendees) = attendees
            && !attendees.is_empty()
        {
            let projected: Vec<Value> = attendees
                .iter()
                .map(|email| json!({"email": email}))
                .collect();
            body.insert("attendees".to_string(), Value::Array(projected));
            body.insert("conferenceData".to_string(), conference_data());
        }

        let mut query = vec![(
            "sendUpdates".to_string(),
            if send_notifications { "all" } else { "none" }.to_string(),
        )];
        if body.get("attendees").is_some_and(is_truthy) {
            query.push(("conferenceDataVersion".to_string(), "1".to_string()));
        }

        match request(
            &ctx,
            HttpMethod::Post,
            format!("{API_BASE}/calendars/{}/events", encode_id(&calendar_id)),
            query,
            Some(Value::Object(body)),
            &token,
        )
        .await
        {
            Ok(response) => handle_response(response.status, &response.body),
            Err(error) => error,
        }
    })
}

#[allow(clippy::too_many_arguments)] // Mirrors the upstream signature.
fn handler_update_event(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let account = optional_str(&args, "account", "");
        let Some(token) = token(&ctx, &account) else {
            return auth_error();
        };
        let event_id = optional_str(&args, "event_id", "");
        if event_id.is_empty() {
            return error_object("event_id is required");
        }
        let calendar_id = optional_str(&args, "calendar_id", "primary");
        let summary = optional_text(&args, "summary");
        let start_time = optional_text(&args, "start_time");
        let end_time = optional_text(&args, "end_time");
        let description = optional_text(&args, "description");
        let location = optional_text(&args, "location");
        let attendees = optional_array(&args, "attendees");
        let remove_attendees = optional_array(&args, "remove_attendees");
        let send_notifications = optional_bool(&args, "send_notifications", true);
        // Python `if timezone:` treats an empty string as absent.
        let timezone = optional_text(&args, "timezone").filter(|text| !text.is_empty());
        let all_day = optional_bool(&args, "all_day", false);
        let add_meet_link = optional_bool(&args, "add_meet_link", false);

        if !all_day
            && let Some(timezone) = &timezone
            && !timezone_is_valid(timezone)
        {
            return timezone_error(timezone);
        }

        let mut patch = Map::new();
        if let Some(summary) = summary {
            patch.insert("summary".to_string(), json!(summary));
        }
        if let Some(description) = description {
            patch.insert("description".to_string(), json!(description));
        }
        if let Some(location) = location {
            patch.insert("location".to_string(), json!(location));
        }

        if let Some(remove_attendees) = &remove_attendees {
            let response = match request(
                &ctx,
                HttpMethod::Get,
                format!(
                    "{API_BASE}/calendars/{}/events/{}",
                    encode_id(&calendar_id),
                    encode_id(&event_id)
                ),
                Vec::new(),
                None,
                &token,
            )
            .await
            {
                Ok(response) => response,
                Err(error) => {
                    let timed_out = error
                        .get("error")
                        .and_then(Value::as_str)
                        .is_some_and(|text| text == "Request timed out");
                    if timed_out {
                        return error_object("Request timed out while fetching event");
                    }
                    return error;
                }
            };
            let event_data = handle_response(response.status, &response.body);
            if event_data.get("error").is_some() {
                return event_data;
            }
            let remove_set: Vec<String> = remove_attendees
                .iter()
                .map(|email| match email {
                    Value::String(text) => text.to_lowercase(),
                    other => other.to_string().to_lowercase(),
                })
                .collect();
            let remaining: Vec<Value> = event_data
                .get("attendees")
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .filter(|attendee| {
                            let email = attendee
                                .get("email")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_lowercase();
                            !remove_set.contains(&email)
                        })
                        .cloned()
                        .collect()
                })
                .unwrap_or_default();
            patch.insert("attendees".to_string(), Value::Array(remaining));
        } else if let Some(attendees) = &attendees {
            let projected: Vec<Value> = attendees
                .iter()
                .map(|email| json!({"email": email}))
                .collect();
            patch.insert("attendees".to_string(), Value::Array(projected));
        }

        if add_meet_link {
            patch.insert("conferenceData".to_string(), conference_data());
        }

        if let Some(start_time) = &start_time {
            if all_day {
                if !is_date_only(start_time) {
                    return error_object(
                        "all-day events require date-only format for start_time (YYYY-MM-DD)",
                    );
                }
                patch.insert("start".to_string(), json!({"date": start_time}));
            } else {
                patch.insert(
                    "start".to_string(),
                    start_map(start_time, false, timezone.as_deref()),
                );
            }
        }
        if let Some(end_time) = &end_time {
            if all_day {
                if !is_date_only(end_time) {
                    return error_object(
                        "all-day events require date-only format for end_time (YYYY-MM-DD)",
                    );
                }
                patch.insert("end".to_string(), json!({"date": end_time}));
            } else {
                patch.insert(
                    "end".to_string(),
                    start_map(end_time, false, timezone.as_deref()),
                );
            }
        }

        if patch.is_empty() {
            return error_object("No fields to update. Provide at least one field to change.");
        }

        let mut query = vec![(
            "sendUpdates".to_string(),
            if send_notifications { "all" } else { "none" }.to_string(),
        )];
        if add_meet_link || attendees.is_some() || remove_attendees.is_some() {
            query.push(("conferenceDataVersion".to_string(), "1".to_string()));
        }

        match request(
            &ctx,
            HttpMethod::Patch,
            format!(
                "{API_BASE}/calendars/{}/events/{}",
                encode_id(&calendar_id),
                encode_id(&event_id)
            ),
            query,
            Some(Value::Object(patch)),
            &token,
        )
        .await
        {
            Ok(response) => handle_response(response.status, &response.body),
            Err(error) => error,
        }
    })
}

fn handler_delete_event(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let account = optional_str(&args, "account", "");
        let Some(token) = token(&ctx, &account) else {
            return auth_error();
        };
        let event_id = optional_str(&args, "event_id", "");
        if event_id.is_empty() {
            return error_object("event_id is required");
        }
        let calendar_id = optional_str(&args, "calendar_id", "primary");
        let send_notifications = optional_bool(&args, "send_notifications", true);
        let query = vec![(
            "sendUpdates".to_string(),
            if send_notifications { "all" } else { "none" }.to_string(),
        )];
        let response = match request(
            &ctx,
            HttpMethod::Delete,
            format!(
                "{API_BASE}/calendars/{}/events/{}",
                encode_id(&calendar_id),
                encode_id(&event_id)
            ),
            query,
            None,
            &token,
        )
        .await
        {
            Ok(response) => response,
            Err(error) => return error,
        };
        if response.status == 204 {
            return json!({"success": true, "message": format!("Event {event_id} deleted")});
        }
        handle_response(response.status, &response.body)
    })
}

fn handler_list_calendars(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let account = optional_str(&args, "account", "");
        let Some(token) = token(&ctx, &account) else {
            return auth_error();
        };
        let max_results = optional_i64(&args, "max_results", 100);
        if !(1..=250).contains(&max_results) {
            return error_object("max_results must be between 1 and 250");
        }
        let response = match request(
            &ctx,
            HttpMethod::Get,
            format!("{API_BASE}/users/me/calendarList"),
            vec![("maxResults".to_string(), max_results.to_string())],
            None,
            &token,
        )
        .await
        {
            Ok(response) => response,
            Err(error) => return error,
        };
        let result = handle_response(response.status, &response.body);
        if result.get("error").is_some() {
            return result;
        }
        let calendars: Vec<Value> = result
            .get("items")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .map(|item| {
                        json!({
                            "id": get_or(item, "id", Value::Null),
                            "summary": get_or(item, "summary", Value::Null),
                            "description": get_or(item, "description", Value::Null),
                            "primary": get_or(item, "primary", json!(false)),
                            "access_role": get_or(item, "accessRole", Value::Null),
                            "background_color": get_or(item, "backgroundColor", Value::Null),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        json!({"calendars": calendars, "total": calendars.len()})
    })
}

fn handler_get_calendar(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let account = optional_str(&args, "account", "");
        let Some(token) = token(&ctx, &account) else {
            return auth_error();
        };
        let calendar_id = optional_str(&args, "calendar_id", "");
        if calendar_id.is_empty() {
            return error_object("calendar_id is required");
        }
        match request(
            &ctx,
            HttpMethod::Get,
            format!("{API_BASE}/calendars/{}", encode_id(&calendar_id)),
            Vec::new(),
            None,
            &token,
        )
        .await
        {
            Ok(response) => handle_response(response.status, &response.body),
            Err(error) => error,
        }
    })
}

fn handler_check_availability(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let account = optional_str(&args, "account", "");
        let Some(token) = token(&ctx, &account) else {
            return auth_error();
        };
        let time_min = optional_str(&args, "time_min", "");
        if time_min.is_empty() {
            return error_object("time_min is required");
        }
        let time_max = optional_str(&args, "time_max", "");
        if time_max.is_empty() {
            return error_object("time_max is required");
        }
        let calendars = optional_array(&args, "calendars")
            .map(|items| string_list(&items))
            .unwrap_or_else(|| vec!["primary".to_string()]);
        let timezone = optional_str(&args, "timezone", "UTC");

        let (Some(window_start), Some(window_end)) =
            (parse_event_dt(&time_min), parse_event_dt(&time_max))
        else {
            return error_object(format!("Invalid time range: {time_min} to {time_max}"));
        };

        let mut formatted = Map::new();
        for calendar_id in calendars {
            let query = vec![
                ("timeMin".to_string(), time_min.clone()),
                ("timeMax".to_string(), time_max.clone()),
                ("singleEvents".to_string(), "true".to_string()),
                ("orderBy".to_string(), "startTime".to_string()),
                ("maxResults".to_string(), "250".to_string()),
            ];
            let outcome = request(
                &ctx,
                HttpMethod::Get,
                format!("{API_BASE}/calendars/{}/events", encode_id(&calendar_id)),
                query,
                None,
                &token,
            )
            .await;
            let response = match outcome {
                Ok(response) => response,
                Err(error) => {
                    formatted.insert(calendar_id, error);
                    continue;
                }
            };
            let result = handle_response(response.status, &response.body);
            if let Some(error) = result.get("error") {
                formatted.insert(calendar_id, json!({"error": error.clone()}));
                continue;
            }
            let events: Vec<Value> = result
                .get("items")
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .map(|item| {
                            let start = get_or(item, "start", json!({}));
                            let end = get_or(item, "end", json!({}));
                            json!({
                                "summary": get_or(item, "summary", json!("(No title)")),
                                "start": date_value(&start),
                                "end": date_value(&end),
                                "status": get_or(item, "status", json!("confirmed")),
                                "transparency": get_or(item, "transparency", json!("opaque")),
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            let (busy, free_slots, conflicts) =
                compute_busy_free_conflicts(&events, &window_start, &window_end);
            formatted.insert(
                calendar_id,
                json!({
                    "events": events,
                    "busy": busy,
                    "free_slots": free_slots,
                    "conflicts": conflicts,
                }),
            );
        }

        json!({
            "time_min": time_min,
            "time_max": time_max,
            "timezone": timezone,
            "calendars": Value::Object(formatted),
        })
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

fn tracking_params() -> Vec<ParamDef> {
    vec![
        optional("account", "string", json!("")),
        optional("workspace_id", "string", Value::Null),
        optional("agent_id", "string", Value::Null),
        optional("session_id", "string", Value::Null),
    ]
}

/// Every tool in this module, in contract order.
pub fn tools() -> Vec<RegisteredTool> {
    let mut check_availability = vec![
        ParamDef::required("time_min", "string"),
        ParamDef::required("time_max", "string"),
        optional("calendars", "array", Value::Null),
        optional("timezone", "string", json!("UTC")),
    ];
    check_availability.extend(tracking_params());

    let mut create_event = vec![
        ParamDef::required("summary", "string"),
        ParamDef::required("start_time", "string"),
        ParamDef::required("end_time", "string"),
        optional("calendar_id", "string", json!("primary")),
        optional("description", "string", Value::Null),
        optional("location", "string", Value::Null),
        optional("attendees", "array", Value::Null),
        optional("send_notifications", "boolean", json!(true)),
        optional("timezone", "string", Value::Null),
        optional("all_day", "boolean", json!(false)),
    ];
    create_event.extend(tracking_params());

    let mut delete_event = vec![
        ParamDef::required("event_id", "string"),
        optional("calendar_id", "string", json!("primary")),
        optional("send_notifications", "boolean", json!(true)),
    ];
    delete_event.extend(tracking_params());

    let mut get_calendar = vec![ParamDef::required("calendar_id", "string")];
    get_calendar.extend(tracking_params());

    let mut get_event = vec![
        ParamDef::required("event_id", "string"),
        optional("calendar_id", "string", json!("primary")),
    ];
    get_event.extend(tracking_params());

    let mut list_calendars = vec![optional("max_results", "integer", json!(100))];
    list_calendars.extend(tracking_params());

    let mut list_events = vec![
        optional("calendar_id", "string", json!("primary")),
        optional("time_min", "string", Value::Null),
        optional("time_max", "string", Value::Null),
        optional("max_results", "integer", json!(10)),
        optional("query", "string", Value::Null),
    ];
    list_events.extend(tracking_params());

    let mut update_event = vec![
        ParamDef::required("event_id", "string"),
        optional("calendar_id", "string", json!("primary")),
        optional("summary", "string", Value::Null),
        optional("start_time", "string", Value::Null),
        optional("end_time", "string", Value::Null),
        optional("description", "string", Value::Null),
        optional("location", "string", Value::Null),
        optional("attendees", "array", Value::Null),
        optional("remove_attendees", "array", Value::Null),
        optional("send_notifications", "boolean", json!(true)),
        optional("timezone", "string", Value::Null),
        optional("all_day", "boolean", json!(false)),
        optional("add_meet_link", "boolean", json!(false)),
    ];
    update_event.extend(tracking_params());

    vec![
        RegisteredTool::new(
            definition(
                "calendar_check_availability",
                "Check availability by listing actual events in the time range.",
                check_availability,
            ),
            handler_check_availability,
        ),
        RegisteredTool::new(
            definition(
                "calendar_create_event",
                "Create a new calendar event.",
                create_event,
            ),
            handler_create_event,
        ),
        RegisteredTool::new(
            definition(
                "calendar_delete_event",
                "Delete a calendar event.",
                delete_event,
            ),
            handler_delete_event,
        ),
        RegisteredTool::new(
            definition(
                "calendar_get_calendar",
                "Get details of a specific calendar.",
                get_calendar,
            ),
            handler_get_calendar,
        ),
        RegisteredTool::new(
            definition(
                "calendar_get_event",
                "Get details of a specific calendar event.",
                get_event,
            ),
            handler_get_event,
        ),
        RegisteredTool::new(
            definition(
                "calendar_list_calendars",
                "List all calendars accessible to the user.",
                list_calendars,
            ),
            handler_list_calendars,
        ),
        RegisteredTool::new(
            definition(
                "calendar_list_events",
                "List upcoming calendar events.",
                list_events,
            ),
            handler_list_events,
        ),
        RegisteredTool::new(
            definition(
                "calendar_update_event",
                "Update an existing calendar event. Only provided fields are changed.",
                update_event,
            ),
            handler_update_event,
        ),
    ]
}
