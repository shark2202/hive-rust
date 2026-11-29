//! Health and resource-monitor endpoints.
//!
//! Trace: SRV-02. Parity: `framework/server/app.py::handle_health`,
//! `handle_resources`; reference `go_hive/go-hive/internal/server/app.go`
//! (`handleHealth`) and `internal/server/routesapp` (`handleHealthResources`).
//!
//! Runtime pieces that are not ported yet are injected through traits:
//!
//! * [`SessionQuery`] — `SessionManager.list_sessions()` (health counts).
//! * [`RequestExecutorStats`] — the dedicated HTTP request executor snapshot.
//! * [`ResourceProvider`] — `ResourceMonitor.rollup`/`snapshot`. The default
//!   provider reproduces the monitor *before its first sample* (`verdict:
//!   "unknown"`, empty history), which is a real upstream state, not a fake
//!   success.
//! * [`ColonyRuntimeStats`] — live colony/worker counts for health context.
//!
//! `GET /api/health/resources` keeps upstream's query semantics:
//! `?full=1|true|yes` returns the whole buffer, otherwise `?history=N`
//! (default 120, invalid → 120, `N <= 0` → snapshot only).

use axum::Json;
use axum::extract::{Query, State};
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::app::{AppState, MAX_JSON_BODY_BYTES};

/// Python `framework.host.runtime_resources.SAMPLE_INTERVAL_S` default.
pub const DEFAULT_SAMPLE_INTERVAL_S: f64 = 15.0;
/// Python `_HISTORY_MAX` default (full-buffer depth; retained by providers).
pub const DEFAULT_HISTORY_MAX: i64 = 480;
/// Python `_WARN_AVAIL_FRAC` default.
pub const DEFAULT_WARN_AVAIL_FRAC: f64 = 0.25;
/// Python `_CRIT_AVAIL_FRAC` default.
pub const DEFAULT_CRIT_AVAIL_FRAC: f64 = 0.15;
/// Python `_WARN_RENDERERS` default.
pub const DEFAULT_WARN_RENDERERS: i64 = 45;
/// Python `_CRIT_RENDERERS` default.
pub const DEFAULT_CRIT_RENDERERS: i64 = 60;
/// Python `handle_resources` default history slice.
pub const DEFAULT_HISTORY_SLICE: i64 = 120;
/// Python `app.py` `client_max_size` (20 MiB), reused by the health route.
pub const HEALTH_CLIENT_MAX_SIZE: usize = MAX_JSON_BODY_BYTES;

/// One live session, reduced to the fields `/api/health` reads.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveSessionSummary {
    /// Session id.
    pub id: String,
    /// `session.colony_id` — `None` for a queen-only session.
    pub colony_id: Option<String>,
}

/// `SessionManager.list_sessions()` seam.
pub trait SessionQuery: Send + Sync {
    /// Live sessions, insertion order irrelevant to the counters.
    fn list_sessions(&self) -> Vec<LiveSessionSummary>;
}

/// `{"max_workers", "active", "queued"}` request-executor snapshot.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecutorState {
    /// `HIVE_REQUEST_EXECUTOR_MAX` (default 32).
    pub max_workers: usize,
    /// Worker threads currently alive.
    pub active: usize,
    /// Work items queued behind the pool.
    pub queued: usize,
}

/// Request-executor snapshot seam.
pub trait RequestExecutorStats: Send + Sync {
    /// Current executor state.
    fn state(&self) -> ExecutorState;
}

/// Default executor snapshot: the configured `max_workers`, no live pool.
///
/// The Rust server runs handlers on the tokio runtime rather than a Python
/// thread pool; until a bounded blocking pool is wired, reporting zero
/// active/queued workers is the truthful state.
#[derive(Clone, Debug)]
pub struct DefaultExecutorStats {
    max_workers: usize,
}

impl Default for DefaultExecutorStats {
    fn default() -> Self {
        Self::from_env()
    }
}

