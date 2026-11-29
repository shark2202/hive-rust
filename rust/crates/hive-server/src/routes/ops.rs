//! Tasks, events, logs, maintenance and sentinel routes (SRV-07).
//!
//! Upstream: `framework/server/routes_tasks.py`, `routes_events.py`,
//! `routes_logs.py`, `routes_maintenance.py`, `routes_sentinel.py`,
//! `routes_runtime_logs.py`.
//! No routes are wired yet; this is the registration seam.

use axum::Router;

use crate::app::AppState;

/// Register the operations group (currently empty).
pub fn register(router: Router<AppState>) -> Router<AppState> {
    router
}
