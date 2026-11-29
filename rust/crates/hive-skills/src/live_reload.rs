//! Reload running skill catalogs after a skill changes on disk
//! (upstream `live_reload.py`).
//!
//! Trace: DATA-07. Nothing watches skill folders at the HTTP layer, so
//! whatever changes one (the Skills page, a queen's `write_skill`, an approved
//! install) reloads the live catalogs itself. A per-runtime failure is logged
//! and never stops the other reloads.

use std::collections::BTreeMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Mutex, PoisonError};

use serde::Serialize;
use serde_json::{Map, Value};

/// A runtime whose skill catalog can be reloaded.
pub trait SkillReloader: Send + Sync {
    fn reload_skills(&self) -> Result<Map<String, Value>, String>;

    /// Identity reported in reload logs/reports.
    fn reload_target(&self) -> Option<String> {
        None
    }
}

/// A bare skills manager as owned by a queen session.
pub trait ReloadableSkillsManager: Send + Sync {
    fn reload(&self) -> Result<(), String>;
    fn skills_catalog_prompt(&self) -> String;
    fn mutation_lock(&self) -> &Mutex<()>;
}

/// A live queen session.
pub trait LiveQueenSession: Send + Sync {
    fn phase_skills_manager(&self) -> Option<Arc<dyn ReloadableSkillsManager>>;
}

/// The session registry a reload fans out through.
pub trait LiveSessionManager: Send + Sync {
    fn iter_colony_runtimes(&self, queen_id: Option<&str>) -> Vec<Arc<dyn SkillReloader>>;
    fn iter_queen_sessions(&self, queen_id: Option<&str>) -> Vec<Arc<dyn LiveQueenSession>>;
    fn list_sessions(&self) -> Vec<Arc<dyn LiveQueenSession>>;
}

/// Gives a session's bare manager the `reload_skills()` a colony runtime has.
pub struct ManagerReloadAdapter {
    mgr: Arc<dyn ReloadableSkillsManager>,
}

impl ManagerReloadAdapter {
    pub fn new(mgr: Arc<dyn ReloadableSkillsManager>) -> Self {
        Self { mgr }
    }

    pub fn skills_manager(&self) -> &Arc<dyn ReloadableSkillsManager> {
        &self.mgr
    }
}

impl SkillReloader for ManagerReloadAdapter {
    fn reload_skills(&self) -> Result<Map<String, Value>, String> {
        {
            let _guard = self
                .mgr
                .mutation_lock()
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            self.mgr.reload()?;
        }
        let mut stats = Map::new();
        stats.insert(
            "catalog_chars".to_string(),
            Value::from(self.mgr.skills_catalog_prompt().chars().count()),
        );
        Ok(stats)
    }

    fn reload_target(&self) -> Option<String> {
        None
    }
}

/// One runtime's outcome in a reload fan-out.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct ReloadTarget {
    pub target: String,
    #[serde(skip_serializing_if = "Map::is_empty")]
    pub stats: Map<String, Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Outcome of one live-catalog fan-out.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReloadReport {
    pub runtimes: usize,
    pub reloaded: usize,
    pub failed: usize,
    pub errors: Vec<String>,
    pub targets: Vec<ReloadTarget>,
}

impl ReloadReport {
    /// Render the report for an HTTP response (empty arrays stay arrays).
    pub fn dict(&self) -> Value {
        serde_json::json!({
            "runtimes": self.runtimes,
            "reloaded": self.reloaded,
            "failed": self.failed,
            "errors": self.errors,
            "targets": self.targets,
        })
    }
}