impl DefaultExecutorStats {
    /// Resolve `HIVE_REQUEST_EXECUTOR_MAX` like `app.py::get_request_executor`
    /// (unset, empty or invalid → 32).
    pub fn from_env() -> Self {
        Self::from_lookup(|name| std::env::var(name).ok())
    }

    /// Env-injectable constructor for tests.
    pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Self {
        let max_workers = lookup("HIVE_REQUEST_EXECUTOR_MAX")
            .map(|raw| raw.trim().to_string())
            .filter(|raw| !raw.is_empty())
            .and_then(|raw| raw.parse::<usize>().ok())
            .unwrap_or(32);
        Self { max_workers }
    }
}

impl RequestExecutorStats for DefaultExecutorStats {
    fn state(&self) -> ExecutorState {
        ExecutorState {
            max_workers: self.max_workers,
            active: 0,
            queued: 0,
        }
    }
}

/// Resource-monitor thresholds resolved from `HIVE_RESOURCE_*` env vars.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct ResourceThresholds {
    /// `HIVE_RESOURCE_WARN_AVAIL_FRAC` (default 0.25).
    pub warn_avail_frac: f64,
    /// `HIVE_RESOURCE_CRIT_AVAIL_FRAC` (default 0.15).
    pub crit_avail_frac: f64,
    /// `HIVE_RESOURCE_WARN_RENDERERS` (default 45).
    pub warn_renderers: i64,
    /// `HIVE_RESOURCE_CRIT_RENDERERS` (default 60).
    pub crit_renderers: i64,
}

impl Default for ResourceThresholds {
    fn default() -> Self {
        Self::from_lookup(|_| None)
    }
}

impl ResourceThresholds {
    /// Resolve the env overrides; a bad value falls back to its default with
    /// no error (Python logs a warning and continues).
    pub fn from_env() -> Self {
        Self::from_lookup(|name| std::env::var(name).ok())
    }

    /// Env-injectable constructor for tests.
    pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Self {
        Self {
            warn_avail_frac: env_f64(
                &lookup,
                "HIVE_RESOURCE_WARN_AVAIL_FRAC",
                DEFAULT_WARN_AVAIL_FRAC,
            ),
            crit_avail_frac: env_f64(
                &lookup,
                "HIVE_RESOURCE_CRIT_AVAIL_FRAC",
                DEFAULT_CRIT_AVAIL_FRAC,
            ),
            warn_renderers: env_i64(
                &lookup,
                "HIVE_RESOURCE_WARN_RENDERERS",
                DEFAULT_WARN_RENDERERS,
            ),
            crit_renderers: env_i64(
                &lookup,
                "HIVE_RESOURCE_CRIT_RENDERERS",
                DEFAULT_CRIT_RENDERERS,
            ),
        }
    }
}

/// Monitor defaults used by [`EmptyResourceProvider`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ResourceDefaults {
    /// Sampler cadence (`HIVE_RESOURCE_INTERVAL_S`, default 15.0).
    pub interval_s: f64,
    /// Health thresholds.
    pub thresholds: ResourceThresholds,
}

impl Default for ResourceDefaults {
    fn default() -> Self {
        Self::from_lookup(|_| None)
    }
}

impl ResourceDefaults {
    /// Resolve env overrides.
    pub fn from_env() -> Self {
        Self::from_lookup(|name| std::env::var(name).ok())
    }

    /// Env-injectable constructor for tests.
    pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Self {
        Self {
            interval_s: env_f64(
                &lookup,
                "HIVE_RESOURCE_INTERVAL_S",
                DEFAULT_SAMPLE_INTERVAL_S,
            ),
            thresholds: ResourceThresholds::from_lookup(&lookup),
        }
    }
}

fn env_f64(lookup: &impl Fn(&str) -> Option<String>, name: &str, default: f64) -> f64 {
    match lookup(name) {
        Some(raw) => raw.trim().parse::<f64>().unwrap_or(default),
        None => default,
    }
}

