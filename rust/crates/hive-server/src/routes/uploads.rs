//! Uploads, attachment streaming and problem-report bundles (SRV-10).
//!
//! Upstream: `framework/server/routes_sessions.py` (attachment/upload paths),
//! `_session_report.py` (report bundle). Uses
//! [`crate::MAX_ATTACHMENT_UPLOAD_BYTES`] for its own cap.
//! No routes are wired yet; this is the registration seam.

use axum::Router;

use crate::app::AppState;

/// Register the upload group (currently empty).
pub fn register(router: Router<AppState>) -> Router<AppState> {
    router
}