/// Running colonies and queen sessions a skill change reaches.
pub fn live_skill_runtimes(
    session_manager: Option<&dyn LiveSessionManager>,
    queen_id: Option<&str>,
) -> Vec<Arc<dyn SkillReloader>> {
    let Some(session_manager) = session_manager else {
        return Vec::new();
    };
    let mut runtimes: Vec<Arc<dyn SkillReloader>> = session_manager.iter_colony_runtimes(queen_id);
    let sessions = match queen_id {
        Some(queen_id) => session_manager.iter_queen_sessions(Some(queen_id)),
        None => session_manager.list_sessions(),
    };
    for session in sessions {
        if let Some(manager) = session.phase_skills_manager() {
            runtimes.push(Arc::new(ManagerReloadAdapter::new(manager)));
        }
    }
    runtimes
}

/// Reload every runtime, recording each outcome.
pub fn reload_runtimes_report(runtimes: Vec<Arc<dyn SkillReloader>>) -> ReloadReport {
    let mut report = ReloadReport {
        runtimes: runtimes.len(),
        ..ReloadReport::default()
    };
    for runtime in runtimes {
        let target = reload_target_name(&*runtime);
        let outcome = catch_unwind(AssertUnwindSafe(|| runtime.reload_skills()));
        let entry = match outcome {
            Ok(Ok(stats)) => ReloadTarget {
                target,
                stats,
                error: None,
            },
            Ok(Err(error)) => ReloadTarget {
                target,
                stats: Map::new(),
                error: Some(error),
            },
            Err(panic) => ReloadTarget {
                target,
                stats: Map::new(),
                error: Some(format!("panic: {}", panic_message(&*panic))),
            },
        };
        if let Some(error) = &entry.error {
            report.failed += 1;
            report.errors.push(format!("{}: {error}", entry.target));
        } else {
            report.reloaded += 1;
        }
        report.targets.push(entry);
    }
    report
}

/// Reload every runtime and drop the report.
pub fn reload_runtimes(runtimes: Vec<Arc<dyn SkillReloader>>) {
    let _ = reload_runtimes_report(runtimes);
}

/// Collect live runtimes and reload them, returning the report.
pub fn reload_live_skills_report(
    session_manager: Option<&dyn LiveSessionManager>,
    queen_id: Option<&str>,
) -> ReloadReport {
    reload_runtimes_report(live_skill_runtimes(session_manager, queen_id))
}

/// Collect live runtimes and reload them (upstream returns `None`).
pub fn reload_live_skills(
    session_manager: Option<&dyn LiveSessionManager>,
    queen_id: Option<&str>,
) {
    let _ = reload_live_skills_report(session_manager, queen_id);
}

fn reload_target_name(runtime: &dyn SkillReloader) -> String {
    runtime
        .reload_target()
        .map(|name| name.trim().to_string())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "runtime".to_string())
}

fn panic_message(panic: &(dyn std::any::Any + Send)) -> String {
    if let Some(message) = panic.downcast_ref::<&str>() {
        (*message).to_string()
    } else if let Some(message) = panic.downcast_ref::<String>() {
        message.clone()
    } else {
        "panic".to_string()
    }
}