fn env_i64(lookup: &impl Fn(&str) -> Option<String>, name: &str, default: i64) -> i64 {
    match lookup(name) {
        Some(raw) => raw.trim().parse::<i64>().unwrap_or(default),
        None => default,
    }
}

/// Resource-monitor seam: `ResourceMonitor.rollup` and `snapshot`.
pub trait ResourceProvider: Send + Sync {
    /// Compact summary folded into `/api/health`.
    fn rollup(&self) -> Value;
    /// Snapshot body for `/api/health/resources`.
    ///
    /// `history_n == None` means the whole buffer (`?full=1`); `Some(0)`
    /// means snapshot-only; positive values slice the tail.
    fn snapshot(&self, history_n: Option<i64>) -> Value;
}

/// The pre-first-sample monitor state (`available: false`, `verdict:
/// "unknown"`, empty history) with env-resolved thresholds/cadence.
#[derive(Clone, Copy, Debug, Default)]
pub struct EmptyResourceProvider {
    defaults: ResourceDefaults,
}

impl EmptyResourceProvider {
    /// Resolve defaults from the process environment.
    pub fn from_env() -> Self {
        Self {
            defaults: ResourceDefaults::from_env(),
        }
    }

    /// Use explicit defaults (tests).
    pub fn with_defaults(defaults: ResourceDefaults) -> Self {
        Self { defaults }
    }

    /// The declared defaults.
    pub fn defaults(&self) -> ResourceDefaults {
        self.defaults
    }
}

impl ResourceProvider for EmptyResourceProvider {
    fn rollup(&self) -> Value {
        // Python `rollup()` before the first sample.
        let mut out = Map::new();
        out.insert("verdict".to_string(), Value::String("unknown".to_string()));
        Value::Object(out)
    }

    fn snapshot(&self, history_n: Option<i64>) -> Value {
        // `history_n` only bounds a buffer this provider does not have; keeping
        // the parameter documents the future provider contract.
        let _ = history_n;
        let thresholds = self.defaults.thresholds;
        let mut threshold_map = Map::new();
        // Python falls back to the raw fractions when there is no sample yet.
        threshold_map.insert(
            "warn_avail_mb".to_string(),
            f64_value(thresholds.warn_avail_frac),
        );
        threshold_map.insert(
            "crit_avail_mb".to_string(),
            f64_value(thresholds.crit_avail_frac),
        );
        threshold_map.insert(
            "warn_avail_frac".to_string(),
            f64_value(thresholds.warn_avail_frac),
        );
        threshold_map.insert(
            "crit_avail_frac".to_string(),
            f64_value(thresholds.crit_avail_frac),
        );
        threshold_map.insert(
            "warn_renderers".to_string(),
            Value::from(thresholds.warn_renderers),
        );
        threshold_map.insert(
            "crit_renderers".to_string(),
            Value::from(thresholds.crit_renderers),
        );

        let mut out = Map::new();
        out.insert("available".to_string(), Value::Bool(false));
        out.insert(
            "interval_s".to_string(),
            f64_value(self.defaults.interval_s),
        );
        out.insert("thresholds".to_string(), Value::Object(threshold_map));
        out.insert("history".to_string(), Value::Array(Vec::new()));
        out.insert("verdict".to_string(), Value::String("unknown".to_string()));
        Value::Object(out)
    }
}

fn f64_value(value: f64) -> Value {
    serde_json::Number::from_f64(value)
        .map(Value::Number)
        .unwrap_or(Value::Null)
}

/// Live colony/worker counts for resource context (colony runtime seam).
pub trait ColonyRuntimeStats: Send + Sync {
    /// Number of live colony runtimes.
    fn colony_count(&self) -> usize;
    /// Sum of `active_worker_count` across live runtimes.
    fn active_worker_count(&self) -> usize;
}

