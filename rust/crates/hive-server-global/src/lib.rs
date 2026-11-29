#![forbid(unsafe_code)]
//! Global-data and CRM HTTP routes.
//!
//! Trace: SRV-04/SRV-07 (MAP.md). Upstream:
//! `framework/server/routes_colony_workers.py` (`/api/global/data/*`,
//! `/api/global/crm/status`, `/api/crm/*`) and
//! `framework/server/routes_events.py` (`/api/crm/changed`). Reference:
//! `go_hive/go-hive/internal/server/routes_colony_workers_global.go`,
//! `global_data.go` and `routes_events.go`. Contracts:
//! `contracts/openapi.json` — the 10 `/api/global/*` and 11 `/api/crm/*`
//! operations listed in `docs/ROUTE_GAPS.md`.
//!
//! # Composition
//!
//! [`GroupState`] carries the injectable global-DB client, the optional CRM
//! status client and the `/api/crm/changed` publisher. [`router()`] registers
//! the whole group; the host mounts it with `.with_state(state)`.
//!
//! ```ignore
//! let state = GroupState::new()
//!     .with_global_client(Arc::new(StorageGlobalClient::from_env(transport)?));
//! let app = hive_server_global::router().with_state(state);
//! ```
//!
//! # Boundaries
//!
//! * No client configured means the upstream *signed-out* answer
//!   (`401 {"error": …, "signed_out": true}`) for every proxy route and
//!   `501 crm_unavailable` for the CRM status route — never a fabricated
//!   success (R-021).
//! * Every path segment supplied by a caller is percent-encoded with the same
//!   rule as Python `urllib.parse.quote(value, safe="")`; identifier filters
//!   are validated by `hive-storage`'s grid builder, the single SQL trust
//!   boundary.
//! * Backend payloads pass through unmodified; only locally built SQL and
//!   grid envelopes are constructed.

pub mod crm;
pub mod errors;
pub mod global_data;
pub mod py;
pub mod responses;
pub mod state;

use axum::Router;
use axum::routing::{get, post};

pub use crm::CRM_ENTITIES;
pub use errors::{
    CrmError, CrmStatusError, EXIT_NOT_FOUND, EXIT_NOT_SIGNED_IN, EXIT_PERMISSION, GlobalDbError,
    NOT_SIGNED_IN_MESSAGE, crm_error_response, crm_status_error_response, global_error_response,
};
pub use global_data::{FOREIGN_KEY_SQL, GROUP_COUNTS_CAP, derive_lead_id, normalize_linkedin};
pub use state::{
    CrmChangeSink, CrmClient, GlobalDataClient, GroupState, NoopCrmChangeSink, StorageCrmClient,
    StorageGlobalClient,
};

/// The routes this crate registers, in upstream registration order.
pub const ROUTES: &[(&str, &str)] = &[
    ("GET", "/api/global/crm/status"),
    ("GET", "/api/global/data/tables"),
    ("GET", "/api/global/data/changes"),
    ("GET", "/api/global/data/foreign-keys"),
    ("GET", "/api/global/data/tables/{table}/rows"),
    ("POST", "/api/global/data/tables/{table}/query"),
    ("POST", "/api/global/data/tables/{table}/group-counts"),
    ("POST", "/api/global/data/tables/{table}/rows"),
    ("PATCH", "/api/global/data/tables/{table}/rows"),
    ("DELETE", "/api/global/data/tables/{table}/rows"),
    ("GET", "/api/crm/grid/schema"),
    ("POST", "/api/crm/grid/{entity}/query"),
    ("POST", "/api/crm/grid/{entity}/group-counts"),
    ("GET", "/api/crm/grid/{entity}/{id}"),
    ("POST", "/api/crm/grid/{entity}"),
    ("PATCH", "/api/crm/grid/{entity}/{id}"),
    ("DELETE", "/api/crm/grid/{entity}/{id}"),
    ("POST", "/api/crm/grid/{entity}/{id}/stage"),
    ("POST", "/api/crm/claim"),
    ("POST", "/api/crm/release"),
    ("POST", "/api/crm/changed"),
];

/// Build the route group. The caller supplies the [`GroupState`].
pub fn router() -> Router<GroupState> {
    Router::new()
        // Global (cross-colony) team DB.
        .route("/api/global/crm/status", get(crm::status))
        .route("/api/global/data/tables", get(global_data::list_tables))
        .route("/api/global/data/changes", get(global_data::list_changes))
        .route(
            "/api/global/data/foreign-keys",
            get(global_data::foreign_keys),
        )
        .route(
            "/api/global/data/tables/{table}/rows",
            get(global_data::table_rows)
                .post(global_data::insert_row)
                .patch(global_data::update_row)
                .delete(global_data::delete_row),
        )
        .route(
            "/api/global/data/tables/{table}/query",
            post(global_data::table_query),
        )
        .route(
            "/api/global/data/tables/{table}/group-counts",
            post(global_data::group_counts),
        )
        // CRM grid read layer + assignment writes + the change ping.
        .route("/api/crm/grid/schema", get(crm::grid_schema))
        .route("/api/crm/grid/{entity}/query", post(crm::entity_query))
        .route(
            "/api/crm/grid/{entity}/group-counts",
            post(crm::entity_group_counts),
        )
        .route("/api/crm/grid/{entity}", post(crm::entity_create))
        .route(
            "/api/crm/grid/{entity}/{id}",
            get(crm::entity_detail)
                .patch(crm::entity_update)
                .delete(crm::entity_delete),
        )
        .route(
            "/api/crm/grid/{entity}/{id}/stage",
            post(crm::entity_set_stage),
        )
        .route("/api/crm/claim", post(crm::claim))
        .route("/api/crm/release", post(crm::release))
        .route("/api/crm/changed", post(crm::changed))
}

/// [`router()`] with the state applied.
pub fn router_with(state: GroupState) -> Router {
    router().with_state(state)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn route_inventory_has_no_duplicates_and_matches_openapi_gap() {
        let mut seen = BTreeSet::new();
        for (method, path) in ROUTES {
            assert!(seen.insert((*method, *path)), "duplicate {method} {path}");
        }
        // 10 global operations + 11 CRM operations (docs/ROUTE_GAPS.md).
        assert_eq!(ROUTES.len(), 21);
    }
}
