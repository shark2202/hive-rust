//! Queens, colonies, workers and agent routes (SRV-04).
//!
//! Upstream: `framework/server/routes_queens.py`, `routes_colonies.py`,
//! `routes_colony_workers.py`, `routes_workers.py`, `routes_agents.py`.
//! No routes are wired yet; this is the registration seam.

use axum::Router;

use crate::app::AppState;

/// Register the runtime group (currently empty).
pub fn register(router: Router<AppState>) -> Router<AppState> {
    router
}
