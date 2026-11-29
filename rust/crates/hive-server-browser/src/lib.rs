#![forbid(unsafe_code)]
//! Browser/discovery/root route group for the Hive HTTP server.
//!
//! Trace: SRV-04 (browser bridge panel, tab reveal, SSE status feed),
//! SRV-12 (static dashboard entry point), and `GET /api/discover` agent
//! discovery.
//!
//! Upstream (semantic source):
//! * `reference/framework/server/app.py` — `handle_browser_status`,
//!   `handle_browser_status_stream`, `handle_browser_tab_reveal`,
//!   `_probe_browser_bridge`, `_probe_browser_contexts`,
//!   `_active_tab_for_profile`, `_reveal_browser_tab`, `_setup_static_serving`.
//! * `reference/framework/server/routes_workers.py` —
//!   `handle_browser_contexts`, `handle_browser_tabs`,
//!   `handle_close_browser_context`.
//! * `reference/framework/server/routes_sessions.py::handle_discover`.
//! * `reference/framework/agents/discovery.py::discover_agents`.
//!
//! Reference implementation (structure and parity oracle, ADR-008):
//! `go_hive/go-hive/internal/server/routesapp/routes_app_extra.go`,
//! `routesbrowser/routes_browser_panel.go`,
//! `routesagents/routes_agents.go`, `internal/agents/discovery.go`.
//!
//! Contracts: `contracts/openapi.json` — `/api/browser/status`,
//! `/api/browser/status/stream`, `/api/browser/contexts`,
//! `/api/browser/contexts/close`, `/api/browser/tabs`,
//! `/api/browser/tab/reveal`, `/api/discover`, `GET /`.
//!
//! # Boundaries
//!
//! The actual browser bridge (GCU/Playwright) is not part of the v1 backend
//! (GOAL §4: browser tooling is G5). It enters this group through the
//! [`BrowserBackend`] trait. A missing or failing backend answers with the
//! **upstream envelope** — HTTP 200 plus `available: false`/`health:
//! "offline"` — never a fabricated success and never a bare 503 that the
//! desktop panel cannot distinguish from a healthy response (R-021).
//!
//! `GET /api/discover` scans the real `HIVE_HOME/colonies` tree. It reuses
//! `hive-home` layout helpers and `hive-colony` metadata readers instead of
//! duplicating path knowledge.
//!
//! `GET /` is the dashboard entry point: it serves the external
//! `frontend/dist/index.html` through [`hive_server::FrontendDist`] when one
//! exists and answers upstream's plain-text `404: Not Found` otherwise.

mod browser;
mod discover;
mod py;
mod root;
mod state;

use axum::Router;
use axum::routing::{get, post};

pub use browser::{BrowserBackend, BrowserContext, BrowserStatus, BrowserTab};
pub use state::{GroupState, LoadedPathSource, NoLoadedPaths, StaticLoadedPaths};

/// Upstream reason returned when the browser tooling is not loaded.
pub const BACKEND_UNAVAILABLE_REASON: &str = "gcu browser tools not loaded";

/// Build the browser/discover/root route table.
///
/// The returned router still lacks its [`GroupState`]; a host mounts it with
/// `router().with_state(group_state)`.
pub fn router() -> Router<GroupState> {
    Router::new()
        .route("/api/browser/status", get(browser::browser_status))
        .route(
            "/api/browser/status/stream",
            get(browser::browser_status_stream),
        )
        .route("/api/browser/contexts", get(browser::browser_contexts))
        .route(
            "/api/browser/contexts/close",
            post(browser::browser_contexts_close),
        )
        .route("/api/browser/tabs", get(browser::browser_tabs))
        .route("/api/browser/tab/reveal", post(browser::browser_tab_reveal))
        .route("/api/discover", get(discover::discover))
}

/// Routes plus dashboard hosting. Embedded hosts and the browser crate's own
/// tests use this; `hive-server-app` lets `hive-server`'s static fallback own
/// the dashboard so there is only one HTTP owner.
pub fn root_router() -> Router<GroupState> {
    router()
        .route("/", get(root::index))
        .route("/{*path}", get(root::index))
}
