//! Data-retention janitor: aged debug stores, finished-worker deep-clean and
//! cold queen session hygiene.
//!
//! Trace: RT-15 (MAP.md). Parity: `framework/maintenance/__init__.py`,
//! `retention.py`, `janitor.py`, `archive.py`, `cli.py`; reference
//! `go_hive/go-hive/internal/maintenance`. Configuration is the already-ported
//! `hive_conf::retention::RetentionConfig`.
//!
//! Manual trigger only (CLI `hive janitor run/status` or
//! `POST /api/maintenance/janitor/run`); there is no scheduler. Dry-run is the
//! default: callers pass `execute: true` to delete anything. Filesystem writes
//! go through `hive_foundation::atomicfs`, so a failed write never leaves a
//! half-written target (R-016).
//!
//! `run_once`/`load_last_report` are the testable `run`/`status` bodies; the
//! clap wiring belongs to CLI-06 (`hive-cli`).

#![forbid(unsafe_code)]

use thiserror::Error;

/// Errors surfaced by the janitor's safety checks and archive setup.
#[derive(Debug, Error)]
pub enum MaintenanceError {
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error("{0}")]
    Message(String),
}

impl MaintenanceError {
    /// True for an OS permission denial (the tier-1 "open handle?" skip).
    pub fn is_permission_denied(&self) -> bool {
        match self {
            MaintenanceError::Io(err) => err.kind() == std::io::ErrorKind::PermissionDenied,
            _ => false,
        }
    }
}

pub type MaintenanceResult<T> = Result<T, MaintenanceError>;

pub mod archive;
pub mod cli;
pub mod janitor;
pub mod retention;

/// Re-exported so callers do not need a second `hive-conf` import.
pub use hive_conf::retention::RetentionConfig;

pub use archive::ArchiveDisposer;
pub use janitor::{
    JanitorReport, RunOptions, clear_server_marker, live_server_owns_hive_home, load_last_report,
    maintenance_dir, run_once, save_report, server_marker_path, write_server_marker,
};
pub use retention::{
    DeleteDisposer, Disposer, DryRunDisposer, Manifest, PruneItem, SafetyContext, TargetReport,
};
