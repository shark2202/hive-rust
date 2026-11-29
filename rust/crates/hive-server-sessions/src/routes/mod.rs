//! Route group composition for the session domain.
//!
//! Trace: SRV-03/08/10. Parity: the route registrations in
//! `framework/server/routes_sessions.py::register_routes`,
//! `routes_execution.py::register_routes`,
//! `routes_messages.py::register_routes`,
//! `routes_events.py::register_routes`,
//! `routes_colony_workers.py`, `routes_skills.py`; reference
//! `go_hive/go-hive/internal/server/routes_sessions.go`,
//! `chat_routes.go`, `routes_events.go`, `routes_messages_extra.go`,
//! `routes_colony_workers.go`, `routes_skills.go`, `routes_reminders.go`.
//!
//! [`router`] returns the group router; a host mounts it after supplying a
//! [`GroupState`] via `.with_state(..)`.

use axum::Router;
use axum::extract::DefaultBodyLimit;
use axum::routing::{delete, get, patch, post};

use crate::state::GroupState;

pub mod attachments;
pub mod colony_tools;
pub mod events;
pub mod fork;
pub mod messages;
pub mod reminders;
pub mod report;
pub mod sessions;
pub mod skills;
pub mod stubs;

pub use hive_server::error::ApiError;

/// The session-domain router.
///
/// Multi-method paths are registered as separate `.route` calls: axum merges
/// method routers for the same path, and the route-coverage scan counts one
/// method per `.route` call.
pub fn router() -> Router<GroupState> {
    Router::new()
        .route("/api/sessions", get(sessions::list))
        .route("/api/sessions", post(sessions::create))
        .route("/api/sessions/live", get(sessions::live_stream))
        .route("/api/sessions/history", get(sessions::history))
        // Go compatibility alias: `DELETE /api/sessions/history/{id}` and the
        // `/session/{id}/colony` shape (the explicit colony route wins when
        // both patterns match).
        .route(
            "/api/sessions/{first}/{second}",
            delete(sessions::delete_alias),
        )
        .route("/api/sessions/{session_id}", get(sessions::detail))
        .route("/api/sessions/{session_id}", delete(sessions::stop))
        .route(
            "/api/sessions/{session_id}/snapshot",
            get(sessions::snapshot),
        )
        .route("/api/sessions/{session_id}/stats", get(sessions::stats))
        .route(
            "/api/sessions/{session_id}/live_tools",
            get(stubs::live_tools),
        )
        .route("/api/sessions/{session_id}/fork", post(fork::fork_session))
        .route("/api/sessions/{session_id}/title", patch(fork::set_title))
        .route("/api/sessions/{session_id}/reveal", post(sessions::reveal))
        .route(
            "/api/sessions/{session_id}/report-bundle",
            post(report::report_bundle),
        )
        .route(
            "/api/sessions/{session_id}/attachment/{filename}",
            get(attachments::download),
        )
        .route(
            "/api/sessions/{session_id}/upload-attachment",
            post(attachments::upload).layer(DefaultBodyLimit::max(
                hive_server::MAX_ATTACHMENT_UPLOAD_BYTES,
            )),
        )
        .route(
            "/api/sessions/{session_id}/events",
            get(events::session_events),
        )
        .route(
            "/api/sessions/{session_id}/events/history",
            get(events::history),
        )
        .route("/api/sessions/{session_id}/chat", post(stubs::chat))
        .route(
            "/api/sessions/{session_id}/queen-context",
            post(stubs::queen_context),
        )
        .route(
            "/api/sessions/{session_id}/record-message",
            post(stubs::record_message),
        )
        .route(
            "/api/sessions/{session_id}/cancel-queen",
            post(stubs::cancel_queen),
        )
        .route("/api/sessions/{session_id}/presence", post(stubs::presence))
        .route(
            "/api/sessions/{session_id}/mark-colony-spawned",
            post(stubs::mark_colony_spawned),
        )
        .route(
            "/api/sessions/{session_id}/compact-and-fork",
            post(stubs::compact_and_fork),
        )
        .route(
            "/api/sessions/{session_id}/colony",
            post(stubs::load_colony),
        )
        .route(
            "/api/sessions/{session_id}/colony",
            delete(stubs::unload_colony),
        )
        .route(
            "/api/sessions/{session_id}/colony/skills",
            get(colony_tools::skills),
        )
        .route(
            "/api/sessions/{session_id}/colony/tools",
            get(colony_tools::tools),
        )
        .route(
            "/api/sessions/{session_id}/dismiss-colony-pivot",
            post(stubs::dismiss_colony_pivot),
        )
        .route(
            "/api/sessions/{session_id}/colony/resolve_missed",
            post(stubs::resolve_missed),
        )
        .route("/api/sessions/{session_id}/reminders", get(reminders::list))
        .route(
            "/api/sessions/{session_id}/reminders",
            delete(reminders::dismiss),
        )
        .route(
            "/api/sessions/{session_id}/skill-installs",
            get(skills::list),
        )
        .route(
            "/api/sessions/{session_id}/skill-installs/{request_id}",
            post(skills::decide),
        )
        .route(
            "/api/sessions/{session_id}/triggers",
            get(stubs::list_triggers),
        )
        .route(
            "/api/sessions/{session_id}/triggers",
            post(stubs::create_trigger),
        )
        .route(
            "/api/sessions/{session_id}/triggers/{trigger_id}",
            patch(stubs::update_trigger),
        )
        .route(
            "/api/sessions/{session_id}/triggers/{trigger_id}/run",
            post(stubs::run_trigger),
        )
        .route(
            "/api/sessions/{session_id}/triggers/{trigger_id}/activate",
            post(stubs::activate_trigger),
        )
        .route(
            "/api/sessions/{session_id}/triggers/{trigger_id}/deactivate",
            post(stubs::deactivate_trigger),
        )
        .route("/api/messages/classify", post(messages::classify))
        .route(
            "/api/messages/classify-colony",
            post(messages::classify_colony),
        )
        .route("/api/events/global", get(events::global))
        .layer(DefaultBodyLimit::max(hive_server::MAX_JSON_BODY_BYTES))
}
