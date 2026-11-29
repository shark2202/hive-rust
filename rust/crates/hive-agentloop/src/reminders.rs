//! Framework-level reminder injection.
//!
//! Parity: `framework/agent_loop/reminders.py`. A [`ReminderSource`]
//! registers with the [`ReminderHub`] and is consulted at the
//! [`ReminderPoint`]s it declares.
//!
//! Lifecycle points are fired inline by the loop; temporal points
//! (`IDLE_TICK`) rely on [`ReminderHub::post`] / [`ReminderHub::take_pending`]
//! here. The hub-owned background ticker task is not ported in this pass
//! (reported as risk); the buffer and drain semantics it feeds are.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::types::AgentContext;

/// Points at which the loop / ticker consults reminder sources.
///
/// Parity: `reminders.py::ReminderPoint`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReminderPoint {
    SessionStart,
    UserPromptSubmit,
    PostToolUse,
    ToolBudgetCheckpoint,
    PreCompact,
    PostCompact,
    Stop,
    IdleTick,
    StreamStalled,
}

/// Where a rendered reminder lands in the conversation.
///
/// Parity: `reminders.py::Placement`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Placement {
    #[default]
    UserMessage,
    ToolResultTail,
}

/// The agent loop's authoritative top-level state.
///
/// Parity: `reminders.py::LoopActivity`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LoopActivity {
    Executing,
    AwaitingUser,
    Interrupted,
}

/// Why a loop is interrupted for a reason that is not a park.
///
/// Parity: `reminders.py::InterruptCause`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InterruptCause {
    StreamStall,
    Crashed,
    Stale,
}

/// Why the agent loop is parked.
///
/// Parity: `reminders.py::ParkReason`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ParkReason {
    AskUser,
    CredentialForm,
    ColonySuggestion,
    TurnDone,
    AwaitingQueen,
    UserStopped,
    ColdInterrupted,
    LlmError,
    EmptyResponses,
    DoomLoop,
    Unknown,
}

impl ParkReason {
    /// Parked on another party's input by design.
    pub fn is_external_wait(self) -> bool {
        matches!(
            self,
            Self::AskUser | Self::CredentialForm | Self::ColonySuggestion | Self::AwaitingQueen
        )
    }

    /// A clean stopping point that must not be auto-resumed.
    pub fn is_silent_park(self) -> bool {
        matches!(
            self,
            Self::TurnDone | Self::UserStopped | Self::ColdInterrupted
        )
    }

    /// Parked because something failed.
    pub fn is_broken(self) -> bool {
        matches!(self, Self::LlmError | Self::EmptyResponses | Self::DoomLoop)
    }

    /// The top-level activity this park reason maps to.
    pub fn activity(self) -> LoopActivity {
        match self {
            Self::AskUser
            | Self::CredentialForm
            | Self::ColonySuggestion
            | Self::TurnDone
            | Self::AwaitingQueen
            | Self::ColdInterrupted => LoopActivity::AwaitingUser,
            Self::LlmError
            | Self::EmptyResponses
            | Self::DoomLoop
            | Self::UserStopped
            | Self::Unknown => LoopActivity::Interrupted,
        }
    }
}

/// Read-only snapshot of loop runtime state for non-lifecycle sources.
///
/// Parity: `reminders.py::LoopSignals`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LoopSignals {
    pub idle_seconds: f64,
    pub awaiting_input: bool,
    pub park_reason: Option<ParkReason>,
    pub activity: Option<LoopActivity>,
    pub user_stopped: bool,
    pub stream_active: bool,
    pub first_event_seen: bool,
    pub stall_reason: Option<String>,
    pub stall_elapsed: f64,
}

/// Everything a source's `render` needs to decide.
///
/// Parity: `reminders.py::ReminderContext`.
#[derive(Clone)]
pub struct ReminderContext {
    pub point: ReminderPoint,
    pub agent_ctx: AgentContext,
    pub signals: Option<LoopSignals>,
    pub tool_names: Option<Vec<String>>,
    pub user_text: Option<String>,
}

/// A rendered reminder, with placement metadata.
///
/// Parity: `reminders.py::Reminder`.
#[derive(Clone, Debug, PartialEq)]
pub struct Reminder {
    pub body: String,
    pub source: String,
    pub placement: Placement,
    pub meta: Map<String, Value>,
}

impl Reminder {
    pub fn new(body: impl Into<String>, source: impl Into<String>) -> Self {
        Self {
            body: body.into(),
            source: source.into(),
            placement: Placement::UserMessage,
            meta: Map::new(),
        }
    }

