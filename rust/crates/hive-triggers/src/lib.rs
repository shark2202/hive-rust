//! Trigger definitions, croniter-compatible schedules and missed-fire math.
//!
//! Trace: DATA-13. Upstream: `framework/host/triggers.py` and the trigger
//! persistence helpers in `framework/tools/queen_lifecycle_tools.py`.
//! Reference: `go_hive/go-hive/internal/triggers` (structure and parity
//! fixture only; Python/croniter remains the semantic source).
//!
//! The module covers four observable surfaces:
//!
//! * [`cron`] — croniter 6.0.0 schedule parsing and next-match search
//!   (5/6/7 fields, macros, names, ranges, wrap-around, `L`/`#`, `?`, years).
//! * [`missed`] — `compute_missed`, the pure reconstruction of timer ticks
//!   that would have fired during a closed session.
//! * [`view`] — `build_trigger_view`, the authoritative UI projection.
//! * [`store`] — `triggers.json` read/write (atomic, Python-compatible JSON).

#![forbid(unsafe_code)]

pub mod cron;
pub mod iso;
pub mod missed;
pub mod store;
pub mod view;

pub use cron::{CronSchedule, is_valid_cron, next_cron_match};
pub use iso::{format_iso, parse_iso};
pub use missed::{MissedTrigger, compute_missed, missed_for_cron, missed_for_interval};
pub use store::{
    TRIGGERS_FILE_NAME, TriggerDefinition, read_agent_triggers_json, remove_trigger_from_agent,
    save_trigger_to_agent, write_agent_triggers_json,
};
pub use view::{TriggerFireStat, TriggerView, TriggerViewSession, build_trigger_view};

/// Maximum number of ticks reported per trigger (`_MAX_REPORTED_TICKS`).
pub const MAX_REPORTED_TICKS: usize = 100;
