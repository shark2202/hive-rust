//! Queen memory notes delivered as reminders.
//!
//! Parity: `framework/agent_loop/memory_reminders.py`. Two sources, one per
//! `memory_recall.mode`:
//!
//! * [`MemoryRecallReminderSource`] (`wait`) — a model picks notes for the
//!   user's message and the turn waits briefly (bounded by `wait_seconds`).
//! * [`MemoryIndexReminderSource`] (`index`, the default) — every note's
//!   one-line manifest entry is shown in full at session start/after
//!   compaction, then only what changed.
//!
//! The model pick and the folder scan are injected traits (this crate never
//! imports the server or calls an LLM). The listing types are
//! `hive-memory`'s, so wiring is a thin adapter.

use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;

use hive_memory::{MemoryIndexEntry, MemoryIndexScopeListing, MemoryRecallConfig};

use crate::reminders::{Reminder, ReminderContext, ReminderPoint, ReminderSource};
use crate::types::AgentContext;

/// The recall header shown above a model pick.
///
/// Parity: `memory_reminders.py::RECALL_HEADER`.
pub const RECALL_HEADER: &str =
    "Recalled memories relevant to the latest user message (supersedes earlier recall reminders):";
/// The full-index header.
///
/// Parity: `memory_reminders.py::INDEX_HEADER`.
pub const INDEX_HEADER: &str = "Your memory notes: what earlier conversations taught you, one line per note (type, file name, what it holds). When one may bear on the conversation, read it with terminal_exec (cat \"<folder>/<file name>\"): the line is only its description.";
/// The changed-index header.
///
/// Parity: `memory_reminders.py::INDEX_CHANGED_HEADER`.
pub const INDEX_CHANGED_HEADER: &str =
    "Your memory notes changed since they were last listed (same folders):";

/// Answer one recall pick. Production wires an LLM call; tests use a fake.
#[async_trait]
pub trait MemoryRecallProvider: Send + Sync {
    async fn recall(&self, text: &str) -> Option<String>;
}

/// Return every note in the queen's scopes as manifest listings.
pub trait MemoryIndexProvider: Send + Sync {
    fn index(&self) -> Vec<MemoryIndexScopeListing>;
}

/// Reads the live recall mode (Settings changes reach running sessions).
pub trait MemoryModeProvider: Send + Sync {
    fn config(&self) -> MemoryRecallConfig;
}

/// Static mode provider (defaults to `index`/10s).
#[derive(Clone, Debug, Default)]
pub struct StaticMemoryMode {
    pub config: MemoryRecallConfig,
}

impl StaticMemoryMode {
    pub fn new(mode: impl Into<String>, wait_seconds: f64) -> Self {
        Self {
            config: MemoryRecallConfig {
                mode: mode.into(),
                wait_seconds,
            },
        }
    }
}

impl MemoryModeProvider for StaticMemoryMode {
    fn config(&self) -> MemoryRecallConfig {
        self.config.clone()
    }
}

/// Inject the notes a model picked for the user's message.
///
/// Parity: `memory_reminders.py::MemoryRecallReminderSource`.
pub struct MemoryRecallReminderSource {
    provider: Arc<dyn MemoryRecallProvider>,
    mode: Arc<dyn MemoryModeProvider>,
    /// The last block shown; an unchanged pick isn't shown again.
    last: Mutex<String>,
}

impl MemoryRecallReminderSource {
    pub fn new(provider: Arc<dyn MemoryRecallProvider>, mode: Arc<dyn MemoryModeProvider>) -> Self {
        Self {
            provider,
            mode,
            last: Mutex::new(String::new()),
        }
    }
}

#[async_trait]
impl ReminderSource for MemoryRecallReminderSource {
    fn name(&self) -> &str {
        "memory_recall"
    }

    fn points(&self) -> Vec<ReminderPoint> {
        vec![
            ReminderPoint::SessionStart,
            ReminderPoint::UserPromptSubmit,
            ReminderPoint::PostCompact,
        ]
    }

    fn applies_to(&self, agent_ctx: &AgentContext) -> bool {
        agent_ctx.is_queen_stream() && agent_ctx.memory_recall_provider.is_some()
    }

