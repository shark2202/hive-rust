//! Sentinel's decision engine — a temporal reminder source.
//!
//! For a colony queen whose colony has opted in, this owns the parked-queen
//! decision the plain idle-nudge cannot make: when the goal is *not* done and
//! the queen has stalled, choose between
//!
//! * **nudge** — return a [`Reminder`], which breaks the pending-input wait and
//!   pushes the queen to keep working autonomously;
//! * **escalate** — message the human via the manager and return `None` so the
//!   queen stays parked until they reply;
//! * **nothing** — goal complete, a sacred stop, or a human is watching.
//!
//! A returned reminder wakes the loop; doing I/O and returning `None` keeps it
//! parked. When autopilot is enabled for a colony queen this source owns its
//! park decisions; the idle-nudge source self-skips that case so the two never
//! double-nudge.
//!
//! Parity: `framework/sentinel/escalation_source.py`.

use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use serde_json::{Map, Value};

use crate::classifier::{
    BoxFuture, ClassifierVerdict, Completer, ParkContext, VERDICT_DONE, classify_park,
};
use crate::clock::{Clock, SystemClock};
use crate::notifier::CHANNEL_HIVE;
use crate::pycompat::{format_running_workers, py_str, truncate_chars, uuid4_hex};
use crate::store::{NotificationsConfig, Store};
use crate::token::TokenManager;

/// The reminder source name reported to the hub.
pub const REMINDER_SOURCE_NAME: &str = "sentinel_escalation";

/// The reminder source name (Python `EscalationSource.name`).
pub fn source_name() -> &'static str {
    REMINDER_SOURCE_NAME
}

/// A genuine block (broken park, or classifier says `needs_human`).
pub const ESCALATE_BLOCKER: &str = "blocker";
/// Auto-continued for `max_nudges` cycles: a louder checkpoint.
pub const ESCALATE_HEARTBEAT: &str = "heartbeat";
/// The goal is complete: a completion report.
pub const REPORT_DONE: &str = "done";
/// Keep going: an FYI plus an internal nudge (Inbox feed only).
pub const REPORT_PROGRESS: &str = "progress";

/// Why a loop parked. Mirrors the upstream `ParkReason` values Sentinel reads;
/// unknown values degrade to [`ParkReason::Unknown`] rather than failing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ParkReason {
    /// Agent called `ask_user`; questions pending.
    AskUser,
    /// Secure credential form pending.
    CredentialForm,
    /// Colony suggestion pending.
    ColonySuggestion,
    /// Finished a turn cleanly, awaiting the next message.
    TurnDone,
    /// Worker escalated, awaiting queen guidance.
    AwaitingQueen,
    /// User clicked Stop.
    UserStopped,
    /// Queen was mid-turn when the runtime died.
    ColdInterrupted,
    /// An LLM call failed.
    LlmError,
    /// Repeated ghost/empty turns.
    EmptyResponses,
    /// Tool doom-loop detected.
    DoomLoop,
    /// No reason recorded.
    Unknown,
}

impl ParkReason {
    /// The upstream string value.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::AskUser => "ask_user",
            Self::CredentialForm => "credential_form",
            Self::ColonySuggestion => "colony_suggestion",
            Self::TurnDone => "turn_done",
            Self::AwaitingQueen => "awaiting_queen",
            Self::UserStopped => "user_stopped",
            Self::ColdInterrupted => "cold_interrupted",
            Self::LlmError => "llm_error",
            Self::EmptyResponses => "empty_responses",
            Self::DoomLoop => "doom_loop",
            Self::Unknown => "unknown",
        }
    }

    /// Parse an upstream value; anything unrecognised is [`Self::Unknown`].
    pub fn parse(value: &str) -> Self {
        match value {
            "ask_user" => Self::AskUser,
            "credential_form" => Self::CredentialForm,
            "colony_suggestion" => Self::ColonySuggestion,
            "turn_done" => Self::TurnDone,
            "awaiting_queen" => Self::AwaitingQueen,
            "user_stopped" => Self::UserStopped,
            "cold_interrupted" => Self::ColdInterrupted,
            "llm_error" => Self::LlmError,
            "empty_responses" => Self::EmptyResponses,
            "doom_loop" => Self::DoomLoop,
            _ => Self::Unknown,
        }
    }

    /// True for a park caused by a failure rather than by design.
    pub fn is_broken(self) -> bool {
        matches!(self, Self::LlmError | Self::EmptyResponses | Self::DoomLoop)
    }
}

impl fmt::Display for ParkReason {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// The reminder point this source serves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReminderPoint {
    /// Periodic ticker while parked.
    IdleTick,
}

/// A read-only snapshot of loop runtime state handed to temporal sources.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LoopSignals {
    /// How long the loop has been idle.
    pub idle_seconds: f64,
    /// Whether the loop is parked waiting for input.
    pub awaiting_input: bool,
    /// Why it parked, when it is parked.
    pub park_reason: Option<ParkReason>,
    /// True after the user explicitly clicked Stop.
    pub user_stopped: bool,
}

/// The live agent context a source reads (the subset Sentinel needs).
#[derive(Clone, Default)]
pub struct AgentContext {
    /// Queens/overseers only; worker streams are `false`.
    pub is_queen_stream: bool,
    /// The bound colony (a DM queen has `None`).
    pub colony_id: Option<String>,
    /// Session id.
    pub session_id: Option<String>,
    /// Stream id (diagnostics only).
    pub stream_id: Option<String>,
    /// The session's LLM provider, when one is wired.
    pub llm: Option<Arc<dyn Completer>>,
}

impl fmt::Debug for AgentContext {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AgentContext")
            .field("is_queen_stream", &self.is_queen_stream)
            .field("colony_id", &self.colony_id)
            .field("session_id", &self.session_id)
            .field("stream_id", &self.stream_id)
            .field("llm", &self.llm.is_some())
            .finish()
    }
}

