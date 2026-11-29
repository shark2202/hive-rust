//! Health, resource monitor and startup status.
//!
//! Trace: SRV-02. Upstream: `framework/server/app.py`
//! (`/api/health`, `/api/health/resources`, `/api/startup-status`).
//! Contract: `contracts/openapi.json`.

use axum::Router;
use axum::routing::get;

use crate::app::AppState;
use crate::health;

/// Register the health group.
pub fn register(router: Router<AppState>) -> Router<AppState> {
    router
        .route("/api/health", get(health::health))
        .route("/api/health/resources", get(health::health_resources))
        .route("/api/startup-status", get(startup_status))
}

/// `GET /api/startup-status` — coarse boot stage for the dashboard overlay.
pub async fn startup_status(
    axum::extract::State(state): axum::extract::State<AppState>,
) -> axum::Json<crate::boot_status::BootStatusSnapshot> {
    axum::Json(state.boot.snapshot())
}
