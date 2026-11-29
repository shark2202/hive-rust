//! Configuration, credentials, models and rate-limit routes (SRV-05).
//!
//! Upstream: `framework/server/routes_config.py`,
//! `routes_credentials.py`, `routes_models.py`, `routes_soul.py`.
//! No routes are wired yet; this is the registration seam.

use axum::Router;

use crate::app::AppState;

/// Register the configuration group (currently empty).
pub fn register(router: Router<AppState>) -> Router<AppState> {
    router
}