/// Everything a source's render needs to decide.
#[derive(Clone, Debug, Default)]
pub struct ReminderContext {
    /// The point being rendered.
    pub point: Option<ReminderPoint>,
    /// The live agent context.
    pub agent_ctx: AgentContext,
    /// Set for temporal points.
    pub signals: Option<LoopSignals>,
}

/// A rendered reminder, with enough metadata for the loop to place it.
#[derive(Clone, Debug, PartialEq)]
pub struct Reminder {
    /// Injected body.
    pub body: String,
    /// Source name.
    pub source: String,
    /// Source metadata (`substate`, counters).
    pub meta: Map<String, Value>,
}

/// A producer of reminders.
pub trait ReminderSource: Send + Sync {
    /// The source name.
    fn name(&self) -> &str;
    /// Whether this source is relevant to the agent running the loop.
    fn applies_to(&self, agent_ctx: &AgentContext) -> bool;
    /// The points this source serves.
    fn points(&self) -> Vec<ReminderPoint>;
    /// Polling cadence for temporal points, in seconds.
    fn tick_interval(&self) -> Option<f64>;
    /// Re-arm on a real resume.
    fn reset(&self);
    /// Render this point, or `None` to stay parked.
    fn render<'a>(&'a self, rctx: ReminderContext) -> BoxFuture<'a, Option<Reminder>>;
}

/// Provides the classifier's grounded park context (goal/tasks/conversation).
pub type ParkContextProvider =
    Arc<dyn Fn() -> BoxFuture<'static, Result<ParkContext, String>> + Send + Sync>;
/// Non-blocking hand-off of an escalation payload to the manager.
pub type OnEscalate = Arc<dyn Fn(Map<String, Value>) -> bool + Send + Sync>;
/// Whether a desktop UI is attached to the session.
pub type HasAttachedUi = Arc<dyn Fn(&str) -> bool + Send + Sync>;
/// The classifier seam; defaults to [`classify_park`].
pub type ClassifyFn = Arc<
    dyn Fn(ParkContext, Option<Arc<dyn Completer>>, i64) -> BoxFuture<'static, ClassifierVerdict>
        + Send
        + Sync,
>;

/// Configures an [`EscalationSource`]. Every callback is injectable so the
/// decision engine is testable without an LLM, a manager or a network.
#[derive(Clone)]
pub struct EscalationSourceOptions {
    /// The on-disk store.
    pub store: Arc<Store>,
    /// Correlation-token manager.
    pub tokens: Arc<TokenManager>,
    /// Park-context provider.
    pub park_context_provider: Option<ParkContextProvider>,
    /// Escalation hand-off.
    pub on_escalate: Option<OnEscalate>,
    /// Attached-UI probe.
    pub has_attached_ui: Option<HasAttachedUi>,
    /// Classifier.
    pub classify_fn: Option<ClassifyFn>,
    /// Clock.
    pub clock: Option<Arc<dyn Clock>>,
    /// `llm.aux_max_tokens` for the classifier call.
    pub aux_max_tokens: Option<i64>,
}

impl Default for EscalationSourceOptions {
    fn default() -> Self {
        Self {
            store: Arc::new(Store::new(
                crate::store::global_home(),
                Arc::new(SystemClock),
            )),
            tokens: TokenManager::global(),
            park_context_provider: None,
            on_escalate: None,
            has_attached_ui: None,
            classify_fn: None,
            clock: None,
            aux_max_tokens: None,
        }
    }
}

#[derive(Debug, Default)]
struct State {
    held: bool,
    nudge_count: i64,
    last_eval_at: Option<chrono::DateTime<chrono::Utc>>,
    last_report_sig: Option<(String, String)>,
}

/// Sentinel's temporal decision engine.
pub struct EscalationSource {
    store: Arc<Store>,
    tokens: Arc<TokenManager>,
    park_context_provider: Option<ParkContextProvider>,
    on_escalate: Option<OnEscalate>,
    has_attached_ui: Option<HasAttachedUi>,
    classify_fn: ClassifyFn,
    clock: Arc<dyn Clock>,
    aux_max_tokens: i64,
    state: Mutex<State>,
    gate_logged: AtomicBool,
}

impl fmt::Debug for EscalationSource {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("EscalationSource")
            .field("store", &self.store)
            .field("aux_max_tokens", &self.aux_max_tokens)
            .finish_non_exhaustive()
    }
}

