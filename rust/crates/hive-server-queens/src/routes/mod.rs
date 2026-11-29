//! Route groups and the router composition root.
//!
//! Trace: SRV-04/06/09. Registration order follows upstream's
//! `register_routes` calls closely enough that path precedence is stable:
//! static paths (`/api/queen/profiles`, `/api/colonies/tools-index`,
//! `/api/skills/scopes`, `/api/memories/file`) win over their `{param}`
//! siblings in `matchit`, independent of declaration order.

use axum::Router;

use crate::GroupState;

pub mod agents;
pub mod channels;
pub mod claude_code;
pub mod colonies;
pub mod mcp;
pub mod memories;
pub mod prompts;
pub mod queens;
pub mod skills;
pub mod tasks;
pub mod workers;

/// A route this crate registers but cannot serve without a live runtime.
///
/// Used by the contract test to keep the "explicit error, never a fake
/// success" inventory honest (R-021). Every entry answers `503` with
/// `{"error": reason}`.
pub struct UnimplementedRoute {
    /// HTTP method.
    pub method: &'static str,
    /// Axum path pattern.
    pub path: &'static str,
    /// Client-visible reason.
    pub reason: &'static str,
}

const NEEDS_SESSION_MANAGER: &str =
    "session manager is not wired in this build; the operation needs the live runtime";
const NEEDS_COLONY_RUNTIME: &str =
    "colony runtime is not wired in this build; worker control needs the live runtime";
const NEEDS_SKILLS_RUNTIME: &str =
    "skill mutation requires the live skills runtime (reload of running queens); not available";
const NEEDS_CHANNEL_HOST: &str =
    "channel host is not wired in this build; channel state needs the live runtime";
const NEEDS_QUEEN_MAIL: &str =
    "queen mail is configured but its runtime is not wired in this build";
const NEEDS_SOUL_RUNTIME: &str =
    "queen soul operations require the live queen runtime; not available";
const NEEDS_TOOLS_RUNTIME: &str =
    "the colony/queen tool catalog needs the live runtime; not available";
const NEEDS_COLONY_DATA: &str =
    "colony tracker database snapshots require the live runtime; not available";
const NEEDS_IMPORT_RUNTIME: &str = "colony archive import requires the request executor and streaming upload runtime; not available";
const NEEDS_DESKTOP: &str = "opening the OS file manager requires the desktop host; not available";
const NEEDS_PROVIDER_CHECK: &str =
    "provider key validation calls the provider network; not available in this build";

