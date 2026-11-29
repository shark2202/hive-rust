//! Injectable clock seam for event timestamps and snapshot staleness.
//!
//! Python stamps events with `datetime.now()` (local, naive). [`SystemClock`]
//! mirrors that and truncates to microseconds; tests inject [`FixedClock`] or
//! [`ManualClock`] so staleness checks never sleep.

use std::sync::Mutex;

use chrono::{Duration, Local, NaiveDateTime};

/// Source of the current local wall-clock time.
pub trait Clock: Send + Sync {
    /// Current local (naive) instant.
    fn now(&self) -> NaiveDateTime;
}

/// Real wall clock, truncated to microsecond precision like Python's
/// `datetime.now()`.
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> NaiveDateTime {
        truncate_to_micros(Local::now().naive_local())
    }
}

fn truncate_to_micros(instant: NaiveDateTime) -> NaiveDateTime {
    let nanos = instant.and_utc().timestamp_subsec_nanos();
    instant - Duration::nanoseconds(i64::from(nanos % 1_000))
}

/// Clock frozen at a single instant.
#[derive(Clone, Debug)]
pub struct FixedClock {
    instant: NaiveDateTime,
}

impl FixedClock {
    /// Freeze at `instant`.
    pub fn new(instant: NaiveDateTime) -> Self {
        Self { instant }
    }
}

impl Clock for FixedClock {
    fn now(&self) -> NaiveDateTime {
        self.instant
    }
}

/// Clock a test can advance by hand.
#[derive(Debug)]
pub struct ManualClock {
    instant: Mutex<NaiveDateTime>,
}

impl ManualClock {
    /// Start at `instant`.
    pub fn new(instant: NaiveDateTime) -> Self {
        Self {
            instant: Mutex::new(instant),
        }
    }

    /// Move the clock forward.
    pub fn advance(&self, delta: Duration) {
        let mut guard = match self.instant.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        *guard += delta;
    }

    /// Read the current instant.
    pub fn current(&self) -> NaiveDateTime {
        match self.instant.lock() {
            Ok(guard) => *guard,
            Err(poisoned) => *poisoned.into_inner(),
        }
    }
}

impl Clock for ManualClock {
    fn now(&self) -> NaiveDateTime {
        self.current()
    }
}
