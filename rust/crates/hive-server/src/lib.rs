#![forbid(unsafe_code)]
//! Hive HTTP service core: Axum router, middleware stack, health/startup
//! endpoints, static dashboard hosting and SSE transport.
//!
//! Trace: SRV-01, SRV-02, SRV-12. Upstream: `framework/server/app.py`,
//! `framework/server/boot_status.py`, `framework/server/sse.py`.
//! Reference: `go_hive/go-hive/internal/server/app.go`,
//! `go_hive/go-hive/internal/server/boot_status.go`,
//! `go_hive/go-hive/internal/server/http_limits.go`,
//! `go_hive/go-hive/internal/server/routesapp` and
//! `go_hive/go-hive/internal/server/routeutil`.
//! Contracts: `contracts/openapi.json` (`/api/health`,
//! `/api/health/resources`, `/api/startup-status`, `/api/config/features`),
//! `contracts/sse-frames/` (frame shape and heartbeat).
//!
//! # Boundaries
//!
//! * [`app::build_router`] is the composition root. Route-group modules under
//!   [`routes`] are registration points: later tasks add concrete routes in
//!   the matching group instead of growing one file.
//! * Runtime pieces that are not ported yet (session manager, colony runtime,
//!   event bus, resource monitor) enter through the traits in [`health`] and
//!   [`app`]. Missing capabilities answer with their explicit upstream failure
//!   (or the pre-sample shape), never an empty success (R-021).
//! * The middleware order mirrors `app.py::create_app`: request id (port-only),
//!   CORS (port-only), access log, desktop shared-secret auth, API no-store,
//!   panic boundary. `/api/queen-mail/` bypasses the desktop token exactly like
//!   upstream.

pub mod app;
pub mod boot_status;
pub mod error;
pub mod features;
pub mod health;
pub mod middleware;
pub mod routes;
pub mod sse;
pub mod static_files;

pub use app::{
    AppState, AppStateBuilder, EventSubscription, MAX_ATTACHMENT_UPLOAD_BYTES, MAX_JSON_BODY_BYTES,
    MAX_WEBHOOK_BODY_BYTES, SessionEventSource, apply_global_layers, base_router, build_router,
};
pub use boot_status::{BootStageEntry, BootStatus, BootStatusSnapshot};
pub use error::{ApiError, ApiResult};
pub use health::{
    ColonyRuntimeStats, EmptyResourceProvider, ExecutorState, LiveSessionSummary,
    RequestExecutorStats, ResourceDefaults, ResourceProvider, ResourceThresholds, SessionQuery,
};
pub use middleware::{AccessLogLevel, AccessLogger, RequestId, StderrAccessLogger};
pub use routes::{OPENAPI_OPERATION_TOTAL, REGISTERED_ROUTES, RegisteredRoute};
pub use sse::{PublishReport, SseFrame, SseHub, SseSubscription};
pub use static_files::FrontendDist;
