//! Route groups and the frozen route inventory.
//!
//! Trace: SRV-01, SRV-02, SRV-11. Parity: `framework/server/app.py::create_app`
//! (route registration order) and the per-module `register_routes` functions.
//!
//! Each submodule is a registration point for one workstream. Today only the
//! health and meta groups carry routes; the other groups are intentionally
//! empty so later tasks (SRV-03…SRV-10) add routes to a small, owned file
//! instead of growing a monolith.
//!
//! [`REGISTERED_ROUTES`] is the machine-readable inventory the contract test
//! checks against `contracts/openapi.json`: every `upstream: true` entry must
//! exist in the frozen OpenAPI document, and the registered-count test keeps
//! the coverage number honest (4 of 226 operations at this stage).

use axum::Router;

use crate::app::AppState;

pub mod browser;
pub mod channels;
pub mod chat;
pub mod config;
pub mod health;
pub mod knowledge;
pub mod meta;
pub mod ops;
pub mod runtimes;
pub mod sessions;
pub mod uploads;

/// Frozen OpenAPI operation count (`contracts/openapi.json`).
pub const OPENAPI_OPERATION_TOTAL: usize = 226;

/// One registered route.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RegisteredRoute {
    /// HTTP method (`GET`, `POST`, ...).
    pub method: &'static str,
    /// Axum path pattern.
    pub path: &'static str,
    /// Owning route group (submodule name).
    pub group: &'static str,
    /// Whether the pinned upstream OpenAPI documents this operation.
    pub upstream: bool,
}

/// Routes wired by this crate, in upstream registration order.
pub const REGISTERED_ROUTES: &[RegisteredRoute] = &[
    RegisteredRoute {
        method: "GET",
        path: "/api/health",
        group: "health",
        upstream: true,
    },
    RegisteredRoute {
        method: "GET",
        path: "/api/health/resources",
        group: "health",
        upstream: true,
    },
    RegisteredRoute {
        method: "GET",
        path: "/api/startup-status",
        group: "health",
        upstream: true,
    },
    RegisteredRoute {
        method: "GET",
        path: "/api/config/features",
        group: "meta",
        upstream: true,
    },
    RegisteredRoute {
        method: "GET",
        path: "/api/version",
        group: "meta",
        upstream: false,
    },
    RegisteredRoute {
        method: "GET",
        path: "/api/features",
        group: "meta",
        upstream: false,
    },
];

/// Number of OpenAPI operations already covered by [`REGISTERED_ROUTES`].
pub fn upstream_route_count() -> usize {
    REGISTERED_ROUTES
        .iter()
        .filter(|route| route.upstream)
        .count()
}

/// Compose every route group.
pub fn register(router: Router<AppState>) -> Router<AppState> {
    let router = health::register(router);
    let router = meta::register(router);
    let router = sessions::register(router);
    let router = runtimes::register(router);
    let router = config::register(router);
    let router = knowledge::register(router);
    let router = ops::register(router);
    let router = chat::register(router);
    let router = channels::register(router);
    let router = browser::register(router);
    uploads::register(router)
}
