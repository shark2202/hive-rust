//! Browser tab-group reaping on worker/colony shutdown.
//!
//! Trace: RT-11. Parity: `framework/host/colony_runtime.py`
//! (`_reap_worker_browsers`, `_BROWSER_REAP_TIMEOUT_S`) and
//! `framework/host/worker.py` (`_schedule_browser_reap`); reference
//! `go_hive/go-hive/internal/colony/reap.go`.
//!
//! The bridge that actually closes a Chrome profile context is injected as a
//! [`BrowserCloser`]. Every close is bounded: one unresponsive bridge must not
//! hang a stop sweep — an unreaped tab group is the lesser failure.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use futures::future::join_all;

use crate::config::BROWSER_REAP_TIMEOUT_SEC;

/// Close reason used by the colony-wide sweep.
pub const COLONY_SHUTDOWN_REASON: &str = "colony_shutdown";
/// Close reason used by a per-worker stop.
pub const WORKER_SHUTDOWN_REASON: &str = "worker_shutdown";

/// The injected bridge closer.
#[async_trait]
pub trait BrowserCloser: Send + Sync {
    async fn close(&self, profile: &str, reason: &str, browser_profile: &str)
    -> Result<(), String>;
}

/// Resolves a worker id to its bound Chrome profile label.
pub type ProfileResolver = Arc<dyn Fn(&str) -> String + Send + Sync>;

/// Bounded, best-effort browser reaper.
#[derive(Clone)]
pub struct BrowserReaper {
    closer: Option<Arc<dyn BrowserCloser>>,
    timeout: Duration,
    profile: Option<ProfileResolver>,
}

impl Default for BrowserReaper {
    fn default() -> Self {
        Self {
            closer: None,
            timeout: Duration::from_secs_f64(BROWSER_REAP_TIMEOUT_SEC),
            profile: None,
        }
    }
}

impl BrowserReaper {
    /// A no-op reaper (browser tools not loaded in this build).
    pub fn disabled() -> Self {
        Self::default()
    }

    pub fn new(closer: Arc<dyn BrowserCloser>) -> Self {
        Self {
            closer: Some(closer),
            ..Self::default()
        }
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub fn with_profile_resolver(mut self, resolver: ProfileResolver) -> Self {
        self.profile = Some(resolver);
        self
    }

    /// Close each worker's tab group concurrently, bounded per worker.
    ///
    /// Errors and timeouts are swallowed; one failure cannot stop the rest.
    pub async fn reap(&self, worker_ids: &[String]) {
        let Some(closer) = &self.closer else {
            return;
        };
        let futures = worker_ids.iter().map(|worker_id| {
            let browser_profile = self
                .profile
                .as_ref()
                .map(|resolver| resolver(worker_id))
                .unwrap_or_else(|| "default".to_string());
            let browser_profile = if browser_profile.is_empty() {
                "default".to_string()
            } else {
                browser_profile
            };
            let profile = worker_id.clone();
            let closer = Arc::clone(closer);
            async move {
                let _ = tokio::time::timeout(
                    self.timeout,
                    closer.close(&profile, COLONY_SHUTDOWN_REASON, &browser_profile),
                )
                .await;
            }
        });
        join_all(futures).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use std::time::Instant;

    #[derive(Default)]
    struct RecordingCloser {
        calls: Mutex<Vec<(String, String, String)>>,
    }

    #[async_trait]
    impl BrowserCloser for RecordingCloser {
        async fn close(
            &self,
            profile: &str,
            reason: &str,
            browser_profile: &str,
        ) -> Result<(), String> {
            self.calls
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .push((
                    profile.to_string(),
                    reason.to_string(),
                    browser_profile.to_string(),
                ));
            Ok(())
        }
    }

    struct HangingCloser;

    #[async_trait]
    impl BrowserCloser for HangingCloser {
        async fn close(&self, _: &str, _: &str, _: &str) -> Result<(), String> {
            std::future::pending::<()>().await;
            Ok(())
        }
    }

    struct FailingCloser;

    #[async_trait]
    impl BrowserCloser for FailingCloser {
        async fn close(&self, profile: &str, _: &str, _: &str) -> Result<(), String> {
            if profile == "w1" {
                Err("bridge exploded".to_string())
            } else {
                Ok(())
            }
        }
    }

    fn ids(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| value.to_string()).collect()
    }

    // Parity: test_reap_gives_up_on_a_bridge_that_never_answers
    #[tokio::test]
    async fn reap_is_bounded_when_bridge_never_answers() {
        let reaper =
            BrowserReaper::new(Arc::new(HangingCloser)).with_timeout(Duration::from_millis(20));
        let start = Instant::now();
        reaper.reap(&ids(&["w1", "w2", "w3"])).await;
        assert!(start.elapsed() < Duration::from_secs(5));
    }

    // Parity-exempt: no workers and no closer are no-ops.
    #[tokio::test]
    async fn reap_noops_without_workers_or_bridge() {
        let closer = Arc::new(RecordingCloser::default());
        let reaper = BrowserReaper::new(closer.clone());
        reaper.reap(&[]).await;
        assert!(
            closer
                .calls
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .is_empty()
        );

        let disabled = BrowserReaper::disabled();
        disabled.reap(&ids(&["w1"])).await;
    }

    // Parity-exempt: one failing close must not stop the others.
    #[tokio::test]
    async fn reap_swallows_close_errors() {
        let reaper =
            BrowserReaper::new(Arc::new(FailingCloser)).with_timeout(Duration::from_secs(1));
        reaper.reap(&ids(&["w1", "w2", "w3"])).await;
    }

    // Parity-exempt: a worker's own profile is passed through; unknown and
    // empty resolve to "default".
    #[tokio::test]
    async fn reap_resolves_worker_profiles() {
        let closer = Arc::new(RecordingCloser::default());
        let reaper = BrowserReaper::new(closer.clone()).with_profile_resolver(Arc::new(
            |worker_id: &str| match worker_id {
                "w1" => "work".to_string(),
                "w2" => String::new(),
                _ => "default".to_string(),
            },
        ));
        reaper.reap(&ids(&["w1", "w2", "w3"])).await;
        let calls = closer
            .calls
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .clone();
        assert_eq!(calls.len(), 3);
        let mut seen: Vec<(String, String)> = calls
            .into_iter()
            .map(|(profile, reason, browser)| {
                assert_eq!(reason, COLONY_SHUTDOWN_REASON);
                (profile, browser)
            })
            .collect();
        seen.sort();
        assert_eq!(
            seen,
            vec![
                ("w1".to_string(), "work".to_string()),
                ("w2".to_string(), "default".to_string()),
                ("w3".to_string(), "default".to_string()),
            ]
        );
    }
}