/// Convenience map type for fake reloaders in hosts and tests.
pub type ReloadStats = BTreeMap<String, Value>;

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct CountingManager {
        lock: Mutex<()>,
        reloads: AtomicUsize,
        prompt: String,
    }

    impl CountingManager {
        fn new(prompt: &str) -> Arc<Self> {
            Arc::new(Self {
                lock: Mutex::new(()),
                reloads: AtomicUsize::new(0),
                prompt: prompt.to_string(),
            })
        }
    }

    impl ReloadableSkillsManager for CountingManager {
        fn reload(&self) -> Result<(), String> {
            self.reloads.fetch_add(1, Ordering::Relaxed);
            Ok(())
        }
        fn skills_catalog_prompt(&self) -> String {
            self.prompt.clone()
        }
        fn mutation_lock(&self) -> &Mutex<()> {
            &self.lock
        }
    }

    struct CountingColony {
        queen_id: String,
        reloads: AtomicUsize,
    }

    impl CountingColony {
        fn new(queen_id: &str) -> Arc<Self> {
            Arc::new(Self {
                queen_id: queen_id.to_string(),
                reloads: AtomicUsize::new(0),
            })
        }
    }

    impl SkillReloader for CountingColony {
        fn reload_skills(&self) -> Result<Map<String, Value>, String> {
            self.reloads.fetch_add(1, Ordering::Relaxed);
            Ok(Map::new())
        }
    }

    struct FakeSession {
        queen_name: String,
        manager: Option<Arc<CountingManager>>,
    }

    impl LiveQueenSession for FakeSession {
        fn phase_skills_manager(&self) -> Option<Arc<dyn ReloadableSkillsManager>> {
            self.manager
                .as_ref()
                .map(|manager| Arc::clone(manager) as Arc<dyn ReloadableSkillsManager>)
        }
    }

    struct FakeSessionManager {
        sessions: Vec<Arc<FakeSession>>,
        colonies: Vec<Arc<CountingColony>>,
    }

    impl LiveSessionManager for FakeSessionManager {
        fn iter_colony_runtimes(&self, queen_id: Option<&str>) -> Vec<Arc<dyn SkillReloader>> {
            self.colonies
                .iter()
                .filter(|colony| queen_id.is_none_or(|id| colony.queen_id == id))
                .map(|colony| Arc::clone(colony) as Arc<dyn SkillReloader>)
                .collect()
        }
        fn iter_queen_sessions(&self, queen_id: Option<&str>) -> Vec<Arc<dyn LiveQueenSession>> {
            self.sessions
                .iter()
                .filter(|session| queen_id.is_none_or(|id| session.queen_name == id))
                .map(|session| Arc::clone(session) as Arc<dyn LiveQueenSession>)
                .collect()
        }
        fn list_sessions(&self) -> Vec<Arc<dyn LiveQueenSession>> {
            self.sessions
                .iter()
                .map(|session| Arc::clone(session) as Arc<dyn LiveQueenSession>)
                .collect()
        }
    }

    fn session(queen: &str) -> (Arc<FakeSession>, Arc<CountingManager>, Arc<CountingColony>) {
        let manager = CountingManager::new("abc");
        let colony = CountingColony::new(queen);
        (
            Arc::new(FakeSession {
                queen_name: queen.to_string(),
                manager: Some(Arc::clone(&manager)),
            }),
            manager,
            colony,
        )
    }

    // Parity: tests/test_skill_live_reload.py::test_a_queens_skill_reloads_only_her_sessions_and_colonies
    #[test]
    fn queen_skill_reloads_only_her_runtimes() {
        let (ava, ava_mgr, ava_colony) = session("queen_ava");
        let (ivy, ivy_mgr, ivy_colony) = session("queen_ivy");
        let manager = FakeSessionManager {
            sessions: vec![ava, ivy],
            colonies: vec![ava_colony.clone(), ivy_colony.clone()],
        };
        reload_live_skills(Some(&manager), Some("queen_ava"));
        assert_eq!(ava_mgr.reloads.load(Ordering::Relaxed), 1);
        assert_eq!(ava_colony.reloads.load(Ordering::Relaxed), 1);
        assert_eq!(ivy_mgr.reloads.load(Ordering::Relaxed), 0);
        assert_eq!(ivy_colony.reloads.load(Ordering::Relaxed), 0);
    }

    // Parity: tests/test_skill_live_reload.py::test_a_shared_skill_reloads_everyone
    #[test]
    fn shared_skill_reloads_everyone() {
        let (ava, ava_mgr, ava_colony) = session("queen_ava");
        let (ivy, ivy_mgr, ivy_colony) = session("queen_ivy");
        let manager = FakeSessionManager {
            sessions: vec![ava, ivy],
            colonies: vec![ava_colony.clone(), ivy_colony.clone()],
        };
        reload_live_skills(Some(&manager), None);
        for (mgr, colony) in [(&ava_mgr, &ava_colony), (&ivy_mgr, &ivy_colony)] {
            assert_eq!(mgr.reloads.load(Ordering::Relaxed), 1);
            assert_eq!(colony.reloads.load(Ordering::Relaxed), 1);
        }
    }

    struct BrokenReloader;

    impl SkillReloader for BrokenReloader {
        fn reload_skills(&self) -> Result<Map<String, Value>, String> {
            Err("disk gone".to_string())
        }
    }

    struct PanickingReloader;

    impl SkillReloader for PanickingReloader {
        fn reload_skills(&self) -> Result<Map<String, Value>, String> {
            panic!("boom");
        }
    }

    struct NamedReloader(&'static str);

    impl SkillReloader for NamedReloader {
        fn reload_skills(&self) -> Result<Map<String, Value>, String> {
            Ok(Map::new())
        }
        fn reload_target(&self) -> Option<String> {
            Some(self.0.to_string())
        }
    }

    // Parity: tests/test_skill_live_reload.py::test_one_failing_reload_does_not_stop_the_others
    #[test]
    fn failing_reload_does_not_stop_others() {
        let colony = CountingColony::new("queen_ava");
        reload_runtimes(vec![Arc::new(BrokenReloader), colony.clone()]);
        assert_eq!(colony.reloads.load(Ordering::Relaxed), 1);
    }

    // Parity-exempt: the adapter reports catalog_chars.
    #[test]
    fn manager_adapter_reports_catalog_chars() {
        let manager = CountingManager::new("abc");
        let adapter = ManagerReloadAdapter::new(manager.clone());
        let result = adapter.reload_skills().unwrap();
        assert_eq!(result["catalog_chars"], 3);
        assert_eq!(manager.reloads.load(Ordering::Relaxed), 1);
    }

    // Parity-exempt: nil session-manager tolerance.
    #[test]
    fn nil_session_manager_has_no_runtimes() {
        assert!(live_skill_runtimes(None, None).is_empty());
    }

    // Parity-exempt: sessions without a skills manager are skipped.
    #[test]
    fn sessions_without_manager_are_skipped() {
        let manager = FakeSessionManager {
            sessions: vec![Arc::new(FakeSession {
                queen_name: "q".to_string(),
                manager: None,
            })],
            colonies: Vec::new(),
        };
        assert!(live_skill_runtimes(Some(&manager), None).is_empty());
    }

    // Parity-exempt: the report counts reloaded/failed.
    #[test]
    fn reload_report_counts() {
        let good = CountingColony::new("queen_ava");
        let report = reload_runtimes_report(vec![Arc::new(BrokenReloader), good.clone()]);
        assert_eq!(report.runtimes, 2);
        assert_eq!(report.reloaded, 1);
        assert_eq!(report.failed, 1);
        assert_eq!(good.reloads.load(Ordering::Relaxed), 1);
        assert!(report.errors[0].contains("disk gone"));
    }

    // Parity-exempt: a panicking runtime is isolated.
    #[test]
    fn report_recovers_panicking_runtime() {
        let good = CountingColony::new("queen_ava");
        let report = reload_runtimes_report(vec![Arc::new(PanickingReloader), good.clone()]);
        assert_eq!(report.reloaded, 1);
        assert_eq!(report.failed, 1);
        assert_eq!(good.reloads.load(Ordering::Relaxed), 1);
        assert!(report.errors[0].contains("boom"));
    }

    // Parity-exempt: the report names targets.
    #[test]
    fn report_names_targets() {
        let report = reload_runtimes_report(vec![Arc::new(NamedReloader("session:sess_ops"))]);
        assert_eq!(report.targets[0].target, "session:sess_ops");
    }

    // Parity-exempt: empty collections stay arrays in the dict shape.
    #[test]
    fn report_dict_keeps_empty_collections() {
        let dict = ReloadReport::default().dict();
        assert_eq!(dict["errors"], serde_json::json!([]));
        assert_eq!(dict["targets"], serde_json::json!([]));
        assert_eq!(dict["runtimes"], 0);
        assert_eq!(dict["reloaded"], 0);
        assert_eq!(dict["failed"], 0);
    }
}