/// Operations registered with an explicit `503`.
pub const UNIMPLEMENTED: &[UnimplementedRoute] = &[
    UnimplementedRoute {
        method: "POST",
        path: "/api/queen/{queen_id}/session",
        reason: NEEDS_SESSION_MANAGER,
    },
    UnimplementedRoute {
        method: "POST",
        path: "/api/queen/{queen_id}/session/select",
        reason: NEEDS_SESSION_MANAGER,
    },
    UnimplementedRoute {
        method: "POST",
        path: "/api/queen/{queen_id}/session/new",
        reason: NEEDS_SESSION_MANAGER,
    },
    UnimplementedRoute {
        method: "POST",
        path: "/api/queen/{queen_id}/skills",
        reason: NEEDS_SKILLS_RUNTIME,
    },
    UnimplementedRoute {
        method: "PATCH",
        path: "/api/queen/{queen_id}/skills/{skill_name}",
        reason: NEEDS_SKILLS_RUNTIME,
    },
    UnimplementedRoute {
        method: "PUT",
        path: "/api/queen/{queen_id}/skills/{skill_name}/body",
        reason: NEEDS_SKILLS_RUNTIME,
    },
    UnimplementedRoute {
        method: "POST",
        path: "/api/queen/{queen_id}/skills/{skill_name}/rename",
        reason: NEEDS_SKILLS_RUNTIME,
    },
    UnimplementedRoute {
        method: "DELETE",
        path: "/api/queen/{queen_id}/skills/{skill_name}",
        reason: NEEDS_SKILLS_RUNTIME,
    },
    UnimplementedRoute {
        method: "POST",
        path: "/api/queen/{queen_id}/skills/reload",
        reason: NEEDS_SKILLS_RUNTIME,
    },
    UnimplementedRoute {
        method: "POST",
        path: "/api/skills/reload",
        reason: NEEDS_SKILLS_RUNTIME,
    },
    UnimplementedRoute {
        method: "POST",
        path: "/api/skills/upload",
        reason: NEEDS_SKILLS_RUNTIME,
    },
    UnimplementedRoute {
        method: "GET",
        path: "/api/queen/{queen_id}/soul",
        reason: NEEDS_SOUL_RUNTIME,
    },
    UnimplementedRoute {
        method: "PUT",
        path: "/api/queen/{queen_id}/soul",
        reason: NEEDS_SOUL_RUNTIME,
    },
    UnimplementedRoute {
        method: "POST",
        path: "/api/queen/{queen_id}/soul/reflect",
        reason: NEEDS_SOUL_RUNTIME,
    },
    UnimplementedRoute {
        method: "POST",
        path: "/api/queen/{queen_id}/soul/rollback",
        reason: NEEDS_SOUL_RUNTIME,
    },
    UnimplementedRoute {
        method: "POST",
        path: "/api/queen/{queen_id}/soul/proposals/{proposal_id}/decide",
        reason: NEEDS_SOUL_RUNTIME,
    },
    UnimplementedRoute {
        method: "POST",
        path: "/api/queen/{queen_id}/soul/proposals/{proposal_id}/probe",
        reason: NEEDS_SOUL_RUNTIME,
    },
    UnimplementedRoute {
        method: "GET",
        path: "/api/queen/{queen_id}/tools",
        reason: NEEDS_TOOLS_RUNTIME,
    },
    UnimplementedRoute {
        method: "PATCH",
        path: "/api/queen/{queen_id}/tools",
        reason: NEEDS_TOOLS_RUNTIME,
    },
    UnimplementedRoute {
        method: "DELETE",
        path: "/api/queen/{queen_id}/tools",
        reason: NEEDS_TOOLS_RUNTIME,
    },
    UnimplementedRoute {
        method: "GET",
        path: "/api/colony/{colony_id}/tools",
        reason: NEEDS_TOOLS_RUNTIME,
    },
    UnimplementedRoute {
        method: "PATCH",
        path: "/api/colony/{colony_id}/tools",
        reason: NEEDS_TOOLS_RUNTIME,
    },
    UnimplementedRoute {
        method: "GET",
        path: "/api/sessions/{session_id}/workers",
        reason: NEEDS_COLONY_RUNTIME,
    },
    UnimplementedRoute {
        method: "GET",
        path: "/api/sessions/{session_id}/workers/stream",
        reason: NEEDS_COLONY_RUNTIME,
    },
    UnimplementedRoute {
        method: "POST",
        path: "/api/sessions/{session_id}/workers/{worker_id}/stop",
        reason: NEEDS_COLONY_RUNTIME,
    },
    UnimplementedRoute {
        method: "POST",
        path: "/api/sessions/{session_id}/workers/stop-all",
        reason: NEEDS_COLONY_RUNTIME,
    },
    UnimplementedRoute {
        method: "GET",
        path: "/api/sessions/{session_id}/workers/{worker_id}/reap-timeline",
        reason: NEEDS_COLONY_RUNTIME,
    },
    UnimplementedRoute {
        method: "GET",
        path: "/api/colonies/{colony_id}/data/tables",
        reason: NEEDS_COLONY_DATA,
    },
    UnimplementedRoute {
        method: "GET",
        path: "/api/colonies/{colony_id}/data/changes",
        reason: NEEDS_COLONY_DATA,
    },
    UnimplementedRoute {
        method: "GET",
        path: "/api/colonies/{colony_id}/data/tables/{table}/rows",
        reason: NEEDS_COLONY_DATA,
    },
    UnimplementedRoute {
        method: "PATCH",
        path: "/api/colonies/{colony_id}/data/tables/{table}/rows",
        reason: NEEDS_COLONY_DATA,
    },
    UnimplementedRoute {
        method: "POST",
        path: "/api/colonies/import",
        reason: NEEDS_IMPORT_RUNTIME,
    },
    UnimplementedRoute {
        method: "POST",
        path: "/api/colonies/import/init",
        reason: NEEDS_IMPORT_RUNTIME,
    },
    UnimplementedRoute {
        method: "PUT",
        path: "/api/colonies/import/chunk/{upload_id}",
        reason: NEEDS_IMPORT_RUNTIME,
    },
    UnimplementedRoute {
        method: "GET",
        path: "/api/colonies/import/status/{upload_id}",
        reason: NEEDS_IMPORT_RUNTIME,
    },
    UnimplementedRoute {
        method: "POST",
        path: "/api/colonies/import/finalize/{upload_id}",
        reason: NEEDS_IMPORT_RUNTIME,
    },
    UnimplementedRoute {
        method: "DELETE",
        path: "/api/colonies/import/{upload_id}",
        reason: NEEDS_IMPORT_RUNTIME,
    },
    UnimplementedRoute {
        method: "POST",
        path: "/api/colonies/{colony_id}/reveal",
        reason: NEEDS_DESKTOP,
    },
    UnimplementedRoute {
        method: "POST",
        path: "/api/colony/{colony_id}/notifications/test",
        reason: NEEDS_CHANNEL_HOST,
    },
    UnimplementedRoute {
        method: "GET",
        path: "/api/colony/{colony_id}/notifications",
        reason: NEEDS_CHANNEL_HOST,
    },
    UnimplementedRoute {
        method: "PUT",
        path: "/api/colony/{colony_id}/notifications",
        reason: NEEDS_CHANNEL_HOST,
    },
    UnimplementedRoute {
        method: "GET",
        path: "/api/channels",
        reason: NEEDS_CHANNEL_HOST,
    },
    UnimplementedRoute {
        method: "POST",
        path: "/api/mcp/reload",
        reason: "MCP reconnect requires the live connection manager; not available",
    },
    UnimplementedRoute {
        method: "GET",
        path: "/api/queen-mail/queens",
        reason: NEEDS_QUEEN_MAIL,
    },
    UnimplementedRoute {
        method: "POST",
        path: "/api/queen-mail/letters",
        reason: NEEDS_QUEEN_MAIL,
    },
];

/// Compose every group router.
pub fn router() -> Router<GroupState> {
    Router::new()
        .merge(queens::routes())
        .merge(skills::routes())
        .merge(colonies::routes())
        .merge(workers::routes())
        .merge(agents::routes())
        .merge(tasks::routes())
        .merge(mcp::routes())
        .merge(memories::routes())
        .merge(prompts::routes())
        .merge(channels::routes())
        .merge(claude_code::routes())
}

/// Why an operation is not served, when it is in [`UNIMPLEMENTED`].
pub fn unimplemented_reason(method: &str, path: &str) -> Option<&'static str> {
    UNIMPLEMENTED
        .iter()
        .find(|route| route.method == method && route.path == path)
        .map(|route| route.reason)
}

/// Report the provider-key validation status for the queen LLM PUT handler.
pub(crate) fn provider_check_unavailable() -> &'static str {
    NEEDS_PROVIDER_CHECK
}
