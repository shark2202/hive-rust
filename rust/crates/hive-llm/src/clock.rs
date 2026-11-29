//! Injectable time seam for the LLM core.
//!
//! Key-pool cooldowns and endpoint-list caching use a monotonic clock. Tests
//! inject a fake clock instead of sleeping, mirroring the Go reference's
//! package-level clock seams.

use std::sync::{Arc, OnceLock};
use std::time::Instant;

/// A clock returning monotonic seconds as `f64`.
pub type ClockFn = Arc<dyn Fn() -> f64 + Send + Sync>;

/// Seconds elapsed since the process first asked for a monotonic reading.
///
/// Python's `time.monotonic()`; the absolute origin is irrelevant because
/// every consumer compares differences.
pub fn monotonic_seconds() -> f64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_secs_f64()
}

/// A default clock handle.
pub fn default_clock() -> ClockFn {
    Arc::new(monotonic_seconds)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn monotonic_readings_advance_or_hold() {
        let first = monotonic_seconds();
        let second = monotonic_seconds();
        assert!(second >= first);
        assert!(first >= 0.0);
    }

    #[test]
    fn default_clock_is_usable_as_an_injected_fn() {
        let clock = default_clock();
        assert!(clock() >= 0.0);
    }
}