impl EscalationSource {
    /// Build a source with defaults filled in.
    pub fn new(options: EscalationSourceOptions) -> Self {
        let store = options.store;
        let aux_max_tokens = options
            .aux_max_tokens
            .unwrap_or_else(|| store.aux_max_tokens());
        Self {
            store,
            tokens: options.tokens,
            park_context_provider: options.park_context_provider,
            on_escalate: options.on_escalate,
            has_attached_ui: options.has_attached_ui,
            classify_fn: options.classify_fn.unwrap_or_else(|| {
                Arc::new(|park, llm, max_tokens| Box::pin(classify_park(park, llm, max_tokens)))
            }),
            clock: options.clock.unwrap_or_else(|| Arc::new(SystemClock)),
            aux_max_tokens,
            state: Mutex::new(State::default()),
            gate_logged: AtomicBool::new(false),
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// The nudge counter (tests / diagnostics).
    pub fn nudge_count(&self) -> i64 {
        self.state().nudge_count
    }

    /// Whether the source is holding until a real resume.
    pub fn is_held(&self) -> bool {
        self.state().held
    }

    fn provide_park_context(&self) -> BoxFuture<'_, Result<ParkContext, String>> {
        match &self.park_context_provider {
            Some(provider) => provider(),
            None => Box::pin(async { Ok(ParkContext::default()) }),
        }
    }

    fn ui_attached(&self, session_id: &str) -> bool {
        if let Some(probe) = &self.has_attached_ui {
            return probe(session_id);
        }
        crate::manager::get_sentinel_manager()
            .map(|manager| manager.has_attached_ui(session_id))
            .unwrap_or(false)
    }

    async fn decide(
        &self,
        reason: ParkReason,
        park: &ParkContext,
        llm: Option<Arc<dyn Completer>>,
    ) -> Option<String> {
        if reason.is_broken() || park.hard_blocker {
            return Some(ESCALATE_BLOCKER.to_string());
        }
        let nudge_count = self.nudge_count();
        if nudge_count >= self.store.max_nudges_before_escalate() {
            return Some(ESCALATE_HEARTBEAT.to_string());
        }
        // Loop-breaker: a clean turn-end with no open tasks that we have
        // ALREADY nudged once is not producing new work. One classifier-driven
        // nudge is still allowed first, to catch a queen that stalled before
        // recording tasks.
        if reason == ParkReason::TurnDone && park.open_tasks.is_empty() && nudge_count >= 1 {
            return Some(ESCALATE_HEARTBEAT.to_string());
        }
        let verdict = (self.classify_fn)(park.clone(), llm, self.aux_max_tokens).await;
        if verdict.errored {
            return None;
        }
        if verdict.needs_human() {
            return Some(ESCALATE_BLOCKER.to_string());
        }
        if verdict.verdict == VERDICT_DONE {
            return Some(REPORT_DONE.to_string());
        }
        Some(REPORT_PROGRESS.to_string())
    }

    /// Tell the human. Progress is Inbox-feed-only; remote channels are
    /// suppressed while the user is at the desktop; identical consecutive
    /// reports collapse. Anything but progress holds the source until resume.
    async fn report(
        &self,
        colony_id: &str,
        session_id: &str,
        reason: ParkReason,
        park: &ParkContext,
        config: &NotificationsConfig,
        kind: &str,
    ) {
        if kind == REPORT_PROGRESS && config.channel != CHANNEL_HIVE {
            return;
        }
        if config.channel != CHANNEL_HIVE
            && !self.store.escalate_when_ui_attached()
            && self.ui_attached(session_id)
        {
            eprintln!("[sentinel] report suppressed — UI attached (colony={colony_id})");
            return;
        }
        let summary = question_text(park);
        {
            let mut state = self.state();
            let signature = (kind.to_string(), summary.clone());
            if state.last_report_sig.as_ref() == Some(&signature) {
                return; // collapse identical consecutive reports
            }
            state.last_report_sig = Some(signature);
        }

        let escalation_id = format!("esc_{}", uuid4_hex());
        let token = self.tokens.make_token(&escalation_id);
        let mut payload = Map::new();
        payload.insert(
            "escalation_id".to_string(),
            Value::String(escalation_id.clone()),
        );
        payload.insert(
            "colony_id".to_string(),
            Value::String(colony_id.to_string()),
        );
        payload.insert(
            "session_id".to_string(),
            Value::String(session_id.to_string()),
        );
        payload.insert("correlation_token".to_string(), Value::String(token));
        payload.insert(
            "park_reason".to_string(),
            Value::String(reason.as_str().to_string()),
        );
        payload.insert("kind".to_string(), Value::String(kind.to_string()));
        payload.insert("question_text".to_string(), Value::String(summary));
        payload.insert("channel".to_string(), Value::String(config.channel.clone()));
        payload.insert("target".to_string(), Value::Object(config.target.clone()));
        payload.insert("thread".to_string(), Value::Object(config.thread.clone()));

        let accepted = match &self.on_escalate {
            Some(enqueue) => enqueue(payload),
            None => crate::manager::get_sentinel_manager()
                .map(|manager| manager.enqueue_escalation(payload))
                .unwrap_or(false),
        };
        if !accepted {
            eprintln!("[sentinel] report not delivered (colony={colony_id} kind={kind})");
            return;
        }
        // Progress re-evaluates next cycle; every other kind holds until resume.
        if kind != REPORT_PROGRESS {
            self.state().held = true;
        }
        eprintln!("[sentinel] report {kind} (colony={colony_id} esc={escalation_id})");
    }

    /// Render this evaluation, or `None` to stay parked.
    pub async fn render(&self, rctx: ReminderContext) -> Option<Reminder> {
        let signals = rctx.signals.as_ref()?;
        if !signals.awaiting_input || signals.user_stopped {
            return None;
        }
        let reason = signals.park_reason.unwrap_or(ParkReason::Unknown);
        if matches!(
            reason,
            ParkReason::UserStopped | ParkReason::ColonySuggestion | ParkReason::AwaitingQueen
        ) {
            return None;
        }

        let agent_ctx = &rctx.agent_ctx;
        let colony_id = agent_ctx.colony_id.clone().unwrap_or_default();
        let session_id = agent_ctx.session_id.clone().unwrap_or_default();
        if colony_id.is_empty() || session_id.is_empty() {
            return None;
        }

        let config = self.store.load_notifications_config(&colony_id);
        if !config.sentinel_enabled {
            eprintln!(
                "[sentinel] no-escalate (colony={colony_id}): not opted in (sentinel_enabled=false, channel={})",
                config.channel
            );
            return None;
        }

        // Per-colony idle budget overrides the global default when set.
        let budget = config
            .classify_after_seconds
            .unwrap_or_else(|| self.store.classify_after_seconds());
        if signals.idle_seconds < budget {
            eprintln!(
                "[sentinel] waiting (colony={colony_id}): idle {:.0}s < budget {:.0}s",
                signals.idle_seconds, budget
            );
            return None;
        }

        // Self-rate-limit: the ticker can poll several times per window before
        // the loop drains what we parked — evaluate at most once per window.
        let now = self.clock.now();
        {
            let mut state = self.state();
            if let Some(last) = state.last_eval_at {
                let elapsed = (now - last).num_milliseconds() as f64 / 1000.0;
                if elapsed < budget {
                    eprintln!(
                        "[sentinel] rate-limited (colony={colony_id}): last evaluated {elapsed:.0}s ago (< {budget:.0}s)"
                    );
                    return None;
                }
            }
            state.last_eval_at = Some(now);
            if state.held {
                eprintln!("[sentinel] holding (colony={colony_id}): report already out");
                return None;
            }
        }

        let park = match self.provide_park_context().await {
            Ok(park) => park,
            Err(error) => {
                eprintln!("sentinel: park-context provider failed: {error}");
                return None;
            }
        };

        // No goal AND no open tasks is the one "nothing to act on" case.
        if park.goal_text().is_empty() && park.open_tasks.is_empty() {
            eprintln!(
                "[sentinel] nothing to report (colony={colony_id}): no goal and no open tasks"
            );
            return None;
        }

        let kind = self.decide(reason, &park, agent_ctx.llm.clone()).await?;
        self.report(&colony_id, &session_id, reason, &park, &config, &kind)
            .await;

        // Only "progress" keeps the colony moving — wake the queen.
        if kind == REPORT_PROGRESS {
            let count = {
                let mut state = self.state();
                state.nudge_count += 1;
                state.nudge_count
            };
            eprintln!(
                "[sentinel] nudge (colony={colony_id} count={count} idle={:.0}s)",
                signals.idle_seconds
            );
            let mut meta = Map::new();
            meta.insert(
                "substate".to_string(),
                Value::String("sentinel_nudge".to_string()),
            );
            meta.insert("nudge_count".to_string(), Value::from(count));
            return Some(Reminder {
                body: nudge_body(&park),
                source: REMINDER_SOURCE_NAME.to_string(),
                meta,
            });
        }
        None
    }
}

impl ReminderSource for EscalationSource {
    fn name(&self) -> &str {
        REMINDER_SOURCE_NAME
    }

