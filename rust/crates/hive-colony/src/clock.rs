//! Clock helpers shared by the runtime.
//!
//! Trace: RT-11. Wall-clock epoch seconds come from `hive-foundation` so the
//! `HIVE_FAKE_NOW` injection seam is shared process-wide.

pub use hive_foundation::clock::epoch_seconds;
