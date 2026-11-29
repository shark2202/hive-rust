//! Browser bridge status/tab routes and the `/api/browser/status/stream` SSE
//! feed.
//!
//! Upstream: `framework/server/app.py` (`handle_browser_status`,
//! `handle_browser_status_stream`, `handle_browser_tab_reveal`); reference
//! `go_hive/go-hive/internal/server/routesapp`.
//! The bridge probe needs an outbound localhost client, so it lands with the
//! browser integration task. No routes are wired yet.

use axum::Router;

use crate::app::AppState;

/// Register the browser group (currently empty).
pub fn register(router: Router<AppState>) -> Router<AppState> {
    router
}
