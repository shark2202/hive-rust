//! Runtime network-health state (degraded / healthy / reason).
//!
//! Trace: FND-13. Parity: `framework/host/runtime_health.py`;
//! reference `go_hive/go-hive/internal/runtimehealth`.

use std::sync::Mutex;

use serde::{Deserialize, Serialize};

const NETWORK_ERROR_MARKERS: &[&str] = &[
    "name resolution",
    "name or service not known",
    "cannot connect to host",
    "connection refused",
    "connection reset",
    "network is unreachable",
    "no route to host",
    "ssl handshake",
    "ssl: handshake_failure",
    "remote disconnected",
    "connect timeout",
    "connectionerror",
];

const MAX_REASON_CHARS: usize = 240;

/// The shape served under `/api/...` runtime health.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Snapshot {
    pub degraded: bool,
    pub reason: Option<String>,
    pub since_epoch: Option<f64>,
    pub last_event_epoch: Option<f64>,
}

static STATE: Mutex<Snapshot> = Mutex::new(Snapshot {
    degraded: false,
    reason: None,
    since_epoch: None,
    last_event_epoch: None,
});

fn lock() -> std::sync::MutexGuard<'static, Snapshot> {
    STATE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// `is_upstream_network_error`: case-insensitive marker search.
pub fn is_upstream_network_error(text: &str) -> bool {
    let lowered = text.to_lowercase();
    NETWORK_ERROR_MARKERS
        .iter()
        .any(|marker| lowered.contains(marker))
}

/// Mark the upstream degraded, recording the first transition time.
pub fn mark_upstream_degraded(reason: &str) {
    let now = crate::clock::epoch_seconds();
    let mut state = lock();
    if !state.degraded {
        state.since_epoch = Some(now);
    }
    state.degraded = true;
    state.reason = Some(reason.chars().take(MAX_REASON_CHARS).collect());
    state.last_event_epoch = Some(now);
}

/// Mark healthy; a no-op when already healthy.
pub fn mark_upstream_healthy() {
    let mut state = lock();
    if !state.degraded {
        return;
    }
    let now = crate::clock::epoch_seconds();
    state.degraded = false;
    state.reason = None;
    state.since_epoch = None;
    state.last_event_epoch = Some(now);
}

/// Copy of the current snapshot.
pub fn current() -> Snapshot {
    lock().clone()
}

/// Reset for tests and process restart.
pub fn reset() {
    *lock() = Snapshot::default();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_network_markers_case_insensitively() {
        assert!(is_upstream_network_error("Cannot connect to host api"));
        assert!(is_upstream_network_error("SSL: HANDSHAKE_FAILURE"));
        assert!(is_upstream_network_error("connect timeout while reading"));
        assert!(!is_upstream_network_error("HTTP 500 internal server error"));
    }

    #[test]
    fn lifecycle_records_reason_and_truncates() {
        reset();
        let long = "x".repeat(300);
        mark_upstream_degraded(&long);
        let snap = current();
        assert!(snap.degraded);
        assert_eq!(snap.reason.as_deref().map(str::len), Some(240));
        assert!(snap.since_epoch.is_some());
        mark_upstream_healthy();
        let healthy = current();
        assert!(!healthy.degraded);
        assert!(healthy.reason.is_none());
        assert!(healthy.since_epoch.is_none());
        assert!(healthy.last_event_epoch.is_some());
        reset();
    }

    #[test]
    fn healthy_when_already_healthy_keeps_last_event() {
        reset();
        mark_upstream_healthy();
        assert_eq!(current().last_event_epoch, None);
    }
}
