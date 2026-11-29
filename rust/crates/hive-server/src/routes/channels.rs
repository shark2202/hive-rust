//! Channels, QueenMail and Claude Code queen routes (SRV-09).
//!
//! Upstream: `framework/server/channels.py`, `queen_mail.py`,
//! `routes_claude_code_queens.py`. `/api/queen-mail/` keeps its desktop-token
//! bypass in [`crate::middleware::desktop_auth`].
//! No routes are wired yet; this is the registration seam.

use axum::Router;

use crate::app::AppState;

/// Register the channel group (currently empty).
pub fn register(router: Router<AppState>) -> Router<AppState> {
    router
}