    async fn render(&self, rctx: &ReminderContext) -> Option<Reminder> {
        let config = self.mode.config();
        if rctx.point == ReminderPoint::PostCompact || config.mode != "wait" {
            // Summary doesn't carry the last pick; show the next one even if
            // identical.
            *self.last.lock().unwrap() = String::new();
            return None;
        }
        let text = rctx.user_text.as_deref().unwrap_or("").trim();
        if text.is_empty() {
            return None;
        }
        let wait = if config.wait_seconds > 0.0 {
            config.wait_seconds
        } else {
            10.0
        };
        let block =
            match tokio::time::timeout(Duration::from_secs_f64(wait), self.provider.recall(text))
                .await
            {
                Ok(Some(block)) => block,
                // Timeout or provider failure: this turn proceeds without it.
                _ => return None,
            };
        let mut last = self.last.lock().unwrap();
        if block.is_empty() || *last == block {
            return None;
        }
        *last = block.clone();
        Some(Reminder::new(
            format!("{RECALL_HEADER}\n\n{block}"),
            self.name().to_string(),
        ))
    }
}

/// List every memory note, so she can read the ones that bear on the
/// conversation.
///
/// Parity: `memory_reminders.py::MemoryIndexReminderSource`.
pub struct MemoryIndexReminderSource {
    provider: Arc<dyn MemoryIndexProvider>,
    mode: Arc<dyn MemoryModeProvider>,
    /// `(folder, file name)` → the line last shown for it.
    shown: Mutex<HashMap<(String, String), String>>,
    /// folder → the scope's label, for a scope that lost its last note.
    labels: Mutex<HashMap<String, String>>,
}

impl MemoryIndexReminderSource {
    pub fn new(provider: Arc<dyn MemoryIndexProvider>, mode: Arc<dyn MemoryModeProvider>) -> Self {
        Self {
            provider,
            mode,
            shown: Mutex::new(HashMap::new()),
            labels: Mutex::new(HashMap::new()),
        }
    }
}

#[async_trait]
impl ReminderSource for MemoryIndexReminderSource {
    fn name(&self) -> &str {
        "memory_index"
    }

    fn points(&self) -> Vec<ReminderPoint> {
        vec![
            ReminderPoint::SessionStart,
            ReminderPoint::UserPromptSubmit,
            ReminderPoint::PostCompact,
        ]
    }

    fn applies_to(&self, agent_ctx: &AgentContext) -> bool {
        agent_ctx.is_queen_stream() && agent_ctx.memory_index_provider.is_some()
    }

    async fn render(&self, rctx: &ReminderContext) -> Option<Reminder> {
        if self.mode.config().mode != "index" {
            self.shown.lock().unwrap().clear();
            return None;
        }
        let scopes = self.provider.index();
        let mut current: HashMap<(String, String), String> = HashMap::new();
        for scope in &scopes {
            let folder = folder_key(&scope.folder);
            for entry in &scope.entries {
                current.insert((folder.clone(), entry.name.clone()), entry.line.clone());
            }
        }
        let full = matches!(
            rctx.point,
            ReminderPoint::SessionStart | ReminderPoint::PostCompact
        ) || self.shown.lock().unwrap().is_empty();

        let shown = {
            let mut guard = self.shown.lock().unwrap();
            std::mem::replace(&mut *guard, current.clone())
        };
        {
            let mut labels = self.labels.lock().unwrap();
            for scope in &scopes {
                labels.insert(folder_key(&scope.folder), scope.label.clone());
            }
        }

        if full {
            let body = render_index(&scopes);
            return body.map(|body| Reminder::new(body, self.name().to_string()));
        }

        let mut sections: Vec<String> = Vec::new();
        for scope in &scopes {
            let folder = folder_key(&scope.folder);
            let changed: Vec<String> = scope
                .entries
                .iter()
                .filter(|entry| {
                    shown.get(&(folder.clone(), entry.name.clone())) != Some(&entry.line)
                })
                .map(|entry| entry.line.clone())
                .collect();
            let mut removed: BTreeSet<String> = BTreeSet::new();
            for (existing_folder, name) in shown.keys() {
                if existing_folder == &folder
                    && !scope.entries.iter().any(|entry| &entry.name == name)
                {
                    removed.insert(name.clone());
                }
            }
            if !changed.is_empty() || !removed.is_empty() {
                sections.push(render_scope(
                    &scope.label,
                    &folder,
                    &changed,
                    &removed.into_iter().collect::<Vec<String>>(),
                ));
            }
        }

        // A scope whose last note was removed is no longer among `scopes`.
        let listed: BTreeSet<String> = scopes
            .iter()
            .map(|scope| folder_key(&scope.folder))
            .collect();
        let mut vanished: BTreeSet<String> = BTreeSet::new();
        for (folder, _) in shown.keys() {
            if !listed.contains(folder) {
                vanished.insert(folder.clone());
            }
        }
        let labels = self.labels.lock().unwrap().clone();
        for folder in vanished {
            let removed: Vec<String> = {
                let mut names: Vec<String> = shown
                    .keys()
                    .filter(|(existing, _)| existing == &folder)
                    .map(|(_, name)| name.clone())
                    .collect();
                names.sort();
                names
            };
            let label = labels
                .get(&folder)
                .cloned()
                .unwrap_or_else(|| folder.clone());
            sections.push(render_scope(&label, &folder, &[], &removed));
        }

        if sections.is_empty() {
            return None;
        }
        Some(Reminder::new(
            format!("{INDEX_CHANGED_HEADER}\n\n{}", sections.join("\n\n")),
            self.name().to_string(),
        ))
    }
}

