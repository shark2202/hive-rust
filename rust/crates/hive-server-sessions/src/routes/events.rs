//! Event history and SSE routes.
//!
//! Trace: SRV-08. Parity: `framework/server/routes_sessions.py` —
//! `handle_session_events_history` (`_read_events_page`,
//! `_truncate_large_event`); `routes_events.py` — `handle_events`,
//! `handle_global_events`; reference
//! `go_hive/go-hive/internal/server/routes_events_history.go`,
//! `routes_events.go`, `chat_routes.go`.

use std::path::PathBuf;
use std::time::Duration;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::{StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use hive_eventbus::history::{
    EVENTS_HISTORY_DEFAULT_LIMIT, EVENTS_HISTORY_MAX_LIMIT, EVENTS_HISTORY_READ_TIMEOUT_S,
    read_events_page, truncate_large_event,
};
use serde_json::{Value, json};

use crate::paths;
use crate::state::GroupState;
use crate::util;

fn empty_history(session_id: &str, limit: i64) -> Json<Value> {
    Json(json!({
        "events": [],
        "session_id": session_id,
        "total": 0,
        "returned": 0,
        "truncated": false,
        "limit": limit,
        "start_index": 0,
        "start_offset": 0,
        "has_more_older": false,
    }))
}

/// `GET /api/sessions/{session_id}/events/history`.
pub async fn history(
    State(state): State<GroupState>,
    Path(session_id): Path<String>,
    uri: Uri,
) -> Response {
    let limit = util::query_int(
        uri.query(),
        "limit",
        Some(EVENTS_HISTORY_DEFAULT_LIMIT as i64),
    )
    .unwrap_or(EVENTS_HISTORY_DEFAULT_LIMIT as i64);
    let limit = if limit == 0 {
        EVENTS_HISTORY_DEFAULT_LIMIT as i64
    } else {
        limit
    }
    .clamp(1, EVENTS_HISTORY_MAX_LIMIT as i64);
    let before_offset = util::query_int(uri.query(), "before_offset", None);
    let before_index = util::query_int(uri.query(), "before_index", None);

    let Ok(queen_dir) = paths::find_queen_session_dir(&state.home, &session_id) else {
        return empty_history(&session_id, limit).into_response();
    };
    let events_path = queen_dir.join("events.jsonl");
    if !events_path.exists() {
        return empty_history(&session_id, limit).into_response();
    }

    let page_path: PathBuf = events_path;
    let before_upper = before_offset.map(|offset| offset.max(0) as u64);
    let read = tokio::time::timeout(
        Duration::from_secs_f64(EVENTS_HISTORY_READ_TIMEOUT_S),
        tokio::task::spawn_blocking(move || {
            read_events_page(&page_path, limit as usize, before_upper)
        }),
    )
    .await;
    let page = match read {
        Err(_elapsed) => {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({
                    "error": "events_history_timeout",
                    "session_id": session_id,
                })),
            )
                .into_response();
        }
        Ok(Err(_join)) => return empty_history(&session_id, limit).into_response(),
        Ok(Ok(Err(_io))) => return empty_history(&session_id, limit).into_response(),
        Ok(Ok(Ok(page))) => page,
    };

    let mut events: Vec<Value> = page.events.iter().map(truncate_large_event).collect();
    let returned = events.len() as i64;
    let start_index = if before_offset.is_none() {
        if returned > 0 {
            (page.total - returned + 1).max(1)
        } else {
            1
        }
    } else if let Some(before_index) = before_index {
        (before_index - returned).max(1)
    } else {
        1
    };
    for (index, event) in events.iter_mut().enumerate() {
        if let Value::Object(map) = event {
            map.insert("seq".to_string(), Value::from(start_index + index as i64));
        }
    }

    let response = json!({
        "events": events,
        "session_id": session_id,
        "total": page.total,
        "returned": returned,
        "truncated": page.total >= 0 && page.total > returned,
        "limit": limit,
        "start_index": start_index,
        "start_offset": page.start_offset,
        "has_more_older": page.start_offset > 0,
    });
    Json(response).into_response()
}

/// `GET /api/sessions/{session_id}/events`.
pub async fn session_events(
    State(state): State<GroupState>,
    Path(session_id): Path<String>,
) -> Response {
    let Some(runtime) = state.live.as_ref() else {
        return crate::routes::ApiError::not_found(format!("Session '{session_id}' not found"))
            .into_response();
    };
    if runtime.get(&session_id).is_none() {
        return crate::routes::ApiError::not_found(format!("Session '{session_id}' not found"))
            .into_response();
    }
    let Some(source) = state.events.as_ref() else {
        return crate::routes::ApiError::service_unavailable("session event bus is not available")
            .into_response();
    };
    match source.subscribe(&session_id) {
        hive_server::EventSubscription::Unsupported { reason } => {
            crate::routes::ApiError::service_unavailable(reason).into_response()
        }
        hive_server::EventSubscription::Stream(events) => {
            let snapshot = runtime.snapshot(&session_id);
            let stream = crate::sse::session_event_stream(events, snapshot, state.heartbeat);
            hive_server::sse::sse_response(stream)
        }
    }
}

/// `GET /api/events/global`.
pub async fn global(State(state): State<GroupState>) -> Response {
    let stream =
        crate::sse::GlobalEventStream::new(state.global_bus.clone(), state.global_keepalive);
    hive_server::sse::sse_response(stream)
}
