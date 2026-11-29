//! Process-global launch stages for the dashboard loading overlay.
//!
//! Trace: SRV-02. Parity: `framework/server/boot_status.py`; reference
//! `go_hive/go-hive/internal/server/boot_status.go`.
//!
//! Deliberately tiny: a stage is a display string, not a state machine.
//! Reporting is fire-and-forget from whatever task is bootstrapping; readers
//! get the latest stage plus the last [`MAX_HISTORY`] entries for debugging.
//! `updated_at`/`at` are float Unix seconds, exactly like Python's
//! `time.time()` and Go's `float64(UnixNano())/1e9`.

use std::sync::{Arc, LazyLock, Mutex, MutexGuard};

use serde::{Deserialize, Serialize};

/// History entries retained (Python `_MAX_HISTORY`).
pub const MAX_HISTORY: usize = 32;
/// Initial stage string before any report.
pub const DEFAULT_STAGE: &str = "Starting runtime";
/// Stage string used by `mark_ready()` with no argument.
pub const READY_STAGE: &str = "Ready";

/// One recorded stage transition (`{"stage", "detail", "at"}`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BootStageEntry {
    /// Human-readable stage.
    pub stage: String,
    /// Optional detail (queen id, file being scanned, ...).
    pub detail: String,
    /// Unix seconds when the stage was recorded.
    pub at: f64,
}

/// `GET /api/startup-status` body.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BootStatusSnapshot {
    /// Whether the latest bootstrap finished.
    pub ready: bool,
    /// Current stage string.
    pub stage: String,
    /// Current detail string.
    pub detail: String,
    /// Unix seconds of the latest update.
    pub updated_at: f64,
    /// Up to [`MAX_HISTORY`] most recent transitions, oldest first.
    pub history: Vec<BootStageEntry>,
}

struct Inner {
    ready: bool,
    stage: String,
    detail: String,
    updated_at: f64,
    history: Vec<BootStageEntry>,
}

/// A boot-status cell. [`BootStatus::global`] is the process-wide cell;
/// tests embed an independent one in [`crate::AppState`] instead of touching
/// process state.
#[derive(Clone)]
pub struct BootStatus {
    inner: Arc<Mutex<Inner>>,
}

impl Default for BootStatus {
    fn default() -> Self {
        Self::new()
    }
}

impl BootStatus {
    /// A fresh, not-ready cell (`Starting runtime`, empty history).
    pub fn new() -> Self {
        Self {
            inner: Arc::new(Mutex::new(Inner {
                ready: false,
                stage: DEFAULT_STAGE.to_string(),
                detail: String::new(),
                updated_at: hive_foundation::clock::epoch_seconds(),
                history: Vec::new(),
            })),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn record(&self, stage: String, detail: String, ready: bool) {
        let now = hive_foundation::clock::epoch_seconds();
        let mut inner = self.lock();
        inner.ready = ready;
        inner.stage = stage.clone();
        inner.detail = detail.clone();
        inner.updated_at = now;
        inner.history.push(BootStageEntry {
            stage,
            detail,
            at: now,
        });
        if inner.history.len() > MAX_HISTORY {
            let excess = inner.history.len() - MAX_HISTORY;
            inner.history.drain(..excess);
        }
    }

    /// `report(stage, detail)` — marks the runtime busy.
    pub fn report(&self, stage: impl Into<String>, detail: impl Into<String>) {
        self.record(stage.into(), detail.into(), false);
    }

    /// `mark_ready(stage)` — records that the current bootstrap finished.
    pub fn mark_ready(&self, stage: impl Into<String>) {
        self.record(stage.into(), String::new(), true);
    }

    /// `mark_ready()` with the default `"Ready"` stage.
    pub fn mark_ready_default(&self) {
        self.mark_ready(READY_STAGE);
    }

    /// Point-in-time snapshot for `GET /api/startup-status`.
    pub fn snapshot(&self) -> BootStatusSnapshot {
        let inner = self.lock();
        BootStatusSnapshot {
            ready: inner.ready,
            stage: inner.stage.clone(),
            detail: inner.detail.clone(),
            updated_at: inner.updated_at,
            history: inner.history.clone(),
        }
    }
}

static GLOBAL: LazyLock<BootStatus> = LazyLock::new(BootStatus::new);

/// The process-wide cell used by the HTTP server.
pub fn global() -> &'static BootStatus {
    &GLOBAL
}

/// Report a stage to the process-wide cell.
pub fn report(stage: impl Into<String>, detail: impl Into<String>) {
    global().report(stage, detail);
}

/// Mark the process-wide cell ready.
pub fn mark_ready(stage: impl Into<String>) {
    global().mark_ready(stage);
}

/// Snapshot of the process-wide cell.
pub fn get_status() -> BootStatusSnapshot {
    global().snapshot()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn initial_state_matches_python_defaults() {
        let boot = BootStatus::new();
        let snapshot = boot.snapshot();
        assert!(!snapshot.ready);
        assert_eq!(snapshot.stage, "Starting runtime");
        assert_eq!(snapshot.detail, "");
        assert!(snapshot.history.is_empty());
        assert!(snapshot.updated_at > 0.0);
    }

    #[test]
    fn report_marks_busy_and_appends_history() {
        let boot = BootStatus::new();
        boot.report("Preparing queen session", "queen_a");
        let snapshot = boot.snapshot();
        assert!(!snapshot.ready);
        assert_eq!(snapshot.stage, "Preparing queen session");
        assert_eq!(snapshot.detail, "queen_a");
        assert_eq!(snapshot.history.len(), 1);
        assert_eq!(snapshot.history[0].stage, "Preparing queen session");
        assert_eq!(snapshot.history[0].detail, "queen_a");
        assert_eq!(snapshot.history[0].at, snapshot.updated_at);
    }

    #[test]
    fn mark_ready_clears_detail() {
        let boot = BootStatus::new();
        boot.report("Booting", "detail");
        boot.mark_ready_default();
        let snapshot = boot.snapshot();
        assert!(snapshot.ready);
        assert_eq!(snapshot.stage, "Ready");
        assert_eq!(snapshot.detail, "");
        assert_eq!(snapshot.history.len(), 2);
        assert_eq!(snapshot.history[1].stage, "Ready");
        assert_eq!(snapshot.history[1].detail, "");
    }

    #[test]
    fn history_keeps_only_the_last_32_entries() {
        let boot = BootStatus::new();
        for index in 0..40 {
            boot.report(format!("stage-{index}"), "");
        }
        let snapshot = boot.snapshot();
        assert_eq!(snapshot.history.len(), MAX_HISTORY);
        assert_eq!(snapshot.history[0].stage, "stage-8");
        assert_eq!(snapshot.history[31].stage, "stage-39");
        assert_eq!(snapshot.stage, "stage-39");
    }

    #[test]
    fn global_cell_is_shared() {
        let before = global().snapshot();
        report("Global test stage", "x");
        let after = global().snapshot();
        assert!(!before.ready);
        assert_eq!(after.stage, "Global test stage");
        assert_eq!(global().snapshot().stage, "Global test stage");
    }
}
