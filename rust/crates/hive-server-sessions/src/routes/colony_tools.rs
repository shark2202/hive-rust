//! Colony skills/tools views for a live session.
//!
//! Trace: SRV-03. Parity: `framework/server/routes_colony_workers.py` —
//! `handle_list_colony_skills`, `handle_list_colony_tools`; reference
//! `go_hive/go-hive/internal/server/routes_colony_workers.go`. Both answer
//! `{"skills": []}` / `{"tools": []}` when no colony runtime is bound (the
//! documented Go runtime-state gap) and 404 for an unknown session.

use axum::Json;
use axum::extract::{Path, State};
use serde_json::{Value, json};

use crate::routes::ApiError;
use crate::routes::stubs::live_session;
use crate::state::GroupState;

fn sort_by_name(values: &mut [Value]) {
    values.sort_by(|left, right| {
        left.get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .cmp(right.get("name").and_then(Value::as_str).unwrap_or(""))
    });
}

/// `GET /api/sessions/{session_id}/colony/skills`.
pub async fn skills(
    State(state): State<GroupState>,
    Path(session_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let session = live_session(&state, &session_id)?;
    let mut skills = session.colony_skills.unwrap_or_default();
    sort_by_name(&mut skills);
    Ok(Json(json!({ "skills": skills })))
}

/// `GET /api/sessions/{session_id}/colony/tools`.
pub async fn tools(
    State(state): State<GroupState>,
    Path(session_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let session = live_session(&state, &session_id)?;
    let mut tools = session.colony_tools.unwrap_or_default();
    sort_by_name(&mut tools);
    Ok(Json(json!({ "tools": tools })))
}