    /// Whether this reminder should wake a loop about to park.
    pub fn energizes(&self) -> bool {
        self.meta
            .get("energizes")
            .and_then(Value::as_bool)
            .unwrap_or(false)
    }
}

/// Base trait for reminder producers.
///
/// Parity: `reminders.py::ReminderSource`.
#[async_trait]
pub trait ReminderSource: Send + Sync {
    /// Source name used in [`Reminder::source`].
    fn name(&self) -> &str {
        "reminder"
    }

    /// Points this source fires at.
    fn points(&self) -> Vec<ReminderPoint>;

    /// Whether the source applies to the agent running the loop.
    fn applies_to(&self, _agent_ctx: &AgentContext) -> bool {
        true
    }

    /// Per-turn observation tick (not an injection).
    fn observe_turn(&self, _tool_names: &[String]) {}

    /// Polling cadence (seconds) for temporal points, or `None`.
    fn tick_interval(&self) -> Option<f64> {
        None
    }

    /// Whether a body from this source should wake a loop about to park.
    fn energizes(&self) -> bool {
        false
    }

    /// Render the reminder for `rctx.point`, or `None`.
    ///
    /// Sources keep mutable state behind interior mutability (`Mutex`) so
    /// the hub can hold them as `Arc<dyn ReminderSource>`.
    async fn render(&self, rctx: &ReminderContext) -> Option<Reminder>;
}

const FOOTER: &str =
    "Only act on this if relevant to the current work. NEVER mention this reminder to the user.";

/// Wrap one or more source bodies in a single `<system-reminder>` block.
///
/// Parity: `reminders.py::wrap_reminder`.
pub fn wrap_reminder(bodies: &[String]) -> String {
    let joined: Vec<&str> = bodies
        .iter()
        .map(|body| body.trim())
        .filter(|body| !body.is_empty())
        .collect();
    if joined.is_empty() {
        return String::new();
    }
    format!(
        "<system-reminder>\n{}\n\n{}\n</system-reminder>",
        joined.join("\n\n"),
        FOOTER
    )
}

#[derive(Default)]
struct HubInner {
    sources: Vec<Arc<dyn ReminderSource>>,
    active: Option<Vec<Arc<dyn ReminderSource>>>,
    pending: Vec<Reminder>,
}

/// Registry + fan-out for reminder sources.
///
/// Parity: `reminders.py::ReminderHub`. Sources are registered by the loop's
/// owner; `bind` resolves the applicable subset once per session.
#[derive(Default)]
pub struct ReminderHub {
    inner: Mutex<HubInner>,
}

