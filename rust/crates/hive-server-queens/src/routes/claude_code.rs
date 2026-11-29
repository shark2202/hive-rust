//! Claude Code queens (`/api/claude-code-queens*`).
//!
//! Trace: SRV-09. Upstream: `framework/server/routes_claude_code_queens.py`,
//! `framework/server/claude_code_queens.py`.
//! Contract: `contracts/openapi.json` `/api/claude-code-queens`,
//! `/api/claude-code-queens/{queen_id}/conversations/{session_id}`.
//!
//! Upstream gates on the live `QueenMail` object: with queen mail disabled it
//! answers `{"queens": []}` and 404 for a transcript. With mail enabled the
//! list embeds per-conversation progress read by the mail runtime, so that
//! case answers `503` here (R-021). A configured queen id with no mail runtime
//! is also 503, never a fabricated empty transcript.

use axum::Router;
use axum::extract::{Path, State};
use axum::response::Response;
use axum::routing::get;
use serde_json::{Map, Value, json};

use crate::GroupState;
use crate::util::{ok, unavailable, validate_path_segment, validate_queen_id};

/// Register the Claude Code queen group.
pub fn routes() -> Router<GroupState> {
    Router::new()
        .route("/api/claude-code-queens", get(list))
        .route(
            "/api/claude-code-queens/{queen_id}/conversations/{session_id}",
            get(transcript),
        )
}

fn queen_mail_section(state: &GroupState) -> Map<String, Value> {
    hive_conf::section(state.home(), "queen_mail").unwrap_or_default()
}

fn claude_code_queens(state: &GroupState) -> Map<String, Value> {
    queen_mail_section(state)
        .get("claude_code")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default()
}

fn mail_enabled(config: &Map<String, Value>) -> bool {
    config.get("enabled") == Some(&Value::Bool(true))
}

async fn list(State(state): State<GroupState>) -> Response {
    let config = queen_mail_section(&state);
    if !mail_enabled(&config) {
        return ok(json!({ "queens": [] }));
    }
    let queens = claude_code_queens(&state);
    if queens.is_empty() {
        // Mail is enabled but no Claude Code queen is configured: upstream's
        // loop has nothing to render.
        return ok(json!({ "queens": [] }));
    }
    unavailable(
        "queen mail is configured but its runtime is not wired in this build; \
         per-conversation progress needs it",
    )
}

async fn transcript(
    State(state): State<GroupState>,
    Path((queen_id, session_id)): Path<(String, String)>,
) -> Response {
    let config = queen_mail_section(&state);
    // Path segments that would reach the conversation store are rejected
    // before any filesystem join (R-016); the response matches "unknown".
    let known = mail_enabled(&config)
        && validate_queen_id(&queen_id)
        && validate_path_segment(&session_id)
        && claude_code_queens(&state).contains_key(&queen_id);
    if !known {
        return crate::util::not_found(format!("No conversation '{session_id}' of '{queen_id}'"));
    }
    unavailable(
        "queen mail is configured but its runtime is not wired in this build; \
         transcripts need it",
    )
}