    fn applies_to(&self, agent_ctx: &AgentContext) -> bool {
        let is_queen = agent_ctx.is_queen_stream;
        let colony_id = agent_ctx.colony_id.as_deref().unwrap_or("");
        if !self.gate_logged.swap(true, Ordering::Relaxed) {
            let opted_in = if colony_id.is_empty() {
                false
            } else {
                self.store
                    .load_notifications_config(colony_id)
                    .sentinel_enabled
            };
            let action = if is_queen && !colony_id.is_empty() {
                "OWNS"
            } else {
                "SKIPS"
            };
            eprintln!(
                "[sentinel] applies_to: is_queen_stream={is_queen} colony_id={colony_id:?} opted_in={opted_in} (stream_id={:?}) — sentinel {action} this stream",
                agent_ctx.stream_id
            );
        }
        if !is_queen {
            return false;
        }
        !colony_id.is_empty()
    }

    fn points(&self) -> Vec<ReminderPoint> {
        vec![ReminderPoint::IdleTick]
    }

    fn tick_interval(&self) -> Option<f64> {
        Some((self.store.classify_after_seconds() / 2.0).clamp(5.0, 60.0))
    }

    fn reset(&self) {
        *self.state() = State::default();
    }

    fn render<'a>(&'a self, rctx: ReminderContext) -> BoxFuture<'a, Option<Reminder>> {
        Box::pin(async move { EscalationSource::render(self, rctx).await })
    }
}

fn question_text(park: &ParkContext) -> String {
    if !park.pending_questions.is_empty() {
        return park
            .pending_questions
            .iter()
            .take(5)
            .map(|question| {
                let value = question
                    .get("prompt")
                    .cloned()
                    .unwrap_or_else(|| Value::Object(question.clone()));
                format!("- {}", py_str(&value))
            })
            .collect::<Vec<_>>()
            .join("\n");
    }
    let text = park.last_assistant_text.trim();
    if text.is_empty() {
        "(the queen stalled with no message)".to_string()
    } else {
        truncate_chars(text, 1500).to_string()
    }
}