/// `/api/health` response (`app.py::handle_health`).
#[derive(Debug, Serialize)]
struct HealthResponse {
    status: &'static str,
    sessions: usize,
    agents_loaded: usize,
    resources: Value,
    request_executor: ExecutorState,
}

/// `GET /api/health` — simple health check plus the resource rollup.
pub async fn health(State(state): State<AppState>) -> Response {
    let sessions = state
        .sessions
        .as_ref()
        .map(|manager| manager.list_sessions())
        .unwrap_or_default();
    // Python: `sum(1 for s in sessions if s.colony_id is not None)`.
    let agents_loaded = sessions
        .iter()
        .filter(|session| session.colony_id.is_some())
        .count();
    let body = HealthResponse {
        status: "ok",
        sessions: sessions.len(),
        agents_loaded,
        resources: state.resources.rollup(),
        request_executor: state.executor.state(),
    };
    Json(body).into_response()
}

/// Query string for `/api/health/resources`.
#[derive(Debug, Default, Deserialize)]
pub struct ResourceQuery {
    /// `?full=1|true|yes` (case-insensitive).
    pub full: Option<String>,
    /// `?history=N` (default 120, invalid → 120).
    pub history: Option<String>,
}

/// Whether `full` is truthy, matching Python's explicit check: `"1"`,
/// `"true"` and `"yes"` only (so `full=0`/`full=false` stay bounded).
pub fn full_is_truthy(raw: Option<&str>) -> bool {
    matches!(
        raw.map(str::trim).map(str::to_lowercase).as_deref(),
        Some("1" | "true" | "yes")
    )
}

/// Python `int()` over a query value; supports surrounding whitespace,
/// signs and PEP 515 underscores (`1_000`), rejects anything else.
pub fn parse_python_int(raw: &str) -> Option<i64> {
    let text = raw.trim();
    if text.is_empty() {
        return None;
    }
    let (negative, digits) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text.strip_prefix('+').unwrap_or(text)),
    };
    if digits.is_empty() || digits.starts_with('_') || digits.ends_with('_') {
        return None;
    }
    let mut value: i64 = 0;
    let mut previous_underscore = false;
    for character in digits.chars() {
        if character == '_' {
            if previous_underscore {
                return None;
            }
            previous_underscore = true;
            continue;
        }
        previous_underscore = false;
        let digit = character.to_digit(10)?;
        value = value.checked_mul(10)?.checked_add(i64::from(digit))?;
    }
    Some(if negative { -value } else { value })
}

/// Resolve upstream's `history_n`: `None` = full buffer, `Some(n)` = tail
/// slice.
pub fn resolve_history_n(query: &ResourceQuery) -> Option<i64> {
    if full_is_truthy(query.full.as_deref()) {
        return None;
    }
    let raw = query
        .history
        .as_deref()
        .map(str::to_string)
        .unwrap_or_else(|| DEFAULT_HISTORY_SLICE.to_string());
    Some(parse_python_int(&raw).unwrap_or(DEFAULT_HISTORY_SLICE))
}

