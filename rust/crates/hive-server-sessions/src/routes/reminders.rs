//! Per-session reminder read/dismiss surface.
//!
//! Trace: SRV-03/SRV-08. Parity-exempt: this route exists only in the Go port
//! (`go_hive/go-hive/internal/server/routes_reminders.go`); upstream
//! `framework/server` injects reminders as conversation blocks and has no REST
//! route. Without the reminder hub there are no pending reminders, so the
//! deterministic answer is the empty projection with the Go response shape.

use axum::Json;
use axum::extract::Path;
use serde_json::{Value, json};

use crate::routes::ApiError;

fn session_id_required(session_id: &str) -> Result<(), ApiError> {
    if session_id.is_empty() {
        Err(ApiError::bad_request("session_id required"))
    } else {
        Ok(())
    }
}

/// `GET /api/sessions/{session_id}/reminders` — read (and by default drain).
///
/// The Go `?drain=` switch is a no-op here: an empty hub drains to the same
/// empty list.
pub async fn list(Path(session_id): Path<String>) -> Result<Json<Value>, ApiError> {
    session_id_required(&session_id)?;
    Ok(Json(json!({
        "session_id": session_id,
        "reminders": [],
        "pending": 0,
        "active": false,
    })))
}

/// `DELETE /api/sessions/{session_id}/reminders` — dismiss every pending one.
pub async fn dismiss(Path(session_id): Path<String>) -> Result<Json<Value>, ApiError> {
    session_id_required(&session_id)?;
    Ok(Json(json!({
        "session_id": session_id,
        "cleared": 0,
    })))
}