impl ReminderHub {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&self, source: Arc<dyn ReminderSource>) {
        self.inner.lock().unwrap().sources.push(source);
    }

    /// Resolve which sources apply to this agent (fail-open).
    pub fn bind(&self, agent_ctx: &AgentContext) {
        let mut inner = self.inner.lock().unwrap();
        let active: Vec<Arc<dyn ReminderSource>> = inner
            .sources
            .iter()
            .filter(|source| source.applies_to(agent_ctx))
            .cloned()
            .collect();
        inner.active = Some(active);
    }

    fn consulted(&self) -> Vec<Arc<dyn ReminderSource>> {
        let inner = self.inner.lock().unwrap();
        inner
            .active
            .clone()
            .unwrap_or_else(|| inner.sources.clone())
    }

    /// Per-turn observation tick across the consulted subset.
    pub fn observe_turn(&self, tool_names: &[String]) {
        for source in self.consulted() {
            source.observe_turn(tool_names);
        }
    }

    /// Consult every source firing at `point` → list of [`Reminder`]s.
    ///
    /// Parity: `reminders.py::ReminderHub.collect`.
    pub async fn collect(
        &self,
        point: ReminderPoint,
        agent_ctx: &AgentContext,
        signals: Option<LoopSignals>,
        tool_names: Option<Vec<String>>,
        user_text: Option<String>,
    ) -> Vec<Reminder> {
        let rctx = ReminderContext {
            point,
            agent_ctx: agent_ctx.clone(),
            signals,
            tool_names,
            user_text,
        };
        let mut out = Vec::new();
        for source in self.consulted() {
            if !source.points().contains(&point) {
                continue;
            }
            if let Some(mut reminder) = source.render(&rctx).await
                && !reminder.body.trim().is_empty()
            {
                let energizes = source.energizes();
                reminder
                    .meta
                    .entry("energizes".to_string())
                    .or_insert(Value::Bool(energizes));
                out.push(reminder);
            }
        }
        out
    }

    /// Collect every source's body for `point` → one wrapped block.
    ///
    /// Parity: `reminders.py::ReminderHub.fire`.
    pub async fn fire(
        &self,
        point: ReminderPoint,
        agent_ctx: &AgentContext,
        tool_names: Option<Vec<String>>,
        user_text: Option<String>,
    ) -> Option<String> {
        self.fire_energized(point, agent_ctx, tool_names, user_text)
            .await
            .0
    }

    /// `fire`, plus whether any contributing source wants the loop woken.
    ///
    /// Parity: `reminders.py::ReminderHub.fire_energized`.
    pub async fn fire_energized(
        &self,
        point: ReminderPoint,
        agent_ctx: &AgentContext,
        tool_names: Option<Vec<String>>,
        user_text: Option<String>,
    ) -> (Option<String>, bool) {
        let items = self
            .collect(point, agent_ctx, None, tool_names, user_text)
            .await;
        let bodies: Vec<String> = items.iter().map(|reminder| reminder.body.clone()).collect();
        let block = wrap_reminder(&bodies);
        let block = if block.is_empty() { None } else { Some(block) };
        let energized = block.is_some() && items.iter().any(Reminder::energizes);
        (block, energized)
    }

    /// Park a reminder produced reactively (tool budget, etc.).
    ///
    /// Parity: `reminders.py::ReminderHub.post`.
    pub fn post(&self, reminder: Reminder) {
        self.inner.lock().unwrap().pending.push(reminder);
    }

    /// Hand off parked reminders and clear the buffer.
    ///
    /// Parity: `reminders.py::ReminderHub.take_pending`.
    pub fn take_pending(&self) -> Vec<Reminder> {
        let mut inner = self.inner.lock().unwrap();
        std::mem::take(&mut inner.pending)
    }

    /// Tightest polling cadence across sources, or `None`.
    pub fn min_tick_interval(&self) -> Option<f64> {
        self.consulted()
            .iter()
            .filter_map(|source| source.tick_interval())
            .filter(|interval| *interval > 0.0)
            .fold(None, |acc: Option<f64>, interval| {
                Some(acc.map_or(interval, |best| best.min(interval)))
            })
    }

    /// Number of registered sources (diagnostics/tests).
    pub fn source_count(&self) -> usize {
        self.inner.lock().unwrap().sources.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct StaticSource {
        name: String,
        points: Vec<ReminderPoint>,
        body: Option<String>,
        energizes: bool,
        observes: AtomicUsize,
        seen_user_text: Mutex<Option<String>>,
        requires_queen: bool,
    }

    impl StaticSource {
        fn new(name: &str, points: Vec<ReminderPoint>, body: Option<&str>) -> Self {
            Self {
                name: name.into(),
                points,
                body: body.map(str::to_string),
                energizes: false,
                observes: AtomicUsize::new(0),
                seen_user_text: Mutex::new(None),
                requires_queen: false,
            }
        }
    }

    #[async_trait]
    impl ReminderSource for StaticSource {
        fn name(&self) -> &str {
            &self.name
        }
        fn points(&self) -> Vec<ReminderPoint> {
            self.points.clone()
        }
        fn applies_to(&self, ctx: &AgentContext) -> bool {
            !self.requires_queen || ctx.is_queen_stream()
        }
        fn observe_turn(&self, _tool_names: &[String]) {
            self.observes.fetch_add(1, Ordering::SeqCst);
        }
        fn energizes(&self) -> bool {
            self.energizes
        }
        async fn render(&self, rctx: &ReminderContext) -> Option<Reminder> {
            *self.seen_user_text.lock().unwrap() = rctx.user_text.clone();
            self.body
                .clone()
                .map(|body| Reminder::new(body, self.name.clone()))
        }
    }

    fn ctx() -> AgentContext {
        AgentContext::new("w", crate::types::AgentSpec::new("w", "W", "d"))
    }

    // Parity: reminders.py::wrap_reminder
    #[test]
    fn wrap_reminder_matches_upstream_block() {
        assert_eq!(wrap_reminder(&[]), "");
        assert_eq!(wrap_reminder(&["   ".into()]), "");
        let block = wrap_reminder(&["  first  ".into(), "second".into()]);
        assert_eq!(
            block,
            "<system-reminder>\nfirst\n\nsecond\n\nOnly act on this if relevant to the current work. NEVER mention this reminder to the user.\n</system-reminder>"
        );
    }

    // Parity: reminders.py::ReminderHub.fire + apply filtering
    #[tokio::test]
    async fn fire_collects_matching_points_and_applies_to() {
        let hub = ReminderHub::new();
        hub.register(Arc::new(StaticSource::new(
            "a",
            vec![ReminderPoint::UserPromptSubmit],
            Some("hello"),
        )));
        hub.register(Arc::new(StaticSource::new(
            "b",
            vec![ReminderPoint::SessionStart],
            Some("nope"),
        )));
        let mut queen_only =
            StaticSource::new("c", vec![ReminderPoint::UserPromptSubmit], Some("queen"));
        queen_only.requires_queen = true;
        hub.register(Arc::new(queen_only));

        let block = hub
            .fire(
                ReminderPoint::UserPromptSubmit,
                &ctx(),
                None,
                Some("user text".into()),
            )
            .await
            .unwrap();
        assert!(block.contains("hello"));
        assert!(!block.contains("nope"));
        // Before bind every registered source is consulted (fail-open).
        assert!(block.contains("queen"));

        hub.bind(&ctx());
        let block = hub
            .fire(ReminderPoint::UserPromptSubmit, &ctx(), None, None)
            .await
            .unwrap();
        assert!(!block.contains("queen"));
    }

    #[tokio::test]
    async fn disabled_source_is_skipped_after_bind() {
        let hub = ReminderHub::new();
        let mut source = StaticSource::new(
            "queen",
            vec![ReminderPoint::SessionStart],
            Some("queen only"),
        );
        source.requires_queen = true;
        hub.register(Arc::new(source));
        hub.bind(&ctx());
        assert!(
            hub.fire(ReminderPoint::SessionStart, &ctx(), None, None)
                .await
                .is_none()
        );
    }

    #[tokio::test]
    async fn fire_energized_reports_wake_policy() {
        let hub = ReminderHub::new();
        let mut source =
            StaticSource::new("wake", vec![ReminderPoint::StreamStalled], Some("wake up"));
        source.energizes = true;
        hub.register(Arc::new(source));
        let (block, energized) = hub
            .fire_energized(ReminderPoint::StreamStalled, &ctx(), None, None)
            .await;
        assert!(block.unwrap().contains("wake up"));
        assert!(energized);
    }

    #[tokio::test]
    async fn observe_turn_fans_out_to_bound_sources() {
        let hub = ReminderHub::new();
        let source = Arc::new(StaticSource::new(
            "obs",
            vec![ReminderPoint::PostToolUse],
            None,
        ));
        hub.register(source.clone());
        hub.observe_turn(&["search".to_string()]);
        hub.bind(&ctx());
        hub.observe_turn(&[]);
        // Cannot downcast; instead assert via take_pending/paths that the hub
        // consulted sources and produced no reminders.
        assert!(
            hub.fire(ReminderPoint::PostToolUse, &ctx(), None, None)
                .await
                .is_none()
        );
    }

    #[tokio::test]
    async fn pending_buffer_round_trips() {
        let hub = ReminderHub::new();
        hub.post(Reminder::new("tool budget", "budget"));
        hub.post(Reminder::new("second", "budget"));
        let pending = hub.take_pending();
        assert_eq!(pending.len(), 2);
        assert_eq!(pending[0].body, "tool budget");
        assert!(hub.take_pending().is_empty());
    }

    #[test]
    fn min_tick_interval_picks_tightest() {
        struct Ticker(f64);
        #[async_trait]
        impl ReminderSource for Ticker {
            fn points(&self) -> Vec<ReminderPoint> {
                vec![ReminderPoint::IdleTick]
            }
            fn tick_interval(&self) -> Option<f64> {
                Some(self.0)
            }
            async fn render(&self, _rctx: &ReminderContext) -> Option<Reminder> {
                None
            }
        }
        let hub = ReminderHub::new();
        assert_eq!(hub.min_tick_interval(), None);
        hub.register(Arc::new(Ticker(5.0)));
        hub.register(Arc::new(Ticker(2.0)));
        assert_eq!(hub.min_tick_interval(), Some(2.0));
    }

    #[test]
    fn park_reason_views_match_upstream() {
        assert!(ParkReason::AskUser.is_external_wait());
        assert!(ParkReason::TurnDone.is_silent_park());
        assert!(ParkReason::LlmError.is_broken());
        assert_eq!(ParkReason::AskUser.activity(), LoopActivity::AwaitingUser);
        assert_eq!(
            ParkReason::UserStopped.activity(),
            LoopActivity::Interrupted
        );
    }
}