/// `GET /api/health/resources` — the built-in resource-monitor snapshot.
pub async fn health_resources(
    State(state): State<AppState>,
    Query(query): Query<ResourceQuery>,
) -> Response {
    let history_n = resolve_history_n(&query);
    Json(state.resources.snapshot(history_n)).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_truthiness_is_explicit() {
        assert!(full_is_truthy(Some("1")));
        assert!(full_is_truthy(Some("TRUE")));
        assert!(full_is_truthy(Some(" yes ")));
        assert!(!full_is_truthy(Some("0")));
        assert!(!full_is_truthy(Some("false")));
        assert!(!full_is_truthy(Some("off")));
        assert!(!full_is_truthy(None));
    }

    #[test]
    fn history_defaults_and_invalid_values() {
        let query = ResourceQuery::default();
        assert_eq!(resolve_history_n(&query), Some(120));

        let invalid = ResourceQuery {
            full: None,
            history: Some("nope".to_string()),
        };
        assert_eq!(resolve_history_n(&invalid), Some(120));

        let bounded = ResourceQuery {
            full: Some("false".to_string()),
            history: Some("0".to_string()),
        };
        assert_eq!(resolve_history_n(&bounded), Some(0));

        let full = ResourceQuery {
            full: Some("yes".to_string()),
            history: Some("5".to_string()),
        };
        assert_eq!(resolve_history_n(&full), None);
    }

    #[test]
    fn python_int_parsing() {
        assert_eq!(parse_python_int("120"), Some(120));
        assert_eq!(parse_python_int(" +7 "), Some(7));
        assert_eq!(parse_python_int("-3"), Some(-3));
        assert_eq!(parse_python_int("1_000"), Some(1000));
        assert_eq!(parse_python_int("_1"), None);
        assert_eq!(parse_python_int("1__0"), None);
        assert_eq!(parse_python_int("1.5"), None);
        assert_eq!(parse_python_int(""), None);
    }

    #[test]
    fn empty_snapshot_matches_presample_shape() {
        let provider =
            EmptyResourceProvider::with_defaults(ResourceDefaults::from_lookup(|_| None));
        let snapshot = provider.snapshot(Some(120));
        assert_eq!(snapshot["available"], Value::Bool(false));
        assert_eq!(snapshot["interval_s"], serde_json::json!(15.0));
        assert_eq!(snapshot["history"], serde_json::json!([]));
        assert_eq!(snapshot["verdict"], "unknown");
        assert_eq!(
            snapshot["thresholds"]["warn_avail_mb"],
            serde_json::json!(0.25)
        );
        assert_eq!(
            snapshot["thresholds"]["crit_avail_mb"],
            serde_json::json!(0.15)
        );
        assert_eq!(
            snapshot["thresholds"]["warn_renderers"],
            serde_json::json!(45)
        );
        assert_eq!(
            snapshot["thresholds"]["crit_renderers"],
            serde_json::json!(60)
        );
        assert_eq!(provider.rollup(), serde_json::json!({"verdict": "unknown"}));
    }

    #[test]
    fn threshold_env_overrides_and_bad_values() {
        let defaults = ResourceDefaults::from_lookup(|name| match name {
            "HIVE_RESOURCE_INTERVAL_S" => Some("5".to_string()),
            "HIVE_RESOURCE_WARN_AVAIL_FRAC" => Some("0.4".to_string()),
            "HIVE_RESOURCE_CRIT_AVAIL_FRAC" => Some("garbage".to_string()),
            "HIVE_RESOURCE_WARN_RENDERERS" => Some("10".to_string()),
            _ => None,
        });
        assert_eq!(defaults.interval_s, 5.0);
        assert_eq!(defaults.thresholds.warn_avail_frac, 0.4);
        assert_eq!(defaults.thresholds.crit_avail_frac, DEFAULT_CRIT_AVAIL_FRAC);
        assert_eq!(defaults.thresholds.warn_renderers, 10);
        assert_eq!(defaults.thresholds.crit_renderers, DEFAULT_CRIT_RENDERERS);
    }

    #[test]
    fn executor_max_workers_resolution() {
        let from_env = DefaultExecutorStats::from_lookup(|name| match name {
            "HIVE_REQUEST_EXECUTOR_MAX" => Some(" 8 ".to_string()),
            _ => None,
        });
        assert_eq!(from_env.state().max_workers, 8);

        let fallback = DefaultExecutorStats::from_lookup(|name| match name {
            "HIVE_REQUEST_EXECUTOR_MAX" => Some("bogus".to_string()),
            _ => None,
        });
        assert_eq!(fallback.state().max_workers, 32);
        assert_eq!(fallback.state().active, 0);
        assert_eq!(fallback.state().queued, 0);
    }
}
