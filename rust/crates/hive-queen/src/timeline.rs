//! Live timeline wiring for the queen.
//!
//! Trace: RT-10. Parity: `framework/agents/queen/timeline.py` (the trigger and
//! extraction itself lives in `hive-memory::timeline`, DATA-08); this module
//! wires that state machine to a queen session, including the
//! `HIVE_MEMORY_TIMELINE` enable check and the live-turn policy.
//! Reference: `go_hive/go-hive/internal/queen` (`timeline_wiring.go`).

use std::path::Path;
use std::time::Instant;

use hive_memory::{
    BackfillOptions, SessionText, TimelineCompleter, TimelineTrigger, memory_timeline_enabled,
    timeline_pending, update_session_timeline,
};

pub use hive_memory::timeline::{live_batch_messages, live_cooldown};
pub use hive_memory::{
    TimelineItem, backfill_timelines, cache_key, extract, mark_extracted, session_started_at,
    should_extract_live, user_messages,
};

use crate::QueenResult;

/// The queen's live timeline state.
#[derive(Clone, Debug)]
pub struct QueenTimeline {
    enabled: bool,
    trigger: TimelineTrigger,
}

impl Default for QueenTimeline {
    fn default() -> Self {
        Self {
            enabled: true,
            trigger: TimelineTrigger::default(),
        }
    }
}

impl QueenTimeline {
    /// Wire the default trigger (env-configurable batch/cooldown), enabled.
    pub fn from_env() -> Self {
        Self::default()
    }

    /// Wire an explicit trigger (tests, configuration overrides).
    pub fn new(min_batch_messages: usize, cooldown: std::time::Duration) -> Self {
        Self {
            enabled: true,
            trigger: TimelineTrigger::new(min_batch_messages, cooldown),
        }
    }

    /// A timeline that never extracts (`HIVE_MEMORY_TIMELINE` off).
    pub fn disabled() -> Self {
        Self {
            enabled: false,
            trigger: TimelineTrigger::default(),
        }
    }

    /// Build from the `HIVE_HOME` configuration check.
    pub fn from_home(home: &hive_home::Home) -> Self {
        if memory_timeline_enabled(home) {
            Self::from_env()
        } else {
            Self::disabled()
        }
    }

    pub fn enabled(&self) -> bool {
        self.enabled
    }

    /// Decide for one completed queen turn whether a live extraction runs.
    ///
    /// Parity: `timeline.py::subscribe_timeline_triggers::on_turn_complete`:
    /// queen turns only, never on a tool-use stop, once enough messages piled
    /// up or the cooldown elapsed.
    pub fn on_turn_complete(
        &mut self,
        stream_id: &str,
        stop_reason: &str,
        pending_messages: usize,
        now: Instant,
    ) -> bool {
        if !self.enabled {
            return false;
        }
        self.trigger
            .on_turn_complete(stream_id, stop_reason, pending_messages, now)
    }

    /// Extract the session's new user messages and append timeline items.
    pub fn update(
        &self,
        completer: &dyn TimelineCompleter,
        session_dir: &Path,
    ) -> QueenResult<usize> {
        if !self.enabled {
            return Ok(0);
        }
        Ok(update_session_timeline(completer, session_dir)?)
    }

    /// Backfill recent earlier sessions of the same queen.
    pub fn backfill(
        &self,
        completer: &dyn TimelineCompleter,
        sessions_dir: &Path,
        options: &BackfillOptions,
    ) -> QueenResult<usize> {
        if !self.enabled {
            return Ok(0);
        }
        Ok(backfill_timelines(completer, sessions_dir, options)?)
    }
}

