//! Version and feature-flag endpoints.
//!
//! Trace: SRV-02. Upstream: `framework/server/routes_config.py::handle_get_features`
//! (`/api/config/features`). `GET /api/version` and `GET /api/features` are
//! SRV-02 aliases: the pinned upstream has no such operations (the 226-route
//! OpenAPI reflects that), so they are marked `upstream: false` in the route
//! inventory and serve the same version/feature data the CLI and config
//! routes expose rather than inventing state.

use axum::Json;
use axum::Router;
use axum::extract::State;
use axum::routing::get;
use serde::Serialize;
use serde_json::Value;

use crate::app::AppState;
use crate::features;

/// Register the version/feature group.
pub fn register(router: Router<AppState>) -> Router<AppState> {
    router
        .route("/api/version", get(version))
        .route("/api/features", get(features_alias))
        .route("/api/config/features", get(features_alias))
}

/// `GET /api/version` body.
#[derive(Debug, Serialize)]
pub struct VersionResponse {
    /// This port's version (`1.0.15-rs.1`).
    pub version: &'static str,
    /// The upstream package and version.
    pub upstream: &'static str,
    /// The pinned upstream commit.
    pub upstream_commit: &'static str,
}

/// `GET /api/version`.
pub async fn version() -> Json<VersionResponse> {
    Json(VersionResponse {
        version: hive_foundation::version::PORT_VERSION,
        upstream: hive_foundation::version::UPSTREAM,
        upstream_commit: hive_foundation::version::UPSTREAM_COMMIT,
    })
}

/// `GET /api/features` and `GET /api/config/features`.
pub async fn features_alias(State(state): State<AppState>) -> Json<Value> {
    Json(features::features_response(&state.home))
}
