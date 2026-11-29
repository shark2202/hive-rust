//! Append-only JSONL log with the upstream self-healing write path.
//!
//! Parity: `framework/host/event_log.py::EventLogFile` and
//! `go_hive/go-hive/internal/eventbus/event_log.go`. A single failed write
//! reopens the file once; a failed reopen nulls the handle so later writes
//! short-circuit instead of raising on every event.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

struct LogState {
    fh: Option<File>,
    broken: bool,
}

/// A JSONL file that survives a transient write failure by reopening.
pub struct EventLogFile {
    path: PathBuf,
    state: Mutex<LogState>,
}

impl EventLogFile {
    /// Open (or create) `path`, creating parent directories eagerly.
    pub fn new(path: impl Into<PathBuf>) -> io::Result<Self> {
        let path = path.into();
        let fh = open_append(&path)?;
        Ok(Self {
            path,
            state: Mutex::new(LogState {
                fh: Some(fh),
                broken: false,
            }),
        })
    }

    /// Path this log writes to.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// True after a write failed and the reopen also failed.
    pub fn broken(&self) -> bool {
        lock_state(&self.state).broken
    }

    /// Append `line` plus a newline and flush. Never panics, never returns an
    /// error: the bus must keep delivering events even when disk I/O breaks.
    pub fn write(&self, line: &str) {
        let mut state = lock_state(&self.state);
        let Some(file) = state.fh.as_mut() else {
            return;
        };
        if write_line(file, line).is_ok() {
            return;
        }

        // Reopen at the recorded path, then retry once.
        state.fh = None;
        match open_append(&self.path) {
            Ok(mut file) => {
                if write_line(&mut file, line).is_ok() {
                    if state.broken {
                        eprintln!("Event log recovered → {}", self.path.display());
                    }
                    state.broken = false;
                    state.fh = Some(file);
                } else {
                    state.broken = true;
                    eprintln!(
                        "Event log reopen failed for {}: retry write failed",
                        self.path.display()
                    );
                }
            }
            Err(err) => {
                state.broken = true;
                eprintln!("Event log reopen failed for {}: {err}", self.path.display());
            }
        }
    }

    /// Flush the handle, ignoring errors.
    pub fn flush(&self) {
        let mut state = lock_state(&self.state);
        if let Some(file) = state.fh.as_mut() {
            let _ = file.flush();
        }
    }

    /// Close the handle. Later writes are dropped.
    pub fn close(&self) {
        let mut state = lock_state(&self.state);
        state.fh = None;
    }
}

fn lock_state(state: &Mutex<LogState>) -> std::sync::MutexGuard<'_, LogState> {
    match state.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

fn open_append(path: &Path) -> io::Result<File> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    OpenOptions::new().create(true).append(true).open(path)
}

fn write_line(file: &mut File, line: &str) -> io::Result<()> {
    file.write_all(line.as_bytes())?;
    file.write_all(b"\n")?;
    file.flush()
}