/// The pending `(messages, total user turns)` cursor for one session.
pub fn pending(session_dir: &Path) -> (Option<SessionText>, usize) {
    timeline_pending(session_dir)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::time::{Duration, Instant};

    use hive_memory::MemoryResult;

    use super::*;

    struct FakeCompleter {
        reply: String,
    }

    impl TimelineCompleter for FakeCompleter {
        fn complete(&self, _prompt: &str, _system: &str) -> MemoryResult<String> {
            Ok(self.reply.clone())
        }

        fn model_name(&self) -> &str {
            "fake-model"
        }
    }

    fn session_dir(root: &Path) -> PathBuf {
        let dir = root.join("session_20240101_120000_abcdef12");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("events.jsonl"),
            concat!(
                "{\"type\":\"client_input_received\",\"data\":{\"content\":\"I bought a bike\"}}\n",
                "{\"type\":\"client_input_received\",\"data\":{\"content\":\"   \"}}\n",
                "{\"type\":\"agent_output\",\"data\":{\"content\":\"nice\"}}\n",
            ),
        )
        .unwrap();
        dir
    }

    const REPLY: &str = r#"{"items":[{"session":"S1","turn":1,"kind":"event","text":"The user bought a bike","start":"2024-01-01","end":"2024-01-01","aliases":["bike"]}]}"#;

    #[test]
    fn live_policy_matches_upstream() {
        let mut timeline = QueenTimeline::new(3, Duration::from_secs(300));
        let now = Instant::now();
        assert!(!timeline.on_turn_complete("queen", "tool_use", 10, now));
        assert!(!timeline.on_turn_complete("worker", "end_turn", 10, now));
        // First completed turn: `last_run` starts at the epoch, so the
        // cooldown is already elapsed upstream and it fires even for 2.
        assert!(timeline.on_turn_complete("queen", "end_turn", 2, now));
        // Immediately after a run: fewer messages and inside cooldown do not fire.
        assert!(!timeline.on_turn_complete("queen", "end_turn", 1, now + Duration::from_secs(1)));
        // Cooldown elapsed fires.
        assert!(timeline.on_turn_complete("queen", "end_turn", 1, now + Duration::from_secs(301)));
    }

    #[test]
    fn disabled_timeline_never_extracts() {
        let mut timeline = QueenTimeline::disabled();
        assert!(!timeline.on_turn_complete("queen", "end_turn", 99, Instant::now()));
        let dir = tempfile::tempdir().unwrap();
        let session = session_dir(dir.path());
        let completer = FakeCompleter {
            reply: REPLY.into(),
        };
        assert_eq!(timeline.update(&completer, &session).unwrap(), 0);
        assert!(!session.join("timeline.jsonl").exists());
    }

    #[test]
    fn update_extracts_new_user_messages() {
        let dir = tempfile::tempdir().unwrap();
        let session = session_dir(dir.path());
        let timeline = QueenTimeline::new(1, Duration::from_secs(0));
        let completer = FakeCompleter {
            reply: REPLY.into(),
        };
        let written = timeline.update(&completer, &session).unwrap();
        assert_eq!(written, 1);
        let timeline_text = std::fs::read_to_string(session.join("timeline.jsonl")).unwrap();
        assert!(timeline_text.contains("The user bought a bike"));
        let meta: serde_json::Value =
            serde_json::from_slice(&std::fs::read(session.join("timeline_meta.json")).unwrap())
                .unwrap();
        assert_eq!(meta["user_turns"], 1);
        assert_eq!(meta["model"], "fake-model");

        // A second run has nothing new.
        assert_eq!(timeline.update(&completer, &session).unwrap(), 0);
    }

    #[test]
    fn backfill_updates_older_sessions() {
        let dir = tempfile::tempdir().unwrap();
        let sessions = dir.path();
        let _ = session_dir(sessions);
        let other = sessions.join("session_20240102_090000_12345678");
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(
            other.join("events.jsonl"),
            "{\"type\":\"client_input_received\",\"data\":{\"content\":\"second\"}}\n",
        )
        .unwrap();
        let timeline = QueenTimeline::new(1, Duration::from_secs(0));
        let completer = FakeCompleter {
            reply: REPLY.into(),
        };
        let options = BackfillOptions {
            limit: None,
            exclude: std::collections::HashSet::new(),
            cache_dir: None,
            concurrency: 1,
        };
        let updated = timeline.backfill(&completer, sessions, &options).unwrap();
        assert_eq!(updated, 2);
    }

    #[test]
    fn pending_counts_user_messages() {
        let dir = tempfile::tempdir().unwrap();
        let session = session_dir(dir.path());
        let (pending, total) = pending(&session);
        assert_eq!(total, 1);
        assert_eq!(pending.unwrap().messages.len(), 1);
    }

    #[test]
    fn from_home_honors_config_switch() {
        let dir = tempfile::tempdir().unwrap();
        let home = hive_home::Home::new(dir.path().join("home"));
        std::fs::create_dir_all(&home.root).unwrap();
        std::fs::write(home.configuration_file(), r#"{"memory_timeline": true}"#).unwrap();
        assert!(QueenTimeline::from_home(&home).enabled());
        std::fs::write(home.configuration_file(), r#"{"memory_timeline": false}"#).unwrap();
        assert!(!QueenTimeline::from_home(&home).enabled());
    }

    #[test]
    fn cache_key_is_content_addressed() {
        let session = SessionText {
            session_id: "s".into(),
            started_at: chrono::NaiveDate::from_ymd_opt(2024, 1, 1)
                .unwrap()
                .and_hms_opt(12, 0, 0)
                .unwrap(),
            messages: vec![(1, "hello".into())],
        };
        let first = cache_key(&session, "m");
        assert_eq!(first, cache_key(&session, "m"));
        assert_ne!(first, cache_key(&session, "other"));
        assert_eq!(first.len(), 32);
    }
}
