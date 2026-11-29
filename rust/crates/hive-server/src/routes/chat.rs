//! Chat/execution/message and SSE routes (SRV-08).
//!
//! Upstream: `framework/server/routes_execution.py`, `routes_messages.py`,
//! `routes_events.py`, `sse.py`. The SSE transport itself lives in
//! [`crate::sse`]; these routes will convert [`crate::AppState::events`] streams
//! into frames.
//! No routes are wired yet; this is the registration seam.

use axum::Router;

use crate::app::AppState;

/// Register the chat group (currently empty).
pub fn register(router: Router<AppState>) -> Router<AppState> {
    router
}
