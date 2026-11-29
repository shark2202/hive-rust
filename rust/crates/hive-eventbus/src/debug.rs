//! `HIVE_DEBUG_EVENTS` — write every published event to a JSONL file.
//!
//! Parity: `framework/host/event_bus.py` module-level debug log and
//! `go_hive/go-hive/internal/eventbus/bus.go` debug helpers.
//!
//! * `1` / `true` / `full` → `HIVE_HOME/event_logs/<YYYYmmdd_HHMMSS>.jsonl`
//! * any other truthy value → that exact directory
//! * unset / empty / `0` / `false` → disabled

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;

use crate::clock::Clock;
use crate::event::AgentEvent;

/// Where the debug sink's configuration comes from.
#[derive(Clone, Debug, Default)]
pub enum DebugEventsSetting {
    /// Read `HIVE_DEBUG_EVENTS` when the bus is constructed.
    #[default]
    FromEnv,
    /// Force the sink off.
    Disabled,
    /// Use this raw value (tests, alternate configuration).
    Raw(String),
}

/// The truthiness rule for the raw environment value.
pub fn debug_events_enabled(raw: &str) -> bool {
    let trimmed = raw.trim();
    let lower = trimmed.to_ascii_lowercase();
    if matches!(lower.as_str(), "1" | "true" | "full") {
        return true;
    }
    !trimmed.is_empty() && !matches!(lower.as_str(), "0" | "false")
}

/// Lazy, process-local debug event sink (one per bus).
pub(crate) struct DebugLog {
    raw: String,
    enabled: bool,
    state: Mutex<DebugState>,
}

struct DebugState {
    ready: bool,
    file: Option<File>,
}

impl DebugLog {
    pub(crate) fn new(setting: DebugEventsSetting) -> Self {
        let raw = match setting {
            DebugEventsSetting::FromEnv => std::env::var("HIVE_DEBUG_EVENTS").unwrap_or_default(),
            DebugEventsSetting::Disabled => String::new(),
            DebugEventsSetting::Raw(raw) => raw,
        };
        let enabled = debug_events_enabled(&raw);
        Self {
            raw,
            enabled,
            state: Mutex::new(DebugState {
                ready: false,
                file: None,
            }),
        }
    }

    pub(crate) fn write(&self, event: &AgentEvent, clock: &dyn Clock) {
        if !self.enabled {
            return;
        }
        let mut state = match self.state.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        if !state.ready {
            state.file = open_debug_log(&self.raw, clock);
            state.ready = true;
        }
        let Some(file) = state.file.as_mut() else {
            return;
        };
        let Ok(line) = serde_json::to_string(&event.to_dict()) else {
            return;
        };
        let _ = file.write_all(line.as_bytes());
        let _ = file.write_all(b"\n");
        let _ = file.flush();
    }
}

fn open_debug_log(raw: &str, clock: &dyn Clock) -> Option<File> {
    let trimmed = raw.trim();
    let lower = trimmed.to_ascii_lowercase();
    let directory = if matches!(lower.as_str(), "1" | "true" | "full") {
        hive_home::resolve().ok()?.event_logs_dir()
    } else {
        PathBuf::from(trimmed)
    };
    fs::create_dir_all(&directory).ok()?;
    let name = format!("{}.jsonl", clock.now().format("%Y%m%d_%H%M%S"));
    OpenOptions::new()
        .create(true)
        .append(true)
        .open(directory.join(name))
        .ok()
}
