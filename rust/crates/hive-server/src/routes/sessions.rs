//! Session read/write/create/fork/title/attachment routes (SRV-03, SRV-10).
//!
//! Upstream: `framework/server/routes_sessions.py`,
//! `framework/server/_session_report.py`, `session_manager.py`.
//! No routes are wired yet; this is the registration seam.

use axum::Router;

use crate::app::AppState;

/// Register the session group (currently empty).
pub fn register(router: Router<AppState>) -> Router<AppState> {
    router
}