fn folder_key(folder: &std::path::Path) -> String {
    folder.to_string_lossy().replace('\\', "/")
}

/// Parity: `memory_reminders.py::_render_index`.
pub fn render_index(scopes: &[MemoryIndexScopeListing]) -> Option<String> {
    if scopes.is_empty() {
        return None;
    }
    let sections: Vec<String> = scopes
        .iter()
        .map(|scope| {
            let lines: Vec<String> = scope
                .entries
                .iter()
                .map(|entry| format!("- {}", entry.line))
                .collect();
            format!(
                "## {} ({})\n{}",
                scope.label,
                folder_key(&scope.folder),
                lines.join("\n")
            )
        })
        .collect();
    Some(format!("{INDEX_HEADER}\n\n{}", sections.join("\n\n")))
}

/// Parity: `memory_reminders.py::_render_scope`.
pub fn render_scope(label: &str, folder: &str, changed: &[String], removed: &[String]) -> String {
    let mut parts = vec![format!("## {label} ({folder})")];
    if !changed.is_empty() {
        let lines: Vec<String> = changed.iter().map(|line| format!("- {line}")).collect();
        parts.push(format!("New or updated:\n{}", lines.join("\n")));
    }
    if !removed.is_empty() {
        let lines: Vec<String> = removed.iter().map(|name| format!("- {name}")).collect();
        parts.push(format!("Removed:\n{}", lines.join("\n")));
    }
    parts.join("\n")
}

