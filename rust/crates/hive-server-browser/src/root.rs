//! Dashboard entry point (`GET /`).
//!
//! Trace: SRV-12. Parity: `framework/server/app.py::{frontend_dist_dir,
//! _setup_static_serving}`; reference `go_hive/go-hive/internal/server/app.go`
//! (`handleSPA`).
//!
//! With an external `frontend/dist` the root serves `index.html`; without one
//! upstream registers no catch-all and the path answers its plain-text
//! `404: Not Found`. The actual file/traversal rules live in
//! [`hive_server::FrontendDist`], which is already the parity-tested SPA
//! server used by the core router.

use axum::extract::{Request, State};
use axum::response::Response;
use hive_server::static_files::not_found_text;

use crate::state::GroupState;

/// `GET /` — dashboard index, or upstream's 404 when no dist exists.
pub async fn index(State(state): State<GroupState>, request: Request) -> Response {
    let Some(frontend) = state.frontend.as_ref() else {
        return not_found_text();
    };
    let method = request.method().clone();
    frontend.serve(&method, request.uri().path()).await
}
