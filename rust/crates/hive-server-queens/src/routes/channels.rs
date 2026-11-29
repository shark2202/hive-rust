//! Channel listing (`/api/channels`).
//!
//! Trace: SRV-09. Upstream: `framework/server/channels.py`.
//! Contract: `contracts/openapi.json` `/api/channels`.
//!
//! The upstream response is the server's live `channel_states` map, populated
//! at startup by loading Python entry points and starting/failing each one.
//! Neither the entry-point registry nor the host is available here, so the
//! operation answers `503` rather than claiming "no channels" (R-021).

use axum::Router;
use axum::response::Response;
use axum::routing::{get, post};

use crate::GroupState;
use crate::util::unavailable;

/// Register the channel group.
pub fn routes() -> Router<GroupState> {
    Router::new()
        .route("/api/channels", get(list_channels))
        .route("/api/queen-mail/queens", get(queen_mail_stub))
        .route("/api/queen-mail/letters", post(queen_mail_stub))
}

async fn list_channels() -> Response {
    unavailable("channel host is not wired in this build; channel state needs the live runtime")
}

async fn queen_mail_stub() -> Response {
    unavailable("queen mail is not wired in this build; the operation needs the live runtime")
}