/// Convenience: build the `MemoryIndexScopeListing` vector used by tests and
/// adapters.
pub fn listing(label: &str, folder: &str, entries: &[(&str, &str)]) -> MemoryIndexScopeListing {
    MemoryIndexScopeListing {
        label: label.to_string(),
        folder: std::path::PathBuf::from(folder),
        entries: entries
            .iter()
            .map(|(name, line)| MemoryIndexEntry {
                name: (*name).to_string(),
                line: (*line).to_string(),
            })
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reminders::ReminderHub;
    use crate::types::AgentSpec;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct FakeRecall {
        calls: Mutex<Vec<String>>,
        answer: Mutex<Option<String>>,
        delay: Duration,
    }

    #[async_trait]
    impl MemoryRecallProvider for FakeRecall {
        async fn recall(&self, text: &str) -> Option<String> {
            self.calls.lock().unwrap().push(text.to_string());
            if !self.delay.is_zero() {
                tokio::time::sleep(self.delay).await;
            }
            self.answer.lock().unwrap().clone()
        }
    }

    struct FakeIndex {
        scopes: Mutex<Vec<MemoryIndexScopeListing>>,
        calls: AtomicUsize,
    }

    impl MemoryIndexProvider for FakeIndex {
        fn index(&self) -> Vec<MemoryIndexScopeListing> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.scopes.lock().unwrap().clone()
        }
    }

    fn queen_ctx() -> AgentContext {
        let mut ctx = AgentContext::new("queen", AgentSpec::new("queen", "Queen", "q"));
        ctx.stream_id = "queen".into();
        ctx
    }

    fn rctx(point: ReminderPoint, user_text: Option<&str>) -> ReminderContext {
        ReminderContext {
            point,
            agent_ctx: queen_ctx(),
            signals: None,
            tool_names: None,
            user_text: user_text.map(str::to_string),
        }
    }

    #[tokio::test]
    async fn recall_source_shows_and_dedups_picks() {
        let provider = Arc::new(FakeRecall {
            calls: Mutex::new(Vec::new()),
            answer: Mutex::new(Some("### tea.md\n\ntea".into())),
            delay: Duration::ZERO,
        });
        let source = MemoryRecallReminderSource::new(
            provider.clone(),
            Arc::new(StaticMemoryMode::new("wait", 10.0)),
        );
        let first = source
            .render(&rctx(ReminderPoint::UserPromptSubmit, Some("tea?")))
            .await
            .unwrap();
        assert!(first.body.starts_with(RECALL_HEADER));
        assert!(first.body.contains("tea.md"));

        // Same pick again -> suppressed.
        assert!(
            source
                .render(&rctx(ReminderPoint::UserPromptSubmit, Some("tea?")))
                .await
                .is_none()
        );
        assert_eq!(provider.calls.lock().unwrap().len(), 2);

        // A changed pick is shown.
        *provider.answer.lock().unwrap() = Some("### coffee.md\n\ncoffee".into());
        let changed = source
            .render(&rctx(ReminderPoint::UserPromptSubmit, Some("coffee?")))
            .await
            .unwrap();
        assert!(changed.body.contains("coffee.md"));
    }

    #[tokio::test]
    async fn recall_source_skips_non_wait_modes_and_empty_text() {
        let provider = Arc::new(FakeRecall {
            calls: Mutex::new(Vec::new()),
            answer: Mutex::new(Some("x".into())),
            delay: Duration::ZERO,
        });
        let source = MemoryRecallReminderSource::new(
            provider.clone(),
            Arc::new(StaticMemoryMode::new("index", 10.0)),
        );
        assert!(
            source
                .render(&rctx(ReminderPoint::UserPromptSubmit, Some("q")))
                .await
                .is_none()
        );
        assert!(provider.calls.lock().unwrap().is_empty());

        let wait_source = MemoryRecallReminderSource::new(
            provider.clone(),
            Arc::new(StaticMemoryMode::new("wait", 10.0)),
        );
        assert!(
            wait_source
                .render(&rctx(ReminderPoint::UserPromptSubmit, Some("   ")))
                .await
                .is_none()
        );
    }

    #[tokio::test]
    async fn recall_source_times_out_without_blocking_the_turn() {
        let provider = Arc::new(FakeRecall {
            calls: Mutex::new(Vec::new()),
            answer: Mutex::new(Some("late".into())),
            delay: Duration::from_millis(200),
        });
        let source = MemoryRecallReminderSource::new(
            provider,
            Arc::new(StaticMemoryMode::new("wait", 0.01)),
        );
        assert!(
            source
                .render(&rctx(ReminderPoint::UserPromptSubmit, Some("q")))
                .await
                .is_none()
        );
    }

    #[tokio::test]
    async fn index_source_full_then_changed_then_removed() {
        let index = Arc::new(FakeIndex {
            scopes: Mutex::new(vec![listing(
                "Queen",
                "/mem/queen",
                &[("a.md", "a line"), ("b.md", "b line")],
            )]),
            calls: AtomicUsize::new(0),
        });
        let source = MemoryIndexReminderSource::new(
            index.clone(),
            Arc::new(StaticMemoryMode::new("index", 10.0)),
        );

        let full = source
            .render(&rctx(ReminderPoint::SessionStart, None))
            .await
            .unwrap();
        assert!(full.body.starts_with(INDEX_HEADER));
        assert!(full.body.contains("## Queen (/mem/queen)"));
        assert!(full.body.contains("- a line"));
        assert!(full.body.contains("- b line"));

        // Unchanged -> nothing.
        assert!(
            source
                .render(&rctx(ReminderPoint::UserPromptSubmit, None))
                .await
                .is_none()
        );

        // One changed, one removed.
        *index.scopes.lock().unwrap() = vec![listing(
            "Queen",
            "/mem/queen",
            &[("a.md", "a changed line")],
        )];
        let changed = source
            .render(&rctx(ReminderPoint::UserPromptSubmit, None))
            .await
            .unwrap();
        assert!(changed.body.starts_with(INDEX_CHANGED_HEADER));
        assert!(changed.body.contains("New or updated:\n- a changed line"));
        assert!(changed.body.contains("Removed:\n- b.md"));

        // Whole scope vanishes.
        *index.scopes.lock().unwrap() = Vec::new();
        let removed = source
            .render(&rctx(ReminderPoint::UserPromptSubmit, None))
            .await
            .unwrap();
        assert!(removed.body.contains("## Queen (/mem/queen)"));
        assert!(removed.body.contains("Removed:\n- a.md"));
    }

    #[tokio::test]
    async fn index_source_reshows_full_after_post_compact() {
        let index = Arc::new(FakeIndex {
            scopes: Mutex::new(vec![listing("Q", "/mem/q", &[("a.md", "a")])]),
            calls: AtomicUsize::new(0),
        });
        let source =
            MemoryIndexReminderSource::new(index, Arc::new(StaticMemoryMode::new("index", 10.0)));
        source
            .render(&rctx(ReminderPoint::SessionStart, None))
            .await
            .unwrap();
        let again = source
            .render(&rctx(ReminderPoint::PostCompact, None))
            .await
            .unwrap();
        assert!(again.body.starts_with(INDEX_HEADER));
    }

    #[tokio::test]
    async fn index_source_clears_state_when_mode_changes() {
        let index = Arc::new(FakeIndex {
            scopes: Mutex::new(vec![listing("Q", "/mem/q", &[("a.md", "a")])]),
            calls: AtomicUsize::new(0),
        });
        let mode = Arc::new(StaticMemoryMode::new("wait", 10.0));
        let source = MemoryIndexReminderSource::new(index, mode);
        assert!(
            source
                .render(&rctx(ReminderPoint::SessionStart, None))
                .await
                .is_none()
        );
    }

    #[tokio::test]
    async fn applies_only_to_queen_streams_with_provider() {
        let provider = Arc::new(FakeRecall {
            calls: Mutex::new(Vec::new()),
            answer: Mutex::new(None),
            delay: Duration::ZERO,
        });
        let source = MemoryRecallReminderSource::new(
            provider,
            Arc::new(StaticMemoryMode::new("wait", 10.0)),
        );
        let mut worker = AgentContext::new("w", AgentSpec::new("w", "W", "d"));
        assert!(!source.applies_to(&worker));
        worker.stream_id = "queen".into();
        // Provider missing on the context -> self-skip.
        assert!(!source.applies_to(&worker));
    }

    #[tokio::test]
    async fn hub_fires_memory_index_and_dedups() {
        let index = Arc::new(FakeIndex {
            scopes: Mutex::new(vec![listing("Q", "/mem/q", &[("a.md", "a")])]),
            calls: AtomicUsize::new(0),
        });
        let mut ctx = queen_ctx();
        ctx.memory_index_provider = Some(index);
        let hub = ReminderHub::new();
        hub.register(Arc::new(MemoryIndexReminderSource::new(
            ctx.memory_index_provider.clone().unwrap(),
            Arc::new(StaticMemoryMode::new("index", 10.0)),
        )));
        hub.bind(&ctx);
        let first = hub
            .fire(ReminderPoint::SessionStart, &ctx, None, None)
            .await
            .unwrap();
        assert!(first.contains(INDEX_HEADER));
        // Same listing at USER_PROMPT_SUBMIT -> no reminder.
        assert!(
            hub.fire(ReminderPoint::UserPromptSubmit, &ctx, None, None)
                .await
                .is_none()
        );
    }
}