fn nudge_body(park: &ParkContext) -> String {
    let goal = if park.goal_text().is_empty() {
        String::new()
    } else {
        format!("Your goal: {}. ", park.goal_text())
    };
    let tasks = if park.open_tasks.is_empty() {
        "open work remains".to_string()
    } else {
        park.open_tasks
            .iter()
            .take(5)
            .cloned()
            .collect::<Vec<_>>()
            .join(", ")
    };
    let mut workers = String::new();
    if !park.running_workers.is_empty() {
        let count = park.running_workers.len();
        let plural = if count == 1 { "" } else { "s" };
        let verb = if count == 1 { "is" } else { "are" };
        workers = format!(
            " NOTE: {count} worker{plural} from an earlier fan-out {verb} still running:\n{}\nTheir results arrive as WORKER_REPORT messages — wait for those rather than re-dispatching the same tasks or summarizing the batch early.",
            format_running_workers(&park.running_workers, 8)
        );
    }
    format!(
        "{goal}You paused, but the goal is not finished — still to do: {tasks}. Continue now and keep working toward the goal autonomously. Do NOT pause to ask permission or for a progress check-in; only stop via ask_user if you genuinely cannot proceed without a human decision.{workers}"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::ManualClock;
    use crate::store::Store;
    use crate::store::test_support::manual_store;
    use chrono::{TimeZone, Utc};
    use serde_json::json;
    use std::sync::atomic::AtomicUsize;

    struct Harness {
        _dir: tempfile::TempDir,
        source: EscalationSource,
        clock: Arc<ManualClock>,
        store: Arc<Store>,
        escalated: Arc<Mutex<Vec<Map<String, Value>>>>,
        classify_calls: Arc<AtomicUsize>,
    }

    #[derive(Clone, Default)]
    struct Options {
        verdict: Option<ClassifierVerdict>,
        errored: bool,
        forbid_classify: bool,
        open_tasks: Vec<String>,
        goal: Option<String>,
        ui_attached: bool,
        disabled: bool,
        per_colony_budget: Option<f64>,
        running_workers: Vec<Map<String, Value>>,
    }

    fn verdict(value: &str, errored: bool) -> ClassifierVerdict {
        ClassifierVerdict {
            verdict: value.to_string(),
            reason: String::new(),
            errored,
        }
    }

    fn harness(options: Options) -> Harness {
        let (dir, store) = manual_store();
        let store = Arc::new(store);
        store.set_global_sentinel_block(Some(
            json!({
                "classify_after_seconds": 100.0,
                "max_nudges_before_escalate": 3,
                "escalate_when_ui_attached": false,
            })
            .as_object()
            .cloned()
            .expect("object"),
        ));
        std::fs::create_dir_all(store.home().colonies_dir().join("c1")).expect("colony");
        let mut config = json!({
            "sentinel_enabled": !options.disabled,
            "channel": "telegram",
            "target": {"chat_id": "1"},
            "allowlist": [],
        });
        if let Some(budget) = options.per_colony_budget {
            config["classify_after_seconds"] = json!(budget);
        }
        std::fs::write(
            store
                .home()
                .colonies_dir()
                .join("c1")
                .join("notifications.json"),
            serde_json::to_vec_pretty(&config).expect("json"),
        )
        .expect("write config");

        let clock = Arc::new(ManualClock::new(
            Utc.with_ymd_and_hms(2026, 1, 2, 3, 4, 5)
                .single()
                .expect("valid"),
        ));
        let tokens = Arc::new(TokenManager::new(store.home()));
        tokens.set_secret(vec![0u8; 32]);
        let escalated = Arc::new(Mutex::new(Vec::new()));
        let classify_calls = Arc::new(AtomicUsize::new(0));

        let park_goal = options.goal.clone();
        let park_tasks = options.open_tasks.clone();
        let park_workers = options.running_workers.clone();
        let provider: ParkContextProvider = Arc::new(move || {
            let park = ParkContext {
                park_reason: "turn_done".to_string(),
                goal: park_goal.clone(),
                open_tasks: park_tasks.clone(),
                last_assistant_text: "Done 200. Shall I continue?".to_string(),
                running_workers: park_workers.clone(),
                ..ParkContext::default()
            };
            Box::pin(async move { Ok(park) })
        });

        let forbidden = options.forbid_classify;
        let calls = Arc::clone(&classify_calls);
        let default_verdict = options
            .verdict
            .clone()
            .unwrap_or_else(|| verdict(crate::classifier::VERDICT_CONTINUE, options.errored));
        let classify: ClassifyFn = Arc::new(move |_park, _llm, _max| {
            let verdict = default_verdict.clone();
            let calls = Arc::clone(&calls);
            Box::pin(async move {
                calls.fetch_add(1, Ordering::Relaxed);
                assert!(!forbidden, "classifier must not be called on this path");
                verdict
            })
        });

        let sink = Arc::clone(&escalated);
        let on_escalate: OnEscalate = Arc::new(move |payload| {
            sink.lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(payload);
            true
        });
        let ui = options.ui_attached;
        let source = EscalationSource::new(EscalationSourceOptions {
            store: Arc::clone(&store),
            tokens,
            park_context_provider: Some(provider),
            on_escalate: Some(on_escalate),
            has_attached_ui: Some(Arc::new(move |_| ui)),
            classify_fn: Some(classify),
            clock: Some(clock.clone()),
            aux_max_tokens: Some(8192),
        });
        Harness {
            _dir: dir,
            source,
            clock,
            store,
            escalated,
            classify_calls,
        }
    }

    impl Harness {
        fn escalated(&self) -> Vec<Map<String, Value>> {
            self.escalated
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone()
        }

        fn calls(&self) -> usize {
            self.classify_calls.load(Ordering::Relaxed)
        }
    }

    fn context(
        reason: ParkReason,
        idle: f64,
        awaiting: bool,
        user_stopped: bool,
    ) -> ReminderContext {
        ReminderContext {
            point: Some(ReminderPoint::IdleTick),
            agent_ctx: AgentContext {
                is_queen_stream: true,
                colony_id: Some("c1".to_string()),
                session_id: Some("s1".to_string()),
                stream_id: Some("stream-1".to_string()),
                llm: None,
            },
            signals: Some(LoopSignals {
                idle_seconds: idle,
                awaiting_input: awaiting,
                park_reason: Some(reason),
                user_stopped,
            }),
        }
    }

    fn default_context() -> ReminderContext {
        context(ParkReason::TurnDone, 200.0, true, false)
    }

    // Parity: test_sentinel_escalation_source.py::test_applies_to_colony_queen
    #[test]
    fn applies_to_colony_queen_skips_worker_and_dm() {
        let harness = harness(Options {
            goal: Some("g".to_string()),
            open_tasks: vec!["t1".to_string()],
            ..Options::default()
        });
        assert!(harness.source.applies_to(&AgentContext {
            is_queen_stream: true,
            colony_id: Some("c1".to_string()),
            ..AgentContext::default()
        }));
        assert!(!harness.source.applies_to(&AgentContext {
            is_queen_stream: false,
            colony_id: Some("c1".to_string()),
            ..AgentContext::default()
        }));
        assert!(!harness.source.applies_to(&AgentContext {
            is_queen_stream: true,
            colony_id: None,
            ..AgentContext::default()
        }));
        assert_eq!(harness.source.name(), REMINDER_SOURCE_NAME);
        assert_eq!(harness.source.points(), vec![ReminderPoint::IdleTick]);
    }

    // Parity: test_sentinel_escalation_source.py::test_nudge_returns_reminder
    #[tokio::test]
    async fn nudge_returns_reminder() {
        let harness = harness(Options {
            goal: Some("enrich 1000 leads".to_string()),
            open_tasks: vec!["t1".to_string()],
            ..Options::default()
        });
        let reminder = harness
            .source
            .render(default_context())
            .await
            .expect("nudge");
        assert!(harness.escalated().is_empty());
        assert_eq!(reminder.source, REMINDER_SOURCE_NAME);
        assert_eq!(
            reminder.meta.get("substate"),
            Some(&json!("sentinel_nudge"))
        );
        assert_eq!(reminder.meta.get("nudge_count"), Some(&json!(1)));
        assert_eq!(harness.source.nudge_count(), 1);
    }

    // Parity: test_sentinel_escalation_source.py::test_nudge_surfaces_running_workers
    #[tokio::test]
    async fn nudge_surfaces_running_workers_and_omits_when_none() {
        let workers = vec![
            json!({
                "worker_id": "w1",
                "status": "running",
                "task": "scrape influencer A",
                "elapsed_seconds": 750,
            })
            .as_object()
            .cloned()
            .expect("object"),
        ];
        let with_workers = harness(Options {
            goal: Some("enrich 1000 leads".to_string()),
            open_tasks: vec!["t1".to_string()],
            running_workers: workers,
            ..Options::default()
        });
        let reminder = with_workers
            .source
            .render(default_context())
            .await
            .expect("nudge");
        let lower = reminder.body.to_lowercase();
        for expected in ["w1", "still running", "12m", "worker_report", "wait"] {
            assert!(
                lower.contains(expected),
                "missing {expected}: {}",
                reminder.body
            );
        }

        let plain = harness(Options {
            goal: Some("g".to_string()),
            open_tasks: vec!["t1".to_string()],
            ..Options::default()
        });
        let reminder = plain.source.render(default_context()).await.expect("nudge");
        assert!(!reminder.body.to_lowercase().contains("still running"));
    }

    // Parity: test_sentinel_escalation_source.py::test_escalate_side_effect_and_none
    #[tokio::test]
    async fn escalate_side_effect_and_none() {
        let harness = harness(Options {
            verdict: Some(verdict("needs_human", false)),
            goal: Some("enrich 1000 leads".to_string()),
            open_tasks: vec!["t1".to_string()],
            ..Options::default()
        });
        assert!(harness.source.render(default_context()).await.is_none());
        let escalated = harness.escalated();
        assert_eq!(escalated.len(), 1);
        assert_eq!(escalated[0].get("colony_id"), Some(&json!("c1")));
        assert_eq!(escalated[0].get("session_id"), Some(&json!("s1")));
        assert!(
            escalated[0]
                .get("correlation_token")
                .and_then(Value::as_str)
                .is_some_and(|token| !token.is_empty())
        );
        assert!(
            escalated[0]
                .get("question_text")
                .and_then(Value::as_str)
                .is_some_and(|text| text.to_lowercase().contains("continue"))
        );
        assert_eq!(escalated[0].get("kind"), Some(&json!("blocker")));
        assert!(harness.source.is_held());
    }

    // Parity: test_sentinel_escalation_source.py::test_escalate_suppressed_when_ui_attached
    #[tokio::test]
    async fn escalate_suppressed_when_ui_attached() {
        let harness = harness(Options {
            verdict: Some(verdict("needs_human", false)),
            goal: Some("g".to_string()),
            open_tasks: vec!["t1".to_string()],
            ui_attached: true,
            ..Options::default()
        });
        assert!(harness.source.render(default_context()).await.is_none());
        assert!(harness.escalated().is_empty());
    }

    // Parity: test_sentinel_escalation_source.py::test_per_colony_budget_overrides_global
    #[tokio::test]
    async fn per_colony_budget_overrides_global() {
        let harness = harness(Options {
            verdict: Some(verdict("needs_human", false)),
            goal: Some("g".to_string()),
            open_tasks: vec!["t1".to_string()],
            per_colony_budget: Some(500.0),
            ..Options::default()
        });
        assert!(harness.source.render(default_context()).await.is_none());
        assert!(harness.escalated().is_empty());
        assert_eq!(harness.source.nudge_count(), 0);
    }

    // Parity: test_sentinel_escalation_source.py::test_broken_park_escalates_without_classifier
    #[tokio::test]
    async fn broken_park_escalates_without_classifier() {
        let harness = harness(Options {
            forbid_classify: true,
            goal: Some("g".to_string()),
            open_tasks: vec!["t1".to_string()],
            ..Options::default()
        });
        assert!(
            harness
                .source
                .render(context(ParkReason::LlmError, 200.0, true, false))
                .await
                .is_none()
        );
        let escalated = harness.escalated();
        assert_eq!(escalated.len(), 1);
        assert_eq!(escalated[0].get("kind"), Some(&json!("blocker")));
        assert_eq!(harness.calls(), 0);
    }

    // Parity: test_sentinel_escalation_source.py::test_nudge_budget_escalates_as_heartbeat
    #[tokio::test]
    async fn nudge_budget_escalates_as_heartbeat() {
        let harness = harness(Options {
            forbid_classify: true,
            goal: Some("g".to_string()),
            open_tasks: vec!["t1".to_string()],
            ..Options::default()
        });
        harness.source.state().nudge_count = 3;
        assert!(harness.source.render(default_context()).await.is_none());
        let escalated = harness.escalated();
        assert_eq!(escalated.len(), 1);
        assert_eq!(escalated[0].get("kind"), Some(&json!("heartbeat")));
    }

    // Parity: test_sentinel_escalation_source.py::test_no_goal_and_no_tasks_does_nothing
    #[tokio::test]
    async fn no_goal_and_no_tasks_does_nothing() {
        let harness = harness(Options {
            verdict: Some(verdict("needs_human", false)),
            ..Options::default()
        });
        assert!(harness.source.render(default_context()).await.is_none());
        assert!(harness.escalated().is_empty());
        assert_eq!(harness.source.nudge_count(), 0);
    }

    // Parity: test_sentinel_escalation_source.py::test_goal_without_open_tasks_still_acts
    #[tokio::test]
    async fn goal_without_open_tasks_still_acts() {
        let harness = harness(Options {
            verdict: Some(verdict("needs_human", false)),
            goal: Some("enrich 1000 leads".to_string()),
            ..Options::default()
        });
        assert!(harness.source.render(default_context()).await.is_none());
        assert_eq!(harness.escalated().len(), 1);
    }

    // Parity: test_sentinel_escalation_source.py::test_classifier_error_does_not_nudge
    #[tokio::test]
    async fn classifier_error_does_not_nudge_twice() {
        let harness = harness(Options {
            verdict: Some(verdict("continue", true)),
            goal: Some("g".to_string()),
            open_tasks: vec!["t1".to_string()],
            ..Options::default()
        });
        assert!(harness.source.render(default_context()).await.is_none());
        assert!(harness.escalated().is_empty());
        assert_eq!(harness.source.nudge_count(), 0);
        assert!(!harness.source.is_held());
        harness.clock.advance(200.0);
        assert!(harness.source.render(default_context()).await.is_none());
        assert!(harness.escalated().is_empty());
    }

    // Parity: test_sentinel_escalation_source.py::test_loop_breaker_stops_nudging_done_queen
    #[tokio::test]
    async fn loop_breaker_stops_nudging_done_queen() {
        let harness = harness(Options {
            goal: Some("g".to_string()),
            ..Options::default()
        });
        assert!(harness.source.render(default_context()).await.is_some());
        assert_eq!(harness.source.nudge_count(), 1);
        harness.clock.advance(200.0);
        assert!(harness.source.render(default_context()).await.is_none());
        let escalated = harness.escalated();
        assert_eq!(escalated.len(), 1);
        assert_eq!(escalated[0].get("kind"), Some(&json!("heartbeat")));
        assert!(harness.source.is_held());
    }

    // Parity: test_sentinel_escalation_source.py::test_loop_breaker_does_not_fire_with_open_tasks
    #[tokio::test]
    async fn loop_breaker_does_not_fire_with_open_tasks() {
        let harness = harness(Options {
            goal: Some("g".to_string()),
            open_tasks: vec!["t1".to_string()],
            ..Options::default()
        });
        assert!(harness.source.render(default_context()).await.is_some());
        harness.clock.advance(200.0);
        assert!(harness.source.render(default_context()).await.is_some());
        assert_eq!(harness.source.nudge_count(), 2);
        assert!(harness.escalated().is_empty());
    }

    // Parity: test_sentinel_escalation_source.py::test_done_reports_completion
    #[tokio::test]
    async fn done_reports_completion() {
        let harness = harness(Options {
            verdict: Some(verdict("done", false)),
            goal: Some("g".to_string()),
            ..Options::default()
        });
        assert!(harness.source.render(default_context()).await.is_none());
        let escalated = harness.escalated();
        assert_eq!(escalated.len(), 1);
        assert_eq!(escalated[0].get("kind"), Some(&json!("done")));
    }

    // Parity: test_sentinel_escalation_source.py::test_disabled_per_colony
    #[tokio::test]
    async fn disabled_per_colony() {
        let harness = harness(Options {
            verdict: Some(verdict("needs_human", false)),
            goal: Some("g".to_string()),
            open_tasks: vec!["t1".to_string()],
            disabled: true,
            ..Options::default()
        });
        assert!(harness.source.render(default_context()).await.is_none());
        assert!(harness.escalated().is_empty());
    }

    // Parity: test_sentinel_escalation_source.py::test_under_budget_does_nothing
    #[tokio::test]
    async fn under_budget_does_nothing() {
        let harness = harness(Options {
            verdict: Some(verdict("needs_human", false)),
            goal: Some("g".to_string()),
            open_tasks: vec!["t1".to_string()],
            ..Options::default()
        });
        assert!(
            harness
                .source
                .render(context(ParkReason::TurnDone, 10.0, true, false))
                .await
                .is_none()
        );
        assert!(harness.escalated().is_empty());
    }

    // Parity: test_sentinel_escalation_source.py::test_sacred_parks_skipped
    #[tokio::test]
    async fn sacred_parks_skipped() {
        for reason in [
            ParkReason::UserStopped,
            ParkReason::ColonySuggestion,
            ParkReason::AwaitingQueen,
        ] {
            let harness = harness(Options {
                verdict: Some(verdict("needs_human", false)),
                goal: Some("g".to_string()),
                open_tasks: vec!["t1".to_string()],
                ..Options::default()
            });
            assert!(
                harness
                    .source
                    .render(context(reason, 200.0, true, false))
                    .await
                    .is_none()
            );
            assert!(harness.escalated().is_empty(), "{reason:?}");
        }
    }

    // Parity: test_sentinel_escalation_source.py::test_user_stopped_flag_skipped
    #[tokio::test]
    async fn user_stopped_flag_skipped() {
        let harness = harness(Options {
            verdict: Some(verdict("needs_human", false)),
            goal: Some("g".to_string()),
            open_tasks: vec!["t1".to_string()],
            ..Options::default()
        });
        assert!(
            harness
                .source
                .render(context(ParkReason::TurnDone, 200.0, true, true))
                .await
                .is_none()
        );
        assert!(harness.escalated().is_empty());
    }

    // Parity: test_sentinel_escalation_source.py::test_escalate_dedups_until_reset
    #[tokio::test]
    async fn escalate_dedups_until_reset() {
        let harness = harness(Options {
            verdict: Some(verdict("needs_human", false)),
            goal: Some("g".to_string()),
            open_tasks: vec!["t1".to_string()],
            ..Options::default()
        });
        assert!(harness.source.render(default_context()).await.is_none());
        assert_eq!(harness.escalated().len(), 1);
        harness.clock.advance(1000.0);
        assert!(harness.source.render(default_context()).await.is_none());
        assert_eq!(harness.escalated().len(), 1);
        harness.source.reset();
        harness.clock.advance(1000.0);
        assert!(harness.source.render(default_context()).await.is_none());
        assert_eq!(harness.escalated().len(), 2);
    }

    // Parity: test_sentinel_escalation_source.py::test_rate_limited_within_window
    #[tokio::test]
    async fn rate_limited_within_window() {
        let harness = harness(Options {
            goal: Some("g".to_string()),
            open_tasks: vec!["t1".to_string()],
            ..Options::default()
        });
        assert!(harness.source.render(default_context()).await.is_some());
        assert_eq!(harness.source.nudge_count(), 1);
        harness.clock.advance(50.0);
        assert!(harness.source.render(default_context()).await.is_none());
        assert_eq!(harness.source.nudge_count(), 1);
        harness.clock.advance(100.0);
        assert!(harness.source.render(default_context()).await.is_some());
        assert_eq!(harness.source.nudge_count(), 2);
    }

    // Parity: test_sentinel_escalation_source.py::test_escalates_after_max_nudges
    #[tokio::test]
    async fn escalates_after_max_nudges() {
        let harness = harness(Options {
            goal: Some("g".to_string()),
            open_tasks: vec!["t1".to_string()],
            ..Options::default()
        });
        for index in 0..3 {
            assert!(
                harness.source.render(default_context()).await.is_some(),
                "nudge {} expected",
                index + 1
            );
            harness.clock.advance(200.0);
        }
        assert!(harness.source.render(default_context()).await.is_none());
        assert_eq!(harness.escalated().len(), 1);
    }

    // Parity: escalation_source.py::EscalationSource tick_interval
    #[test]
    fn tick_interval_clamped_to_five_to_sixty_seconds() {
        let harness = harness(Options {
            goal: Some("g".to_string()),
            ..Options::default()
        });
        assert_eq!(harness.source.tick_interval(), Some(50.0));
        harness.store.set_global_sentinel_block(Some(
            json!({"classify_after_seconds": 1.0})
                .as_object()
                .cloned()
                .expect("object"),
        ));
        assert_eq!(harness.source.tick_interval(), Some(5.0));
        harness.store.set_global_sentinel_block(Some(
            json!({"classify_after_seconds": 1000.0})
                .as_object()
                .cloned()
                .expect("object"),
        ));
        assert_eq!(harness.source.tick_interval(), Some(60.0));
    }

    // Parity-exempt: escalation_source.py::_report has no Python test for the
    // channel split; progress is Inbox-feed-only, yet it still nudges.
    #[tokio::test]
    async fn progress_report_is_hive_only_but_still_nudges() {
        let telegram = harness(Options {
            goal: Some("g".to_string()),
            open_tasks: vec!["t1".to_string()],
            ..Options::default()
        });
        assert!(telegram.source.render(default_context()).await.is_some());
        assert!(telegram.escalated().is_empty());

        let hive = harness(Options {
            goal: Some("g".to_string()),
            open_tasks: vec!["t1".to_string()],
            ..Options::default()
        });
        std::fs::write(
            hive.store
                .home()
                .colonies_dir()
                .join("c1")
                .join("notifications.json"),
            serde_json::to_vec(&json!({
                "sentinel_enabled": true,
                "channel": "hive",
                "target": {},
                "allowlist": [],
            }))
            .expect("json"),
        )
        .expect("write");
        assert!(hive.source.render(default_context()).await.is_some());
        let escalated = hive.escalated();
        assert_eq!(escalated.len(), 1);
        assert_eq!(escalated[0].get("kind"), Some(&json!("progress")));
    }

    // Parity-exempt: escalation_source.py::_report dedup has no Python test for
    // identical consecutive progress reports.
    #[tokio::test]
    async fn identical_consecutive_reports_collapse() {
        let harness = harness(Options {
            goal: Some("g".to_string()),
            open_tasks: vec!["t1".to_string()],
            ..Options::default()
        });
        std::fs::write(
            harness
                .store
                .home()
                .colonies_dir()
                .join("c1")
                .join("notifications.json"),
            serde_json::to_vec(&json!({
                "sentinel_enabled": true,
                "channel": "hive",
                "target": {},
                "allowlist": [],
            }))
            .expect("json"),
        )
        .expect("write");
        assert!(harness.source.render(default_context()).await.is_some());
        harness.clock.advance(200.0);
        assert!(harness.source.render(default_context()).await.is_some());
        assert_eq!(harness.escalated().len(), 1);
        assert_eq!(harness.source.nudge_count(), 2);
    }

    #[tokio::test]
    async fn park_context_provider_failure_is_silent() {
        let harness = harness(Options {
            goal: Some("g".to_string()),
            open_tasks: vec!["t1".to_string()],
            ..Options::default()
        });
        let failing = EscalationSource::new(EscalationSourceOptions {
            store: Arc::clone(&harness.store),
            tokens: Arc::new(TokenManager::new(harness.store.home())),
            park_context_provider: Some(Arc::new(|| Box::pin(async { Err("boom".to_string()) }))),
            on_escalate: Some(Arc::new(|_| true)),
            has_attached_ui: None,
            classify_fn: None,
            clock: Some(harness.clock.clone()),
            aux_max_tokens: Some(8192),
        });
        assert!(failing.render(default_context()).await.is_none());
    }

    #[test]
    fn park_reason_parsing_and_broken_set() {
        assert_eq!(ParkReason::parse("ask_user"), ParkReason::AskUser);
        assert_eq!(ParkReason::parse("turn_done"), ParkReason::TurnDone);
        assert_eq!(ParkReason::parse("bogus"), ParkReason::Unknown);
        assert!(ParkReason::LlmError.is_broken());
        assert!(ParkReason::DoomLoop.is_broken());
        assert!(!ParkReason::TurnDone.is_broken());
        assert_eq!(ParkReason::AwaitingQueen.as_str(), "awaiting_queen");
        assert_eq!(source_name(), REMINDER_SOURCE_NAME);
    }

    #[test]
    fn question_text_and_nudge_body_cover_pending_and_empty() {
        let mut park = ParkContext::default();
        assert_eq!(question_text(&park), "(the queen stalled with no message)");
        park.last_assistant_text = "  hello  ".to_string();
        assert_eq!(question_text(&park), "hello");
        park.pending_questions = vec![
            json!({"prompt": "first"})
                .as_object()
                .cloned()
                .expect("object"),
            json!({"prompt": "second"})
                .as_object()
                .cloned()
                .expect("object"),
        ];
        assert_eq!(question_text(&park), "- first\n- second");
        park.open_tasks = vec!["a".to_string(), "b".to_string()];
        let body = nudge_body(&park);
        assert!(body.contains("still to do: a, b"));
        park.goal = Some("goal".to_string());
        assert!(nudge_body(&park).starts_with("Your goal: goal. "));
    }
}
