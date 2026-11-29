//! `build_trigger_view` — the authoritative UI projection of triggers.
//!
//! Trace: DATA-13. Parity: `framework/host/triggers.py::build_trigger_view`;
//! tests in `core/tests/test_sse_trigger_rehydration.py`; reference
//! `go_hive/go-hive/internal/triggers/triggers.go`.
//!
//! Combines durable definitions with live runtime state (active ids, next
//! fire countdown, fire stats). Pure: the caller supplies the clocks.

use std::collections::{HashMap, HashSet};

use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::store::TriggerDefinition;

/// Per-trigger fire statistics (`trigger_fire_stats` values).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TriggerFireStat {
    pub fire_count: i64,
    /// Wall-clock milliseconds since the Unix epoch.
    pub last_fired_at: Option<i64>,
}

/// The live session state the projection reads.
pub trait TriggerViewSession {
    fn available_triggers(&self) -> &[TriggerDefinition];
    fn active_trigger_ids(&self) -> &HashSet<String>;
    /// Monotonic next-fire deadlines, in seconds (Python `time.monotonic`).
    fn trigger_next_fire(&self) -> &HashMap<String, f64>;
    fn trigger_fire_stats(&self) -> &HashMap<String, TriggerFireStat>;
    /// Current monotonic clock reading, in seconds.
    fn now_monotonic(&self) -> f64;
    /// Current wall clock reading, in seconds since the Unix epoch.
    fn now_wall(&self) -> f64;
}

/// One trigger card, as returned by the REST endpoint and SSE rehydration.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct TriggerView {
    pub trigger_id: String,
    pub trigger_type: String,
    pub trigger_config: Map<String, Value>,
    pub name: String,
    pub task: String,
    pub enabled: bool,
    pub last_fired_at: Option<String>,
    pub next_due_at: Option<String>,
}

/// Project a session's triggers into a UI-ready list.
pub fn build_trigger_view(session: &dyn TriggerViewSession) -> Vec<TriggerView> {
    let available = session.available_triggers();
    if available.is_empty() {
        return Vec::new();
    }
    let active = session.active_trigger_ids();
    let fire_times = session.trigger_next_fire();
    let fire_stats = session.trigger_fire_stats();
    let now_mono = session.now_monotonic();
    let now_wall = session.now_wall();

    let mut out = Vec::with_capacity(available.len());
    for tdef in available {
        let mut config = tdef.trigger_config.clone();
        if let Some(mono) = fire_times.get(&tdef.id) {
            let remaining = (mono - now_mono).max(0.0);
            config.insert("next_fire_in".into(), json!(remaining));
            config.insert(
                "next_fire_at".into(),
                json!(((now_wall + remaining) * 1000.0) as i64),
            );
        }
        if let Some(stats) = fire_stats.get(&tdef.id) {
            config.insert("fire_count".into(), json!(stats.fire_count));
            if let Some(last) = stats.last_fired_at {
                config.insert("last_fired_at".into(), json!(last));
            }
        }
        let name = if tdef.description.is_empty() {
            tdef.id.clone()
        } else {
            tdef.description.clone()
        };
        out.push(TriggerView {
            trigger_id: tdef.id.clone(),
            trigger_type: tdef.trigger_type.clone(),
            trigger_config: config,
            name,
            task: tdef.task.clone(),
            enabled: active.contains(&tdef.id),
            last_fired_at: tdef.last_fired_at.clone(),
            next_due_at: tdef.next_due_at.clone(),
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FakeSession {
        available: Vec<TriggerDefinition>,
        active: HashSet<String>,
        next_fire: HashMap<String, f64>,
        fire_stats: HashMap<String, TriggerFireStat>,
        mono: f64,
        wall: f64,
    }

    impl TriggerViewSession for FakeSession {
        fn available_triggers(&self) -> &[TriggerDefinition] {
            &self.available
        }
        fn active_trigger_ids(&self) -> &HashSet<String> {
            &self.active
        }
        fn trigger_next_fire(&self) -> &HashMap<String, f64> {
            &self.next_fire
        }
        fn trigger_fire_stats(&self) -> &HashMap<String, TriggerFireStat> {
            &self.fire_stats
        }
        fn now_monotonic(&self) -> f64 {
            self.mono
        }
        fn now_wall(&self) -> f64 {
            self.wall
        }
    }

    fn v1() -> TriggerDefinition {
        TriggerDefinition {
            id: "t1".into(),
            trigger_type: "timer".into(),
            trigger_config: json!({"interval_minutes": 60}).as_object().unwrap().clone(),
            task: "do it".into(),
            last_fired_at: Some("2026-05-21T09:00:00+00:00".into()),
            ..TriggerDefinition::default()
        }
    }

    fn v2() -> TriggerDefinition {
        TriggerDefinition {
            id: "t2".into(),
            trigger_type: "webhook".into(),
            description: "Hooks".into(),
            ..TriggerDefinition::default()
        }
    }

    fn session() -> FakeSession {
        FakeSession {
            available: vec![v1(), v2()],
            active: HashSet::from(["t1".to_string()]),
            next_fire: HashMap::from([("t1".to_string(), 1050.0)]),
            fire_stats: HashMap::from([(
                "t1".to_string(),
                TriggerFireStat {
                    fire_count: 4,
                    last_fired_at: Some(1_700_000_000_000),
                },
            )]),
            mono: 1000.0,
            wall: 1_700_000_000.0,
        }
    }

    #[test]
    fn projects_every_trigger_with_enabled_status() {
        let view = build_trigger_view(&session());
        assert_eq!(view.len(), 2);
        let first = &view[0];
        assert_eq!(first.trigger_id, "t1");
        assert!(first.enabled);
        assert_eq!(first.name, "t1");
        assert_eq!(first.task, "do it");
        assert_eq!(first.trigger_config["next_fire_in"], json!(50.0));
        assert_eq!(
            first.trigger_config["next_fire_at"],
            json!(1_700_000_050_000i64)
        );
        assert_eq!(first.trigger_config["fire_count"], json!(4));
        assert_eq!(
            first.trigger_config["last_fired_at"],
            json!(1_700_000_000_000i64)
        );
        let second = &view[1];
        assert_eq!(second.name, "Hooks");
        assert!(!second.enabled);
        assert!(!second.trigger_config.contains_key("next_fire_in"));
    }

    #[test]
    fn empty_session_yields_empty_view() {
        let session = FakeSession {
            available: Vec::new(),
            active: HashSet::new(),
            next_fire: HashMap::new(),
            fire_stats: HashMap::new(),
            mono: 0.0,
            wall: 0.0,
        };
        assert!(build_trigger_view(&session).is_empty());
    }

    #[test]
    fn countdown_is_clamped_at_zero() {
        let mut s = session();
        s.next_fire.insert("t1".into(), 900.0);
        let view = build_trigger_view(&s);
        assert_eq!(view[0].trigger_config["next_fire_in"], json!(0.0));
        assert_eq!(
            view[0].trigger_config["next_fire_at"],
            json!(1_700_000_000_000i64)
        );
    }

    #[test]
    fn stats_without_last_fired_at_omit_the_key() {
        let mut s = session();
        s.fire_stats.insert(
            "t1".into(),
            TriggerFireStat {
                fire_count: 2,
                last_fired_at: None,
            },
        );
        let view = build_trigger_view(&s);
        assert_eq!(view[0].trigger_config["fire_count"], json!(2));
        assert!(!view[0].trigger_config.contains_key("last_fired_at"));
    }
}
