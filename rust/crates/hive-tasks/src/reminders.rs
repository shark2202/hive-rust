//! Task-system reminders.
//!
//! Trace: GAP-01 / RT-05. Upstream: `framework/tasks/reminders.py`. Go
//! reference: `go_hive/go-hive/internal/tasks/reminders.go`. Contracts: the
//! five lifecycle [`ReminderPoint`]s, the `reminder_state.json` document shape
//! (field names/order/defaults) and the verbatim drift-nudge text.
//!
//! Two payloads, two cadences:
//!
//! * **Snapshot** — the current task list, so the model always sees fresh task
//!   state. Cheap; re-shown only when the list changed since the model last saw
//!   it, or on a slow heartbeat.
//! * **Drift nudge** — prose steering. Rate-limited; fires when the agent has
//!   open tasks but stopped updating them, or has gone many turns without ever
//!   creating a task.
//!
//! Policy (thresholds, cooldown, message text, counters) lives here. This
//! module is the policy + evaluation half of upstream's `TaskReminderSource`;
//! the `ReminderHub`/`ReminderSource` trait adapter lives in `hive-agentloop`,
//! which depends on this crate (the reverse dependency would be a cycle), so
//! [`ReminderPoint`] here names the five task-lifecycle points directly.
//!
//! The counter ([`ReminderState`]) is persisted to `reminder_state.json`
//! beside the session's task list, so drift counts and the per-session nudge
//! cap survive a session restart rather than silently resetting.
//!
//! Parity-exempt deviations (behaviour unchanged for valid data):
//! * the store read is total in Rust (`TaskStore` returns an empty list for a
//!   missing/corrupt document), so [`read_records`] cannot report failure the
//!   way upstream's `_read_records` returns `None`; an unreadable list simply
//!   reads as empty;
//! * SHA-1 is a small in-tree FIPS 180-4 implementation because the workspace
//!   dependency set has no hash crate; [`fingerprint_tasks`] stays
//!   byte-for-byte compatible with `hashlib.sha1(...).hexdigest()[:12]`.

use std::fmt::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::TaskError;
use crate::models::{TaskRecord, TaskStatus};
use crate::store::{TaskStore, session_storage_dir};

/// Filename of the per-session reminder counter document.
///
/// Parity: `reminders.py::STATE_FILENAME`.
pub const STATE_FILENAME: &str = "reminder_state.json";

// ---------------------------------------------------------------------------
// Task-tool taxonomy
// ---------------------------------------------------------------------------

/// Canonical session task tool: create one or more tasks.
pub const TASK_CREATE: &str = "task_create";
/// Canonical session task tool: mutate a task.
pub const TASK_UPDATE: &str = "task_update";
/// Canonical session task tool: read the list.
pub const TASK_LIST: &str = "task_list";
/// Canonical session task tool: read one task.
pub const TASK_GET: &str = "task_get";

/// Mutating task tools — they change task state.
///
/// Parity: `tasks/tools/names.py::TASK_WRITE_TOOLS`.
pub const TASK_WRITE_TOOLS: [&str; 2] = [TASK_CREATE, TASK_UPDATE];
/// Every task tool, reads included.
///
/// Parity: `tasks/tools/names.py::ALL_TASK_TOOLS`.
pub const ALL_TASK_TOOLS: [&str; 4] = [TASK_CREATE, TASK_UPDATE, TASK_LIST, TASK_GET];

fn is_task_write_tool(name: &str) -> bool {
    TASK_WRITE_TOOLS.contains(&name)
}

fn is_task_tool(name: &str) -> bool {
    ALL_TASK_TOOLS.contains(&name)
}

/// True when the turn recorded task progress — i.e. it called a mutating task
/// tool (`task_create` / `task_update`).
///
/// This is the *write* signal: it sets `task_tool_ever_used` and always resets
/// the staleness counter. Read-only task tools also reset the counter once
/// tracking has begun, but through the separate `touched_tasks` path in
/// [`ReminderState::on_turn`].
///
/// Parity: `reminders.py::is_task_turn`.
pub fn is_task_turn<I, S>(tool_names: I) -> bool
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    tool_names
        .into_iter()
        .any(|name| is_task_write_tool(name.as_ref()))
}

// ---------------------------------------------------------------------------
// Environment-tuned policy constants
// ---------------------------------------------------------------------------

/// `int(os.environ.get(name, str(default)))` semantics: surrounding whitespace
/// and single digit-group underscores are accepted; anything else falls back
/// to `default`.
fn parse_python_int(raw: &str) -> Option<i64> {
    let trimmed = raw.trim();
    let (negative, digits) = match trimmed.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, trimmed.strip_prefix('+').unwrap_or(trimmed)),
    };
    if digits.is_empty() {
        return None;
    }
    let bytes = digits.as_bytes();
    let mut cleaned = String::with_capacity(digits.len() + 1);
    if negative {
        cleaned.push('-');
    }
    let mut previous_underscore = false;
    for (index, byte) in bytes.iter().enumerate() {
        if *byte == b'_' {
            // A single underscore may separate digit groups only.
            if index == 0 || index + 1 == bytes.len() || previous_underscore {
                return None;
            }
            previous_underscore = true;
        } else if byte.is_ascii_digit() {
            previous_underscore = false;
            cleaned.push(*byte as char);
        } else {
            return None;
        }
    }
    cleaned.parse::<i64>().ok()
}

fn env_i64(name: &str, default: i64) -> i64 {
    match std::env::var(name) {
        Ok(raw) => parse_python_int(&raw).unwrap_or(default),
        Err(_) => default,
    }
}

/// Turns since the last task write (with open tasks) before a "stale tracking"
/// nudge. `HIVE_TASK_REMINDER_TURNS`, default 10.
pub static REMINDER_THRESHOLD_TURNS: LazyLock<i64> =
    LazyLock::new(|| env_i64("HIVE_TASK_REMINDER_TURNS", 10));
/// Turns before nagging an agent that never created a single task.
/// `HIVE_TASK_UNTRACKED_TURNS`, default 5.
pub static UNTRACKED_TURNS: LazyLock<i64> =
    LazyLock::new(|| env_i64("HIVE_TASK_UNTRACKED_TURNS", 5));
/// Turns between drift nudges at the normal cadence.
/// `HIVE_TASK_REMINDER_COOLDOWN`, default 10.
pub static REMINDER_COOLDOWN_TURNS: LazyLock<i64> =
    LazyLock::new(|| env_i64("HIVE_TASK_REMINDER_COOLDOWN", 10));
/// Soft cap on consecutive ignored nudges before the back-off engages.
/// `HIVE_TASK_REMINDER_SOFT_CAP`, default 2.
pub static DRIFT_SOFT_CAP: LazyLock<i64> =
    LazyLock::new(|| env_i64("HIVE_TASK_REMINDER_SOFT_CAP", 2));
/// Multiplier applied to every drift gate past the soft cap.
/// `HIVE_TASK_REMINDER_BACKOFF`, default 2.
pub static DRIFT_BACKOFF_FACTOR: LazyLock<i64> =
    LazyLock::new(|| env_i64("HIVE_TASK_REMINDER_BACKOFF", 2));
/// No reminder of any kind in the first few turns of a session.
/// `HIVE_TASK_REMINDER_WARMUP`, default 4.
pub static REMINDER_WARMUP_TURNS: LazyLock<i64> =
    LazyLock::new(|| env_i64("HIVE_TASK_REMINDER_WARMUP", 4));
/// Re-show the snapshot even when the list is unchanged, every N turns.
/// `HIVE_TASK_SNAPSHOT_HEARTBEAT`, default 12.
pub static SNAPSHOT_HEARTBEAT_TURNS: LazyLock<i64> =
    LazyLock::new(|| env_i64("HIVE_TASK_SNAPSHOT_HEARTBEAT", 12));
/// Safety valve on snapshot volume (each one persists in the transcript).
/// `HIVE_TASK_SNAPSHOT_MAX`, default 40.
pub static MAX_SNAPSHOTS: LazyLock<i64> = LazyLock::new(|| env_i64("HIVE_TASK_SNAPSHOT_MAX", 40));
/// Cap on lines in the snapshot listing.
/// `HIVE_TASK_SNAPSHOT_ITEMS`, default 12.
pub static SNAPSHOT_MAX_ITEMS: LazyLock<i64> =
    LazyLock::new(|| env_i64("HIVE_TASK_SNAPSHOT_ITEMS", 12));
/// More than this many completed tasks still on the plan triggers a cleanup
/// nudge. `HIVE_TASK_COMPLETED_CLEANUP`, default 20.
pub static COMPLETED_CLEANUP_THRESHOLD: LazyLock<i64> =
    LazyLock::new(|| env_i64("HIVE_TASK_COMPLETED_CLEANUP", 20));

// ---------------------------------------------------------------------------
// Reminder points
// ---------------------------------------------------------------------------

/// The five task-lifecycle points the task source fires at.
///
/// Parity: the subset of `agent_loop/reminders.py::ReminderPoint` that
/// `TaskReminderSource.points()` declares — `SESSION_START`,
/// `USER_PROMPT_SUBMIT`, `POST_TOOL_USE`, `POST_COMPACT`, `STOP`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReminderPoint {
    SessionStart,
    UserPromptSubmit,
    PostToolUse,
    PostCompact,
    Stop,
}

/// The drift-nudge kind.
///
/// Parity: the string returned by `reminders.py::ReminderState.drift_trigger`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DriftKind {
    /// Work is happening but no task was ever created.
    Untracked,
    /// Tasks are open but the tools have not been used for several turns.
    Stale,
    /// Tracking began and every task is complete.
    AllDone,
    /// More than [`COMPLETED_CLEANUP_THRESHOLD`] completed tasks are piled up.
    TooManyCompleted,
}

impl DriftKind {
    /// The upstream string discriminator.
    pub fn as_str(self) -> &'static str {
        match self {
            DriftKind::Untracked => "untracked",
            DriftKind::Stale => "stale",
            DriftKind::AllDone => "all_done",
            DriftKind::TooManyCompleted => "too_many_completed",
        }
    }
}

impl fmt::Display for DriftKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

// ---------------------------------------------------------------------------
// ReminderState
// ---------------------------------------------------------------------------

/// Per-loop reminder bookkeeping.
///
/// `on_turn` is the single per-turn mutation point — call it exactly once per
/// outer turn. The decision helpers (`drift_trigger` / `snapshot_due`) are pure
/// reads; the `note_*` methods record what was injected.
///
/// Field order matches the upstream dataclass so `reminder_state.json` is
/// byte-compatible with `json.dumps(asdict(state), indent=2)`.
///
/// Parity: `reminders.py::ReminderState`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ReminderState {
    pub turns_total: i64,
    /// Turns since the last task write. Until the agent ever writes a task this
    /// just counts up from 0, so the same field backs both the "untracked" and
    /// "stale" triggers.
    pub turns_since_task_op: i64,
    pub task_tool_ever_used: bool,
    /// Starts high so the cooldown never blocks the first reminder.
    pub turns_since_last_reminder: i64,
    pub drift_reminders_sent: i64,
    pub turns_since_snapshot: i64,
    pub snapshots_sent: i64,
    pub last_snapshot_fingerprint: Option<String>,
}

impl Default for ReminderState {
    fn default() -> Self {
        Self {
            turns_total: 0,
            turns_since_task_op: 0,
            task_tool_ever_used: false,
            turns_since_last_reminder: 1_000_000,
            drift_reminders_sent: 0,
            turns_since_snapshot: 1_000_000,
            snapshots_sent: 0,
            last_snapshot_fingerprint: None,
        }
    }
}

impl ReminderState {
    /// Advance per-turn counters. Call once per outer turn.
    ///
    /// A write (`is_task_turn`) sets `task_tool_ever_used` and always resets the
    /// staleness counter and the soft-cap back-off. A read (`touched_tasks`)
    /// resets the counter only once tracking has begun — before the first write
    /// a read does NOT reset, so the "untracked" nudge still fires.
    ///
    /// Parity: `reminders.py::ReminderState.on_turn`.
    pub fn on_turn(&mut self, is_task_turn: bool, touched_tasks: bool) {
        self.turns_total = self.turns_total.saturating_add(1);
        self.turns_since_last_reminder = self.turns_since_last_reminder.saturating_add(1);
        self.turns_since_snapshot = self.turns_since_snapshot.saturating_add(1);
        if is_task_turn {
            self.task_tool_ever_used = true;
            self.turns_since_task_op = 0;
            // Re-engaging lifts the soft-cap back-off — the cap counts
            // consecutive *ignored* nudges, not lifetime ones.
            self.drift_reminders_sent = 0;
        } else if touched_tasks && self.task_tool_ever_used {
            self.turns_since_task_op = 0;
        } else {
            self.turns_since_task_op = self.turns_since_task_op.saturating_add(1);
        }
    }

    /// Return the drift-nudge kind, or `None`.
    ///
    /// Honors warm-up, cooldown and the soft-cap back-off. Past the soft cap
    /// every turn gate is multiplied by [`DRIFT_BACKOFF_FACTOR`] so an
    /// unresponsive agent is nagged at a slower cadence instead of silenced; a
    /// task write resets `drift_reminders_sent`, lifting the back-off.
    ///
    /// `too_many_completed` is checked first and is not staleness-gated.
    /// `all_done` fires after tracking began with no open task, but not on the
    /// completing write turn (`turns_since_task_op >= 1`).
    ///
    /// Parity: `reminders.py::ReminderState.drift_trigger`.
    pub fn drift_trigger(
        &self,
        open_task_count: i64,
        completed_task_count: i64,
    ) -> Option<DriftKind> {
        if self.turns_total < *REMINDER_WARMUP_TURNS {
            return None;
        }
        let backoff = if self.drift_reminders_sent >= *DRIFT_SOFT_CAP {
            *DRIFT_BACKOFF_FACTOR
        } else {
            1
        };
        if self.turns_since_last_reminder < (*REMINDER_COOLDOWN_TURNS).saturating_mul(backoff) {
            return None;
        }
        if completed_task_count > *COMPLETED_CLEANUP_THRESHOLD {
            return Some(DriftKind::TooManyCompleted);
        }
        if !self.task_tool_ever_used
            && self.turns_since_task_op >= (*UNTRACKED_TURNS).saturating_mul(backoff)
        {
            return Some(DriftKind::Untracked);
        }
        if self.task_tool_ever_used && open_task_count == 0 && self.turns_since_task_op >= 1 {
            return Some(DriftKind::AllDone);
        }
        if open_task_count > 0
            && self.turns_since_task_op >= (*REMINDER_THRESHOLD_TURNS).saturating_mul(backoff)
        {
            return Some(DriftKind::Stale);
        }
        None
    }

    /// True when the tool-result tail should carry a task snapshot.
    ///
    /// `ignore_fingerprint` drops the "list changed" trigger and leaves only the
    /// slow heartbeat — used when the change was self-induced.
    ///
    /// Parity: `reminders.py::ReminderState.snapshot_due`.
    pub fn snapshot_due(
        &self,
        fingerprint: &str,
        has_tasks: bool,
        ignore_fingerprint: bool,
    ) -> bool {
        if !has_tasks {
            return false;
        }
        if self.turns_total < *REMINDER_WARMUP_TURNS {
            return false;
        }
        if self.snapshots_sent >= *MAX_SNAPSHOTS {
            return false;
        }
        if !ignore_fingerprint && self.last_snapshot_fingerprint.as_deref() != Some(fingerprint) {
            return true;
        }
        self.turns_since_snapshot >= *SNAPSHOT_HEARTBEAT_TURNS
    }

    pub fn note_drift_sent(&mut self) {
        self.turns_since_last_reminder = 0;
        self.drift_reminders_sent = self.drift_reminders_sent.saturating_add(1);
    }

    pub fn note_snapshot_shown(&mut self, fingerprint: &str) {
        self.turns_since_snapshot = 0;
        self.snapshots_sent = self.snapshots_sent.saturating_add(1);
        self.last_snapshot_fingerprint = Some(fingerprint.to_string());
    }

    /// The persisted form, with upstream field names and order, including an
    /// explicit `null` for `last_snapshot_fingerprint`.
    pub fn to_dict(&self) -> Value {
        json!({
            "turns_total": self.turns_total,
            "turns_since_task_op": self.turns_since_task_op,
            "task_tool_ever_used": self.task_tool_ever_used,
            "turns_since_last_reminder": self.turns_since_last_reminder,
            "drift_reminders_sent": self.drift_reminders_sent,
            "turns_since_snapshot": self.turns_since_snapshot,
            "snapshots_sent": self.snapshots_sent,
            "last_snapshot_fingerprint": self.last_snapshot_fingerprint.as_deref(),
        })
    }

    /// Rebuild from a persisted JSON object, tolerating added/removed fields.
    ///
    /// Missing or type-mismatched fields keep their defaults (the Go reference
    /// does the same); a non-object returns `None` like a failed `json.loads`
    /// plus dataclass construction upstream.
    ///
    /// Parity: `reminders.py::ReminderState.from_dict`.
    pub fn from_dict(dict: &Value) -> Option<Self> {
        let object = dict.as_object()?;
        let mut state = Self::default();
        if let Some(value) = object.get("turns_total") {
            state.turns_total = value_as_i64(value, state.turns_total);
        }
        if let Some(value) = object.get("turns_since_task_op") {
            state.turns_since_task_op = value_as_i64(value, state.turns_since_task_op);
        }
        if let Some(value) = object.get("task_tool_ever_used") {
            state.task_tool_ever_used = value.as_bool().unwrap_or(state.task_tool_ever_used);
        }
        if let Some(value) = object.get("turns_since_last_reminder") {
            state.turns_since_last_reminder = value_as_i64(value, state.turns_since_last_reminder);
        }
        if let Some(value) = object.get("drift_reminders_sent") {
            state.drift_reminders_sent = value_as_i64(value, state.drift_reminders_sent);
        }
        if let Some(value) = object.get("turns_since_snapshot") {
            state.turns_since_snapshot = value_as_i64(value, state.turns_since_snapshot);
        }
        if let Some(value) = object.get("snapshots_sent") {
            state.snapshots_sent = value_as_i64(value, state.snapshots_sent);
        }
        if let Some(value) = object.get("last_snapshot_fingerprint") {
            match value {
                Value::Null => state.last_snapshot_fingerprint = None,
                Value::String(text) => state.last_snapshot_fingerprint = Some(text.clone()),
                _ => {}
            }
        }
        Some(state)
    }
}

fn value_as_i64(value: &Value, default: i64) -> i64 {
    if let Some(integer) = value.as_i64() {
        return integer;
    }
    value.as_f64().map_or(default, |float| float as i64)
}

// ---------------------------------------------------------------------------
// Fingerprint
// ---------------------------------------------------------------------------

fn sha1_hex(data: &[u8]) -> String {
    let mut state: [u32; 5] = [
        0x6745_2301,
        0xefcd_ab89,
        0x98ba_dcfe,
        0x1032_5476,
        0xc3d2_e1f0,
    ];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut message = data.to_vec();
    message.push(0x80);
    while message.len() % 64 != 56 {
        message.push(0);
    }
    message.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in message.chunks_exact(64) {
        let mut words = [0u32; 80];
        for (index, word) in chunk.chunks_exact(4).enumerate() {
            words[index] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for index in 16..80 {
            words[index] =
                (words[index - 3] ^ words[index - 8] ^ words[index - 14] ^ words[index - 16])
                    .rotate_left(1);
        }

        let mut a = state[0];
        let mut b = state[1];
        let mut c = state[2];
        let mut d = state[3];
        let mut e = state[4];
        for (index, word) in words.iter().enumerate() {
            let (f, k) = match index {
                0..=19 => ((b & c) | ((!b) & d), 0x5a82_7999),
                20..=39 => (b ^ c ^ d, 0x6ed9_eba1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8f1b_bcdc),
                _ => (b ^ c ^ d, 0xca62_c1d6),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(*word);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        state[0] = state[0].wrapping_add(a);
        state[1] = state[1].wrapping_add(b);
        state[2] = state[2].wrapping_add(c);
        state[3] = state[3].wrapping_add(d);
        state[4] = state[4].wrapping_add(e);
    }

    let mut out = String::with_capacity(40);
    for word in state {
        // INFALLIBLE: writing to a String cannot fail.
        let _ = write!(out, "{word:08x}");
    }
    out
}

/// Stable short hash of the task list's user-visible state.
///
/// Changes whenever a task is added, removed, renamed, or changes status —
/// exactly when the model should be re-shown the snapshot. Sorting is stable by
/// id, mirroring `sorted(records, key=lambda r: r.id)`.
///
/// Parity: `reminders.py::fingerprint_tasks`.
pub fn fingerprint_tasks(records: &[TaskRecord]) -> String {
    let mut ordered: Vec<&TaskRecord> = records.iter().collect();
    ordered.sort_by_key(|record| record.id);
    let parts: Vec<String> = ordered
        .iter()
        .map(|record| {
            format!(
                "{}:{}:{}",
                record.id,
                record.status.as_str(),
                record.subject
            )
        })
        .collect();
    let digest = sha1_hex(parts.join("\n").as_bytes());
    digest[..12].to_string()
}

// ---------------------------------------------------------------------------
// Rendering
// ---------------------------------------------------------------------------

/// The `#1. [pending] subject` listing, ordered by id and capped.
///
/// Prepends `Goal: <goal>` when one is stored.
///
/// Parity: `reminders.py::_snapshot_lines`.
pub fn snapshot_lines(records: &[TaskRecord], goal: Option<&str>) -> Vec<String> {
    if records.is_empty() {
        return Vec::new();
    }
    let mut ordered: Vec<&TaskRecord> = records.iter().collect();
    ordered.sort_by_key(|record| record.id);
    let mut lines: Vec<String> = Vec::new();
    if let Some(goal) = goal.filter(|goal| !goal.is_empty()) {
        lines.push(format!("Goal: {goal}"));
        lines.push(String::new());
    }
    lines.push("Here are the existing tasks:".to_string());
    lines.push(String::new());
    let limit = (*SNAPSHOT_MAX_ITEMS).max(0) as usize;
    for record in ordered.iter().take(limit) {
        lines.push(format!(
            "#{}. [{}] {}",
            record.id,
            record.status.as_str(),
            record.subject
        ));
    }
    if ordered.len() > limit {
        let more = ordered.len() - limit;
        lines.push(format!("... and {more} more"));
    }
    lines
}

/// The prose steering for a drift nudge.
///
/// Parity: `reminders.py::_drift_lines`.
pub fn drift_lines(kind: DriftKind, records: &[TaskRecord]) -> Vec<String> {
    match kind {
        DriftKind::Untracked => vec![
            concat!(
                "[task_reminder] You've done several steps of real work but ",
                "haven't created any tasks. If this is multi-step work, track ",
                "it: create tasks with task_create and keep ",
                "their status current (in_progress when you start, completed ",
                "the moment a step is done). One task per atomic action/batch — don't ",
                "umbrella-track.",
            )
            .to_string(),
        ],
        DriftKind::AllDone => vec![
            concat!(
                "[task_reminder] No active task — every task on your list is ",
                "complete. If there's more to do, create the next task with ",
                "task_create. If the new work falls outside the goal above, ",
                "treat it as a pivot. If the goal is fully done, confirm with ",
                "the user before starting anything new.",
            )
            .to_string(),
        ],
        DriftKind::TooManyCompleted => {
            let completed = records
                .iter()
                .filter(|record| record.status == TaskStatus::Completed)
                .count();
            vec![format!(
                concat!(
                    "[task_reminder] {completed} completed tasks are piling up on ",
                    "your active plan. Clear the finished work out of it: archive the ",
                    "completed tasks with task_update status='archived' so they move ",
                    "into History and the plan shows only current and upcoming work. ",
                    "Keep any completed task that an open task still lists as a ",
                    "blocker.",
                ),
                completed = completed,
            )]
        }
        DriftKind::Stale => {
            let mut lines = vec![
                concat!(
                    "[task_reminder] The task tools haven't been used in several turns. ",
                    "If you're working on tasks that would benefit from tracked progress:",
                )
                .to_string(),
                concat!(
                    "  - Mark the in_progress task `completed` THE MOMENT it's done, ",
                    "in the same response as the next step's tool call. Don't batch completions.",
                )
                .to_string(),
                concat!(
                    "  - If you've finished work that wasn't on the list, add a ",
                    "task_create + task_update completed pair so the panel reflects it.",
                )
                .to_string(),
                concat!(
                    "  - If you're umbrella-tracking ('reply to all posts' as one task), ",
                    "break it into one task per atomic action — one `task_create` call ",
                    "with one entry/batch per action.",
                )
                .to_string(),
                concat!(
                    "  - If any open task no longer applies (user pivoted, scope ",
                    "shifted, created in error), delete it via `task_update` with ",
                    "status='deleted'. Don't leave stale items on the list.",
                )
                .to_string(),
            ];
            let in_progress: Vec<&TaskRecord> = records
                .iter()
                .filter(|record| record.status == TaskStatus::InProgress)
                .collect();
            if !in_progress.is_empty() {
                let labels = in_progress
                    .iter()
                    .take(5)
                    .map(|record| format!("#{} \"{}\"", record.id, record.subject))
                    .collect::<Vec<_>>()
                    .join(", ");
                lines.push(format!(
                    "  - Currently in_progress (check they're really still active): {labels}"
                ));
            }
            lines
        }
    }
}

/// Compose the task-reminder body, or `""` if empty.
///
/// May carry the drift nudge, the task snapshot, or both. The
/// `<system-reminder>` wrapper and anti-nag footer are added by the framework
/// `ReminderHub`; this returns just the body.
///
/// Parity: `reminders.py::render_block`.
pub fn render_block(
    records: &[TaskRecord],
    drift_kind: Option<DriftKind>,
    include_snapshot: bool,
    goal: Option<&str>,
) -> String {
    let mut body: Vec<String> = Vec::new();
    if drift_kind == Some(DriftKind::AllDone) {
        if let Some(goal) = goal.filter(|goal| !goal.is_empty()) {
            body.push(format!("Goal: {goal}"));
            body.push(String::new());
        }
        body.extend(drift_lines(DriftKind::AllDone, records));
        return body.join("\n");
    }
    if let Some(kind) = drift_kind {
        body.extend(drift_lines(kind, records));
    }
    if include_snapshot {
        let snapshot = snapshot_lines(records, goal);
        if !snapshot.is_empty() {
            if !body.is_empty() {
                body.push(String::new());
            }
            body.extend(snapshot);
        }
    }
    body.join("\n")
}

fn open_task_count(records: &[TaskRecord]) -> i64 {
    records
        .iter()
        .filter(|record| record.status != TaskStatus::Completed)
        .count() as i64
}

fn completed_task_count(records: &[TaskRecord]) -> i64 {
    records
        .iter()
        .filter(|record| record.status == TaskStatus::Completed)
        .count() as i64
}

// ---------------------------------------------------------------------------
// State persistence
// ---------------------------------------------------------------------------

/// On-disk path for a session's reminder state — beside `tasks.json`.
///
/// Parity: `reminders.py::_state_path`.
pub fn state_path(session_id: &str, hive_root: &Path) -> Result<PathBuf, TaskError> {
    Ok(session_storage_dir(session_id, hive_root)?.join(STATE_FILENAME))
}

/// Read the persisted [`ReminderState`], or `None` if absent/unreadable.
///
/// Parity: `reminders.py::_load_state`.
pub fn load_reminder_state(session_id: &str, hive_root: &Path) -> Option<ReminderState> {
    let path = state_path(session_id, hive_root).ok()?;
    let text = std::fs::read_to_string(&path).ok()?;
    let value: Value = serde_json::from_str(&text).ok()?;
    ReminderState::from_dict(&value)
}

/// Atomically persist the [`ReminderState`] beside the session's task list.
///
/// Upstream catches every failure and logs; returning `Err` keeps the write
/// observable while callers that must not fail a render can ignore it.
///
/// Parity: `reminders.py::_save_state`.
pub fn save_reminder_state(
    session_id: &str,
    hive_root: &Path,
    state: &ReminderState,
) -> Result<(), TaskError> {
    let path = state_path(session_id, hive_root)?;
    let data = serde_json::to_vec_pretty(state)?;
    hive_foundation::atomicfs::write_file(&path, &data, Some(0o600))?;
    Ok(())
}

/// Read a session's ACTIVE task list (archived tasks excluded).
///
/// Mirrors the default `task_list` view the agent sees; archived tasks are
/// parked in History, not the working plan.
///
/// Parity: `reminders.py::_read_records`.
pub fn read_records(store: &TaskStore, session_id: &str) -> Vec<TaskRecord> {
    store
        .list_tasks(session_id, false)
        .into_iter()
        .filter(|record| record.status != TaskStatus::Archived)
        .collect()
}

/// Read the session's anchor goal, or `None`.
///
/// Parity: `reminders.py::_read_goal`.
pub fn read_goal(store: &TaskStore, session_id: &str) -> Option<String> {
    store.get_meta(session_id).and_then(|meta| meta.goal)
}

// ---------------------------------------------------------------------------
// TaskReminderSource
// ---------------------------------------------------------------------------

/// Task-system reminders: the policy adapted to the five lifecycle points.
///
/// All counter state lives in a single [`ReminderState`], hydrated from disk on
/// the first render and persisted after each render.
///
/// Parity: `reminders.py::TaskReminderSource`.
#[derive(Debug, Clone)]
pub struct TaskReminderSource {
    state: ReminderState,
    loaded: bool,
    in_chat_app: bool,
}

impl Default for TaskReminderSource {
    fn default() -> Self {
        Self::new()
    }
}

impl TaskReminderSource {
    /// Source name used by the framework reminder hub.
    pub const NAME: &'static str = "tasks";

    /// The five lifecycle points this source fires at.
    pub const POINTS: [ReminderPoint; 5] = [
        ReminderPoint::SessionStart,
        ReminderPoint::UserPromptSubmit,
        ReminderPoint::PostToolUse,
        ReminderPoint::PostCompact,
        ReminderPoint::Stop,
    ];

    pub fn new() -> Self {
        Self {
            state: ReminderState::default(),
            loaded: false,
            in_chat_app: false,
        }
    }

    pub fn name(&self) -> &'static str {
        Self::NAME
    }

    pub fn points(&self) -> [ReminderPoint; 5] {
        Self::POINTS
    }

    pub fn state(&self) -> &ReminderState {
        &self.state
    }

    pub fn state_mut(&mut self) -> &mut ReminderState {
        &mut self.state
    }

    /// Whether drift nudges are suppressed because the agent runs in a chat app.
    pub fn in_chat_app(&self) -> bool {
        self.in_chat_app
    }

    /// Set the chat-app suppression flag (upstream reads it from the render
    /// context's `chat_app_provider`).
    pub fn set_in_chat_app(&mut self, value: bool) {
        self.in_chat_app = value;
    }

    /// Task reminders apply only to agents that can write tasks.
    ///
    /// Without `task_create` / `task_update` the drift nudge would point at
    /// tools the agent does not have.
    ///
    /// Parity: `reminders.py::TaskReminderSource.applies_to`.
    pub fn applies_to<I, S>(&self, available_tool_names: I) -> bool
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        available_tool_names
            .into_iter()
            .any(|name| is_task_write_tool(name.as_ref()))
    }

    /// Per-turn observation tick (in-memory; persisted by the next render).
    ///
    /// Any task touch (read or write) counts as engagement; only writes set
    /// `task_tool_ever_used`.
    ///
    /// Parity: `reminders.py::TaskReminderSource.observe_turn`.
    pub fn observe_turn<I, S>(&mut self, tool_names: I)
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let mut write = false;
        let mut touched = false;
        for name in tool_names {
            let name = name.as_ref();
            write |= is_task_write_tool(name);
            touched |= is_task_tool(name);
        }
        self.state.on_turn(write, touched);
    }

    /// Hydrate `state` from disk once, on the first render.
    ///
    /// Safe because `SESSION_START` — the first render — fires before the turn
    /// loop runs any `observe_turn` tick.
    ///
    /// Parity: `reminders.py::TaskReminderSource._ensure_loaded`.
    pub fn ensure_loaded(&mut self, session_id: &str, hive_root: &Path) {
        if self.loaded {
            return;
        }
        self.loaded = true;
        if let Some(loaded) = load_reminder_state(session_id, hive_root) {
            self.state = loaded;
        }
    }

    /// Evaluate one point against `records`/`goal`/`tool_names` without I/O.
    ///
    /// This is the pure decision half of upstream's `render`; use
    /// [`Self::render_for_session`] to also hydrate and persist the counter.
    pub fn render(
        &mut self,
        point: ReminderPoint,
        records: &[TaskRecord],
        goal: Option<&str>,
        tool_names: &[String],
    ) -> Option<String> {
        if point == ReminderPoint::SessionStart && !records.is_empty() {
            // A session that already has tasks HAS tracked before — covers the
            // first run after this feature ships (no persisted file yet).
            self.state.task_tool_ever_used = true;
        }
        match point {
            ReminderPoint::PostToolUse => {
                self.render_drift_or_snapshot(records, true, goal, tool_names)
            }
            ReminderPoint::Stop => self.render_stop(records, goal),
            _ => self.render_snapshot(records, point, goal),
        }
    }

    /// Hydrate once, evaluate `point`, then persist the counter (best-effort).
    ///
    /// An empty `session_id` renders nothing, like upstream. Save failures are
    /// logged and do not discard the rendered body.
    ///
    /// Parity: `reminders.py::TaskReminderSource.render` + `_ensure_loaded` +
    /// `_save_state`.
    pub fn render_for_session(
        &mut self,
        session_id: &str,
        hive_root: &Path,
        point: ReminderPoint,
        records: &[TaskRecord],
        goal: Option<&str>,
        tool_names: &[String],
    ) -> Option<String> {
        if session_id.is_empty() {
            return None;
        }
        self.ensure_loaded(session_id, hive_root);
        let body = self.render(point, records, goal, tool_names);
        if let Err(error) = save_reminder_state(session_id, hive_root, &self.state) {
            eprintln!("reminder state save failed for {session_id}: {error}");
        }
        body
    }

    fn current_drift_kind(&self, open_count: i64, completed_count: i64) -> Option<DriftKind> {
        // Nobody in a chat app sees the panel, so pushing the agent to keep it
        // current would only spend model turns the user cannot see.
        if self.in_chat_app {
            None
        } else {
            self.state.drift_trigger(open_count, completed_count)
        }
    }

    fn render_drift_or_snapshot(
        &mut self,
        records: &[TaskRecord],
        snapshot_gated: bool,
        goal: Option<&str>,
        tool_names: &[String],
    ) -> Option<String> {
        let fingerprint = fingerprint_tasks(records);
        let open_count = open_task_count(records);
        let completed_count = completed_task_count(records);
        let has_write = tool_names
            .iter()
            .any(|name| is_task_write_tool(name.as_str()));
        let has_create = tool_names.iter().any(|name| name.as_str() == TASK_CREATE);
        // A turn that only *updates* tasks is self-induced: suppress the
        // "list changed" trigger and leave only the heartbeat.
        let update_only = has_write && !has_create;
        let snapshot_due = if snapshot_gated {
            self.state
                .snapshot_due(&fingerprint, !records.is_empty(), update_only)
        } else {
            !records.is_empty()
        };
        let drift_kind = self.current_drift_kind(open_count, completed_count);
        if !snapshot_due && drift_kind.is_none() {
            return None;
        }
        // all_done renders goal + message only — never the completed list, so
        // it must not count as a snapshot (which would reset the heartbeat).
        let include_snapshot = drift_kind != Some(DriftKind::AllDone)
            && !records.is_empty()
            && (snapshot_due || drift_kind.is_some());
        let body = render_block(records, drift_kind, include_snapshot, goal);
        if body.is_empty() {
            return None;
        }
        if include_snapshot {
            self.state.note_snapshot_shown(&fingerprint);
        }
        if drift_kind.is_some() {
            self.state.note_drift_sent();
        }
        Some(body)
    }

    fn render_stop(&mut self, records: &[TaskRecord], goal: Option<&str>) -> Option<String> {
        let open_count = open_task_count(records);
        let completed_count = completed_task_count(records);
        let drift_kind = self.current_drift_kind(open_count, completed_count)?;
        let include_snapshot = drift_kind != DriftKind::AllDone;
        let body = render_block(records, Some(drift_kind), include_snapshot, goal);
        if body.is_empty() {
            return None;
        }
        if include_snapshot && !records.is_empty() {
            self.state.note_snapshot_shown(&fingerprint_tasks(records));
        }
        self.state.note_drift_sent();
        Some(body)
    }

    fn render_snapshot(
        &mut self,
        records: &[TaskRecord],
        point: ReminderPoint,
        goal: Option<&str>,
    ) -> Option<String> {
        if open_task_count(records) == 0 {
            return None;
        }
        let fingerprint = fingerprint_tasks(records);
        let always_snapshot = matches!(
            point,
            ReminderPoint::SessionStart | ReminderPoint::PostCompact
        );
        if !always_snapshot && !self.state.snapshot_due(&fingerprint, true, false) {
            return None;
        }
        let body = render_block(records, None, true, goal);
        if body.is_empty() {
            return None;
        }
        self.state.note_snapshot_shown(&fingerprint);
        Some(body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{NewTask, UpdateTaskOptions};
    use serde_json::json;
    use tempfile::tempdir;

    fn record(id: i64, subject: &str, status: TaskStatus) -> TaskRecord {
        let mut record = TaskRecord::new(id, subject);
        record.status = status;
        record
    }

    fn names(tool_names: &[&str]) -> Vec<String> {
        tool_names.iter().map(|name| (*name).to_string()).collect()
    }

    fn backoff_for(drift_reminders_sent: i64) -> i64 {
        if drift_reminders_sent >= *DRIFT_SOFT_CAP {
            *DRIFT_BACKOFF_FACTOR
        } else {
            1
        }
    }

    // ---------------------------------------------------------------------
    // is_task_turn — did the turn write a task?
    // Parity: test_reminders.py::test_is_task_turn
    // ---------------------------------------------------------------------

    #[test]
    fn is_task_turn_only_counts_mutating_tools() {
        assert!(is_task_turn(["task_create"]));
        assert!(is_task_turn(["read_file", "task_update"]));
        assert!(!is_task_turn(["browser_click"]));
        assert!(!is_task_turn(["task_list", "task_get"]));
        assert!(!is_task_turn(Vec::<String>::new()));
        // Exact match: tool names are case-sensitive.
        assert!(!is_task_turn(["Task_Create"]));
    }

    // ---------------------------------------------------------------------
    // SHA-1 + fingerprint_tasks
    // ---------------------------------------------------------------------

    #[test]
    fn sha1_matches_standard_vectors() {
        assert_eq!(sha1_hex(b""), "da39a3ee5e6b4b0d3255bfef95601890afd80709");
        assert_eq!(sha1_hex(b"abc"), "a9993e364706816aba3e25717850c26c9cd0d89d");
    }

    // Parity: test_reminders.py::test_fingerprint_changes_on_status
    #[test]
    fn fingerprint_changes_on_status_and_rename_and_sorts_by_id() {
        let before = vec![
            record(1, "a", TaskStatus::Pending),
            record(2, "b", TaskStatus::Pending),
        ];
        let after = vec![
            record(1, "a", TaskStatus::Pending),
            record(2, "b", TaskStatus::Completed),
        ];
        assert_ne!(fingerprint_tasks(&before), fingerprint_tasks(&after));
        // Order-independent for distinct ids.
        let reversed = before.iter().cloned().rev().collect::<Vec<_>>();
        assert_eq!(fingerprint_tasks(&before), fingerprint_tasks(&reversed));
        // Rename changes the fingerprint.
        let renamed = vec![
            record(1, "a", TaskStatus::Pending),
            record(2, "renamed", TaskStatus::Pending),
        ];
        assert_ne!(fingerprint_tasks(&before), fingerprint_tasks(&renamed));
    }

    #[test]
    fn fingerprint_empty_and_known_value() {
        assert_eq!(fingerprint_tasks(&[]), "da39a3ee5e6b");
        let one = vec![record(1, "a", TaskStatus::Pending)];
        // sha1("1:pending:a")[:12]
        assert_eq!(fingerprint_tasks(&one), "d791d436eaa7");
    }

    #[test]
    fn fingerprint_duplicates_and_stable_same_id_order() {
        let single = vec![record(1, "a", TaskStatus::Pending)];
        let duplicated = vec![
            record(1, "a", TaskStatus::Pending),
            record(1, "a", TaskStatus::Pending),
        ];
        assert_ne!(fingerprint_tasks(&single), fingerprint_tasks(&duplicated));

        // Python's sorted() is stable, so equal ids keep their input order.
        let swapped = vec![
            record(1, "b", TaskStatus::Pending),
            record(1, "a", TaskStatus::Pending),
        ];
        let normal = vec![
            record(1, "a", TaskStatus::Pending),
            record(1, "b", TaskStatus::Pending),
        ];
        assert_ne!(fingerprint_tasks(&normal), fingerprint_tasks(&swapped));
    }

    #[test]
    fn fingerprint_hashes_non_ascii_as_utf8() {
        let text = "数据库迁移 🚀";
        let records = vec![record(7, text, TaskStatus::InProgress)];
        let first = fingerprint_tasks(&records);
        // hashlib.sha1("7:in_progress:数据库迁移 🚀".encode("utf-8")).hexdigest()[:12]
        assert_eq!(first, "7051957d2db0");
        assert_ne!(first, fingerprint_tasks(&[]));
        assert_eq!(first, fingerprint_tasks(&records));
    }

    // ---------------------------------------------------------------------
    // ReminderState fields / JSON
    // ---------------------------------------------------------------------

    // Parity: reminders.py::ReminderState — every default.
    #[test]
    fn reminder_state_defaults_match_upstream() {
        let state = ReminderState::default();
        assert_eq!(state.turns_total, 0);
        assert_eq!(state.turns_since_task_op, 0);
        assert!(!state.task_tool_ever_used);
        assert_eq!(state.turns_since_last_reminder, 1_000_000);
        assert_eq!(state.drift_reminders_sent, 0);
        assert_eq!(state.turns_since_snapshot, 1_000_000);
        assert_eq!(state.snapshots_sent, 0);
        assert_eq!(state.last_snapshot_fingerprint, None);
    }

    // Parity: reminders.py::ReminderState.to_dict + json.dumps(indent=2) —
    // exact field names, order and defaults.
    #[test]
    fn reminder_state_json_golden() {
        let expected = "{\n  \"turns_total\": 0,\n  \"turns_since_task_op\": 0,\n  \"task_tool_ever_used\": false,\n  \"turns_since_last_reminder\": 1000000,\n  \"drift_reminders_sent\": 0,\n  \"turns_since_snapshot\": 1000000,\n  \"snapshots_sent\": 0,\n  \"last_snapshot_fingerprint\": null\n}";
        assert_eq!(
            serde_json::to_string_pretty(&ReminderState::default()).unwrap(),
            expected
        );

        let value = ReminderState::default().to_dict();
        let keys: Vec<&str> = value
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            keys,
            vec![
                "turns_total",
                "turns_since_task_op",
                "task_tool_ever_used",
                "turns_since_last_reminder",
                "drift_reminders_sent",
                "turns_since_snapshot",
                "snapshots_sent",
                "last_snapshot_fingerprint",
            ]
        );
        assert_eq!(value["last_snapshot_fingerprint"], json!(null));
    }

    // Parity: test_reminders.py::test_reminder_state_dict_roundtrip_tolerates_unknown_keys
    #[test]
    fn reminder_state_from_dict_tolerates_unknown_and_missing_fields() {
        let state = ReminderState {
            turns_total: 7,
            drift_reminders_sent: 3,
            last_snapshot_fingerprint: Some("fp".to_string()),
            ..ReminderState::default()
        };
        let mut value = state.to_dict();
        value["removed_field"] = json!(99);
        let restored = ReminderState::from_dict(&value).unwrap();
        assert_eq!(restored, state);

        // Missing fields fall back to defaults.
        let restored = ReminderState::from_dict(&json!({"turns_total": 5})).unwrap();
        assert_eq!(restored.turns_total, 5);
        assert_eq!(restored.turns_since_last_reminder, 1_000_000);
        assert_eq!(restored.last_snapshot_fingerprint, None);

        // Non-object fails like json.loads + dataclass construction upstream.
        assert!(ReminderState::from_dict(&json!([1, 2, 3])).is_none());
    }

    #[test]
    fn reminder_state_from_dict_matches_go_lenient_types() {
        let restored = ReminderState::from_dict(&json!({
            "turns_total": 4.9,
            "task_tool_ever_used": "yes",
            "last_snapshot_fingerprint": 12,
            "turns_since_snapshot": null,
        }))
        .unwrap();
        assert_eq!(restored.turns_total, 4);
        assert!(!restored.task_tool_ever_used);
        assert_eq!(restored.last_snapshot_fingerprint, None);
        assert_eq!(restored.turns_since_snapshot, 1_000_000);
    }

    // Parity: reminders.py::_env_int — Python int() semantics.
    #[test]
    fn python_int_parsing_matches_upstream_env_override() {
        assert_eq!(parse_python_int("42"), Some(42));
        assert_eq!(parse_python_int(" 42 \t"), Some(42));
        assert_eq!(parse_python_int("1_000"), Some(1000));
        assert_eq!(parse_python_int("+1_0"), Some(10));
        assert_eq!(parse_python_int("-1_0"), Some(-10));
        assert_eq!(parse_python_int("-0"), Some(0));
        assert_eq!(parse_python_int("_10"), None);
        assert_eq!(parse_python_int("10_"), None);
        assert_eq!(parse_python_int("1__0"), None);
        assert_eq!(parse_python_int("4 2"), None);
        assert_eq!(parse_python_int(""), None);
        assert_eq!(parse_python_int("   "), None);
        assert_eq!(parse_python_int("12.5"), None);
        assert_eq!(parse_python_int("0x10"), None);
        // An unset override uses the default.
        assert_eq!(env_i64("HIVE_TASK_REMINDER_TEST_UNSET", 7), 7);
    }

    // ---------------------------------------------------------------------
    // ReminderState::on_turn
    // ---------------------------------------------------------------------

    // Parity: test_reminders.py::test_counter_advances_until_a_task_write
    #[test]
    fn counter_advances_until_a_task_write() {
        let mut state = ReminderState::default();
        state.on_turn(false, false);
        state.on_turn(false, false);
        state.on_turn(false, false);
        assert_eq!(state.turns_since_task_op, 3);
        assert_eq!(state.turns_total, 3);
    }

    // Parity: test_reminders.py::test_task_write_resets_counter_and_sets_flag
    #[test]
    fn task_write_resets_counter_and_sets_flag() {
        let mut state = ReminderState::default();
        for _ in 0..5 {
            state.on_turn(false, false);
        }
        assert!(!state.task_tool_ever_used);
        state.on_turn(true, false);
        assert_eq!(state.turns_since_task_op, 0);
        assert!(state.task_tool_ever_used);
    }

    // Parity: test_reminders.py::test_read_resets_counter_only_after_tracking_began
    #[test]
    fn read_resets_counter_only_after_tracking_began() {
        let mut state = ReminderState::default();
        for _ in 0..3 {
            state.on_turn(false, true);
        }
        assert_eq!(state.turns_since_task_op, 3);
        assert!(!state.task_tool_ever_used);

        state.on_turn(true, false);
        state.on_turn(false, false);
        assert_eq!(state.turns_since_task_op, 1);
        state.on_turn(false, true);
        assert_eq!(state.turns_since_task_op, 0);
        assert!(state.task_tool_ever_used);
    }

    // Parity: test_reminders.py::test_reading_open_tasks_suppresses_stale_nudge
    #[test]
    fn reading_open_tasks_suppresses_stale_nudge() {
        let mut state = ReminderState::default();
        state.on_turn(true, false);
        for _ in 0..*REMINDER_THRESHOLD_TURNS {
            state.on_turn(false, false);
        }
        state.on_turn(false, true);
        assert_eq!(state.drift_trigger(2, 0), None);
    }

    // ---------------------------------------------------------------------
    // ReminderState::drift_trigger
    // ---------------------------------------------------------------------

    // Parity: test_reminders.py::test_untracked_trigger_fires_without_any_task
    #[test]
    fn untracked_trigger_fires_without_any_task() {
        let mut state = ReminderState::default();
        let turns = (*UNTRACKED_TURNS).max(*REMINDER_WARMUP_TURNS);
        for _ in 0..turns {
            state.on_turn(false, false);
        }
        assert_eq!(state.drift_trigger(0, 0), Some(DriftKind::Untracked));
    }

    // Parity: test_reminders.py::test_stale_trigger_needs_open_tasks_and_prior_tracking
    #[test]
    fn stale_trigger_needs_open_tasks_and_prior_tracking() {
        let mut state = ReminderState {
            task_tool_ever_used: true,
            ..ReminderState::default()
        };
        let turns = (*REMINDER_THRESHOLD_TURNS).max(*REMINDER_WARMUP_TURNS);
        for _ in 0..turns {
            state.on_turn(false, false);
        }
        assert_eq!(state.drift_trigger(2, 0), Some(DriftKind::Stale));
        // Zero open tasks with prior tracking is the all_done case.
        assert_eq!(state.drift_trigger(0, 0), Some(DriftKind::AllDone));
    }

    // Parity: test_reminders.py::test_all_done_trigger_fires_when_list_fully_complete
    #[test]
    fn all_done_trigger_fires_when_list_fully_complete() {
        let mut state = ReminderState {
            task_tool_ever_used: true,
            turns_total: *REMINDER_WARMUP_TURNS,
            ..ReminderState::default()
        };
        state.turns_since_task_op = 1;
        assert_eq!(state.drift_trigger(0, 0), Some(DriftKind::AllDone));
        assert_eq!(state.drift_trigger(1, 0), None);
    }

    // Parity: test_reminders.py::test_all_done_not_on_the_completing_write_turn
    #[test]
    fn all_done_not_on_the_completing_write_turn() {
        let mut state = ReminderState {
            task_tool_ever_used: true,
            turns_total: *REMINDER_WARMUP_TURNS,
            ..ReminderState::default()
        };
        state.on_turn(true, false);
        assert_eq!(state.drift_trigger(0, 0), None);
        state.on_turn(false, false);
        assert_eq!(state.drift_trigger(0, 0), Some(DriftKind::AllDone));
    }

    // Parity: test_reminders.py::test_all_done_requires_prior_tracking
    #[test]
    fn all_done_requires_prior_tracking() {
        let mut state = ReminderState {
            turns_total: *REMINDER_WARMUP_TURNS,
            ..ReminderState::default()
        };
        state.turns_since_task_op = *UNTRACKED_TURNS;
        assert_eq!(state.drift_trigger(0, 0), Some(DriftKind::Untracked));
    }

    // Parity: test_reminders.py::test_too_many_completed_fires_over_threshold
    #[test]
    fn too_many_completed_fires_over_threshold() {
        let threshold = *COMPLETED_CLEANUP_THRESHOLD;
        let mut state = ReminderState {
            task_tool_ever_used: true,
            turns_total: *REMINDER_WARMUP_TURNS,
            ..ReminderState::default()
        };
        state.turns_since_task_op = 1;
        assert_eq!(state.drift_trigger(1, threshold), None);
        assert_eq!(
            state.drift_trigger(1, threshold + 1),
            Some(DriftKind::TooManyCompleted)
        );
    }

    // Parity: test_reminders.py::test_too_many_completed_takes_priority_over_all_done
    #[test]
    fn too_many_completed_takes_priority_over_all_done() {
        let mut state = ReminderState {
            task_tool_ever_used: true,
            turns_total: *REMINDER_WARMUP_TURNS,
            ..ReminderState::default()
        };
        state.turns_since_task_op = 1;
        assert_eq!(
            state.drift_trigger(0, *COMPLETED_CLEANUP_THRESHOLD + 1),
            Some(DriftKind::TooManyCompleted)
        );
    }

    // Parity: test_reminders.py::test_too_many_completed_respects_cooldown
    #[test]
    fn too_many_completed_respects_cooldown() {
        let over = *COMPLETED_CLEANUP_THRESHOLD + 1;
        let mut state = ReminderState {
            task_tool_ever_used: true,
            turns_total: *REMINDER_WARMUP_TURNS,
            ..ReminderState::default()
        };
        state.turns_since_task_op = 1;
        assert_eq!(
            state.drift_trigger(1, over),
            Some(DriftKind::TooManyCompleted)
        );
        state.note_drift_sent();
        assert_eq!(state.drift_trigger(1, over), None);
        let backoff = backoff_for(state.drift_reminders_sent);
        for _ in 0..(*REMINDER_COOLDOWN_TURNS).saturating_mul(backoff) {
            state.on_turn(false, false);
        }
        assert_eq!(
            state.drift_trigger(1, over),
            Some(DriftKind::TooManyCompleted)
        );
    }

    // Parity: test_reminders.py::test_too_many_completed_takes_priority_over_untracked
    #[test]
    fn too_many_completed_takes_priority_over_untracked() {
        let mut state = ReminderState {
            turns_total: *REMINDER_WARMUP_TURNS,
            ..ReminderState::default()
        };
        state.turns_since_task_op = *UNTRACKED_TURNS + 5;
        assert_eq!(
            state.drift_trigger(1, *COMPLETED_CLEANUP_THRESHOLD + 1),
            Some(DriftKind::TooManyCompleted)
        );
    }

    // Parity: test_reminders.py::test_drift_respects_warmup
    #[test]
    fn drift_respects_warmup() {
        let state = ReminderState {
            turns_since_task_op: *UNTRACKED_TURNS + 10,
            turns_total: *REMINDER_WARMUP_TURNS - 1,
            ..ReminderState::default()
        };
        assert_eq!(state.drift_trigger(3, 0), None);
    }

    // Parity: test_reminders.py::test_drift_respects_cooldown
    #[test]
    fn drift_respects_cooldown() {
        let mut state = ReminderState::default();
        let turns = (*UNTRACKED_TURNS).max(*REMINDER_WARMUP_TURNS);
        for _ in 0..turns {
            state.on_turn(false, false);
        }
        assert_eq!(state.drift_trigger(0, 0), Some(DriftKind::Untracked));
        state.note_drift_sent();
        assert_eq!(state.drift_trigger(0, 0), None);
        let backoff = backoff_for(state.drift_reminders_sent);
        for _ in 0..(*REMINDER_COOLDOWN_TURNS).saturating_mul(backoff) {
            state.on_turn(false, false);
        }
        assert_eq!(state.drift_trigger(0, 0), Some(DriftKind::Untracked));
    }

    // Parity: test_reminders.py::test_soft_cap_backs_off_instead_of_silencing
    #[test]
    fn soft_cap_backs_off_instead_of_silencing() {
        let mut state = ReminderState {
            task_tool_ever_used: true,
            turns_total: *REMINDER_WARMUP_TURNS,
            drift_reminders_sent: *DRIFT_SOFT_CAP,
            ..ReminderState::default()
        };
        for _ in 0..*REMINDER_COOLDOWN_TURNS {
            state.on_turn(false, false);
        }
        assert_eq!(state.drift_trigger(1, 0), None);
        for _ in 0..(*REMINDER_COOLDOWN_TURNS).saturating_mul(*DRIFT_BACKOFF_FACTOR) {
            state.on_turn(false, false);
        }
        assert_eq!(state.drift_trigger(1, 0), Some(DriftKind::Stale));
    }

    // Parity: test_reminders.py::test_task_write_resets_soft_cap_budget
    #[test]
    fn task_write_resets_soft_cap_budget() {
        let mut state = ReminderState {
            drift_reminders_sent: *DRIFT_SOFT_CAP + 1,
            ..ReminderState::default()
        };
        state.on_turn(true, false);
        assert_eq!(state.drift_reminders_sent, 0);
        // A read does NOT refund it — only a write counts as re-engagement.
        state.drift_reminders_sent = *DRIFT_SOFT_CAP + 1;
        state.on_turn(false, true);
        assert_eq!(state.drift_reminders_sent, *DRIFT_SOFT_CAP + 1);
    }

    // ---------------------------------------------------------------------
    // ReminderState::snapshot_due
    // ---------------------------------------------------------------------

    // Parity: test_reminders.py::test_snapshot_due_on_change_then_quiet
    #[test]
    fn snapshot_due_on_change_then_quiet() {
        let mut state = ReminderState {
            turns_total: *REMINDER_WARMUP_TURNS,
            ..ReminderState::default()
        };
        assert!(state.snapshot_due("fp1", true, false));
        state.note_snapshot_shown("fp1");
        assert!(!state.snapshot_due("fp1", true, false));
        assert!(state.snapshot_due("fp2", true, false));
    }

    // Parity: test_reminders.py::test_snapshot_heartbeat_reshows_unchanged_list
    #[test]
    fn snapshot_heartbeat_reshows_unchanged_list() {
        let mut state = ReminderState {
            turns_total: *REMINDER_WARMUP_TURNS,
            ..ReminderState::default()
        };
        state.note_snapshot_shown("fp1");
        state.turns_since_snapshot = *SNAPSHOT_HEARTBEAT_TURNS;
        assert!(state.snapshot_due("fp1", true, false));
    }

    // Parity: test_reminders.py::test_snapshot_skipped_when_no_tasks
    #[test]
    fn snapshot_skipped_when_no_tasks() {
        let state = ReminderState {
            turns_total: *REMINDER_WARMUP_TURNS,
            ..ReminderState::default()
        };
        assert!(!state.snapshot_due("fp1", false, false));
    }

    #[test]
    fn snapshot_due_respects_warmup_and_max() {
        let cold = ReminderState {
            turns_total: *REMINDER_WARMUP_TURNS - 1,
            ..ReminderState::default()
        };
        assert!(!cold.snapshot_due("fp1", true, false));

        let maxed = ReminderState {
            turns_total: *REMINDER_WARMUP_TURNS,
            snapshots_sent: *MAX_SNAPSHOTS,
            ..ReminderState::default()
        };
        assert!(!maxed.snapshot_due("fp1", true, false));
    }

    #[test]
    fn snapshot_due_ignore_fingerprint_leaves_only_the_heartbeat() {
        let mut state = ReminderState {
            turns_total: *REMINDER_WARMUP_TURNS,
            ..ReminderState::default()
        };
        state.note_snapshot_shown("fp1");
        state.turns_since_snapshot = *SNAPSHOT_HEARTBEAT_TURNS - 1;
        assert!(!state.snapshot_due("fp2", true, true));
        state.turns_since_snapshot = *SNAPSHOT_HEARTBEAT_TURNS;
        assert!(state.snapshot_due("fp2", true, true));
    }

    // ---------------------------------------------------------------------
    // Verbatim drift text
    // ---------------------------------------------------------------------

    const UNTRACKED_TEXT: &str = "[task_reminder] You've done several steps of real work but haven't created any tasks. If this is multi-step work, track it: create tasks with task_create and keep their status current (in_progress when you start, completed the moment a step is done). One task per atomic action/batch — don't umbrella-track.";
    const ALL_DONE_TEXT: &str = "[task_reminder] No active task — every task on your list is complete. If there's more to do, create the next task with task_create. If the new work falls outside the goal above, treat it as a pivot. If the goal is fully done, confirm with the user before starting anything new.";
    const TOO_MANY_TEXT: &str = "[task_reminder] 21 completed tasks are piling up on your active plan. Clear the finished work out of it: archive the completed tasks with task_update status='archived' so they move into History and the plan shows only current and upcoming work. Keep any completed task that an open task still lists as a blocker.";
    const STALE_LINES: [&str; 5] = [
        "[task_reminder] The task tools haven't been used in several turns. If you're working on tasks that would benefit from tracked progress:",
        "  - Mark the in_progress task `completed` THE MOMENT it's done, in the same response as the next step's tool call. Don't batch completions.",
        "  - If you've finished work that wasn't on the list, add a task_create + task_update completed pair so the panel reflects it.",
        "  - If you're umbrella-tracking ('reply to all posts' as one task), break it into one task per atomic action — one `task_create` call with one entry/batch per action.",
        "  - If any open task no longer applies (user pivoted, scope shifted, created in error), delete it via `task_update` with status='deleted'. Don't leave stale items on the list.",
    ];

    // Parity: test_reminders.py::test_render_block_untracked_nudge_text
    #[test]
    fn untracked_nudge_text_is_verbatim() {
        assert_eq!(
            drift_lines(DriftKind::Untracked, &[]),
            vec![UNTRACKED_TEXT.to_string()]
        );
    }

    // Parity: test_reminders.py::test_render_block_all_done_shows_goal_and_message_not_task_list
    #[test]
    fn all_done_nudge_text_is_verbatim() {
        assert_eq!(
            drift_lines(DriftKind::AllDone, &[]),
            vec![ALL_DONE_TEXT.to_string()]
        );
    }

    // Parity: test_reminders.py::test_render_block_too_many_completed_text
    #[test]
    fn too_many_completed_nudge_text_is_verbatim() {
        let records: Vec<TaskRecord> = (1..=21)
            .map(|id| record(id, "done", TaskStatus::Completed))
            .collect();
        assert_eq!(
            drift_lines(DriftKind::TooManyCompleted, &records),
            vec![TOO_MANY_TEXT.to_string()]
        );
    }

    #[test]
    fn stale_nudge_text_is_verbatim_with_and_without_in_progress() {
        let records = vec![
            record(1, "step 1", TaskStatus::Pending),
            record(2, "step 2", TaskStatus::InProgress),
        ];
        let expected: Vec<String> = STALE_LINES
            .iter()
            .map(|line| (*line).to_string())
            .chain(std::iter::once(
                "  - Currently in_progress (check they're really still active): #2 \"step 2\""
                    .to_string(),
            ))
            .collect();
        assert_eq!(drift_lines(DriftKind::Stale, &records), expected);

        let no_progress = drift_lines(
            DriftKind::Stale,
            &[record(1, "step 1", TaskStatus::Pending)],
        );
        assert_eq!(no_progress.len(), 5);
        assert!(
            !no_progress
                .iter()
                .any(|line| line.contains("Currently in_progress"))
        );
    }

    // ---------------------------------------------------------------------
    // render_block / snapshot_lines
    // ---------------------------------------------------------------------

    // Parity: test_reminders.py::test_render_block_drift_plus_snapshot
    #[test]
    fn render_block_drift_plus_snapshot() {
        let records = vec![
            record(1, "step 1", TaskStatus::Pending),
            record(2, "step 2", TaskStatus::InProgress),
        ];
        let body = render_block(&records, Some(DriftKind::Stale), true, None);
        assert!(!body.starts_with("<system-reminder>"));
        assert!(body.contains("task_reminder"));
        assert!(body.contains("Here are the existing tasks:"));
        assert!(body.contains("#1. [pending] step 1"));
        assert!(body.contains("#2. [in_progress] step 2"));
        assert!(body.contains("\n\nHere are the existing tasks:"));
    }

    // Parity: test_reminders.py::test_render_block_snapshot_only_has_no_nudge
    #[test]
    fn render_block_snapshot_only_has_no_nudge() {
        let body = render_block(
            &[record(1, "step 1", TaskStatus::Pending)],
            None,
            true,
            None,
        );
        assert_eq!(body, "Here are the existing tasks:\n\n#1. [pending] step 1");
        assert!(!body.contains("task_reminder"));
    }

    // Parity: test_reminders.py::test_render_block_empty_when_nothing_to_say
    #[test]
    fn render_block_empty_when_nothing_to_say() {
        assert_eq!(render_block(&[], None, true, None), "");
    }

    // Parity: test_reminders.py::test_render_block_all_done_shows_goal_and_message_not_task_list
    #[test]
    fn render_block_all_done_omits_the_completed_list() {
        let records = vec![
            record(1, "step 1", TaskStatus::Completed),
            record(2, "step 2", TaskStatus::Completed),
        ];
        let body = render_block(
            &records,
            Some(DriftKind::AllDone),
            true,
            Some("Ship the feature"),
        );
        assert_eq!(body, format!("Goal: Ship the feature\n\n{ALL_DONE_TEXT}"));
        assert!(!body.contains("Here are the existing tasks:"));
        assert!(!body.contains("step 1"));
        assert!(!body.contains("step 2"));
    }

    #[test]
    fn snapshot_lines_order_cap_and_goal() {
        let max = (*SNAPSHOT_MAX_ITEMS).max(0) as usize;
        let records: Vec<TaskRecord> = (1..=max as i64 + 2)
            .rev()
            .map(|id| record(id, &format!("task {id}"), TaskStatus::Pending))
            .collect();
        let lines = snapshot_lines(&records, Some("Goal"));
        assert_eq!(lines[0], "Goal: Goal");
        assert_eq!(lines[1], "");
        assert_eq!(lines[2], "Here are the existing tasks:");
        assert_eq!(lines[3], "");
        assert_eq!(
            lines.iter().filter(|line| line.starts_with('#')).count(),
            max
        );
        assert_eq!(lines.last().unwrap(), "... and 2 more");
        // An empty goal is falsy upstream and gets no prefix.
        let lines = snapshot_lines(&[record(1, "only", TaskStatus::Pending)], Some(""));
        assert_eq!(lines[0], "Here are the existing tasks:");
    }

    // ---------------------------------------------------------------------
    // Five ReminderPoint golden cases
    // ---------------------------------------------------------------------

    #[test]
    fn session_start_reasserts_the_snapshot_and_seeds_ever_used() {
        let mut source = TaskReminderSource::new();
        let records = vec![record(1, "resumed work", TaskStatus::Pending)];
        let body = source
            .render(ReminderPoint::SessionStart, &records, None, &[])
            .unwrap();
        assert_eq!(
            body,
            "Here are the existing tasks:\n\n#1. [pending] resumed work"
        );
        assert!(source.state().task_tool_ever_used);
    }

    #[test]
    fn user_prompt_submit_gates_on_snapshot_due() {
        let mut source = TaskReminderSource::new();
        source.state_mut().turns_total = *REMINDER_WARMUP_TURNS;
        let records = vec![record(1, "prompt work", TaskStatus::Pending)];
        let body = source
            .render(ReminderPoint::UserPromptSubmit, &records, None, &[])
            .unwrap();
        assert_eq!(
            body,
            "Here are the existing tasks:\n\n#1. [pending] prompt work"
        );
        // Unchanged list, recently shown -> no repeat.
        assert!(
            source
                .render(ReminderPoint::UserPromptSubmit, &records, None, &[])
                .is_none()
        );
    }

    #[test]
    fn post_tool_use_shows_the_snapshot_when_due() {
        let mut source = TaskReminderSource::new();
        source.state_mut().turns_total = *REMINDER_WARMUP_TURNS;
        let records = vec![record(2, "tool work", TaskStatus::InProgress)];
        let body = source
            .render(
                ReminderPoint::PostToolUse,
                &records,
                None,
                &names(&["browser_click"]),
            )
            .unwrap();
        assert_eq!(
            body,
            "Here are the existing tasks:\n\n#2. [in_progress] tool work"
        );
    }

    #[test]
    fn post_compact_always_reasserts_the_snapshot() {
        let mut source = TaskReminderSource::new();
        let records = vec![record(3, "compact work", TaskStatus::Pending)];
        // Cold session: warm-up would normally block, but POST_COMPACT bypasses.
        let body = source
            .render(ReminderPoint::PostCompact, &records, None, &[])
            .unwrap();
        assert_eq!(
            body,
            "Here are the existing tasks:\n\n#3. [pending] compact work"
        );
        // Already shown, heartbeat not due -> still re-asserted.
        assert!(
            source
                .render(ReminderPoint::PostCompact, &records, None, &[])
                .is_some()
        );
    }

    #[test]
    fn stop_emits_the_untracked_drift() {
        let mut source = TaskReminderSource::new();
        {
            let state = source.state_mut();
            state.turns_total = *REMINDER_WARMUP_TURNS;
            state.turns_since_task_op = *UNTRACKED_TURNS;
        }
        let body = source.render(ReminderPoint::Stop, &[], None, &[]).unwrap();
        assert_eq!(body, UNTRACKED_TEXT);
    }

    // ---------------------------------------------------------------------
    // TaskReminderSource behaviour
    // ---------------------------------------------------------------------

    #[test]
    fn source_declares_exactly_the_five_points() {
        assert_eq!(
            TaskReminderSource::new().points(),
            TaskReminderSource::POINTS
        );
        assert_eq!(TaskReminderSource::POINTS.len(), 5);
        assert_eq!(TaskReminderSource::new().name(), "tasks");
    }

    // Parity: test_reminders.py::test_task_source_applies_to_requires_task_write_tools
    #[test]
    fn applies_to_requires_a_task_write_tool() {
        let source = TaskReminderSource::new();
        assert!(source.applies_to(["task_update"]));
        assert!(source.applies_to(["browser_click", "task_create"]));
        assert!(!source.applies_to(["task_list", "task_get"]));
        assert!(!source.applies_to(Vec::<String>::new()));
    }

    // Parity: test_reminders.py::test_task_source_does_not_push_the_panel_on_a_chat_app
    #[test]
    fn chat_app_suppresses_drift_but_not_the_list() {
        let mut source = TaskReminderSource::new();
        {
            let state = source.state_mut();
            state.turns_total = *REMINDER_WARMUP_TURNS;
            state.turns_since_task_op = *UNTRACKED_TURNS;
        }
        source.set_in_chat_app(true);
        assert!(source.render(ReminderPoint::Stop, &[], None, &[]).is_none());
        source.set_in_chat_app(false);
        assert_eq!(
            source.render(ReminderPoint::Stop, &[], None, &[]).unwrap(),
            UNTRACKED_TEXT
        );

        // The list she keeps is still shown on a chat app.
        source.set_in_chat_app(true);
        let records = vec![record(1, "long job", TaskStatus::Pending)];
        let body = source
            .render(ReminderPoint::SessionStart, &records, None, &[])
            .unwrap();
        assert_eq!(
            body,
            "Here are the existing tasks:\n\n#1. [pending] long job"
        );
    }

    // Parity: test_reminders.py::test_task_source_nudges_cleanup_on_completing_write_turn
    #[test]
    fn too_many_completed_nudges_on_the_completing_write_turn() {
        let threshold = *COMPLETED_CLEANUP_THRESHOLD;
        let mut records: Vec<TaskRecord> = (1..=threshold + 1)
            .map(|id| record(id, "done", TaskStatus::Completed))
            .collect();
        records.push(record(threshold + 2, "open", TaskStatus::Pending));

        let mut source = TaskReminderSource::new();
        source.state_mut().turns_total = *REMINDER_WARMUP_TURNS;
        source.observe_turn(["task_update"]);
        let body = source
            .render(
                ReminderPoint::PostToolUse,
                &records,
                None,
                &names(&["task_update"]),
            )
            .unwrap();
        assert!(body.contains(&format!("{} completed tasks are piling up", threshold + 1)));
        assert!(body.contains("status='archived'"));
    }

    // Parity: test_reminders.py::test_task_source_stop_nudges_cleanup
    #[test]
    fn stop_nudges_cleanup_for_a_completed_pile() {
        let threshold = *COMPLETED_CLEANUP_THRESHOLD;
        let records: Vec<TaskRecord> = (1..=threshold + 1)
            .map(|id| record(id, "done", TaskStatus::Completed))
            .collect();
        let mut source = TaskReminderSource::new();
        source.state_mut().turns_total = *REMINDER_WARMUP_TURNS;
        let body = source
            .render(ReminderPoint::Stop, &records, None, &[])
            .unwrap();
        assert!(body.contains("completed tasks are piling up"));
        assert!(body.contains("status='archived'"));
    }

    #[test]
    fn stop_all_done_anchors_on_the_goal_without_the_list() {
        let mut source = TaskReminderSource::new();
        {
            let state = source.state_mut();
            state.turns_total = *REMINDER_WARMUP_TURNS;
            state.task_tool_ever_used = true;
            state.turns_since_task_op = 1;
        }
        let records = vec![
            record(1, "step 1", TaskStatus::Completed),
            record(2, "step 2", TaskStatus::Completed),
        ];
        let body = source
            .render(ReminderPoint::Stop, &records, Some("Ship the feature"), &[])
            .unwrap();
        assert_eq!(body, format!("Goal: Ship the feature\n\n{ALL_DONE_TEXT}"));
        assert!(!body.contains("Here are the existing tasks:"));
        assert!(!body.contains("step 1"));
    }

    // Parity: test_reminders.py::test_session_start_seeds_ever_tracked_flag
    #[test]
    fn session_start_seed_prefers_stale_over_untracked_later() {
        let records = vec![record(1, "pre-existing work", TaskStatus::Pending)];
        let mut source = TaskReminderSource::new();
        source
            .render(ReminderPoint::SessionStart, &records, None, &[])
            .unwrap();
        assert!(source.state().task_tool_ever_used);
        for _ in 0..(*UNTRACKED_TURNS + *REMINDER_THRESHOLD_TURNS) {
            source.observe_turn(["browser_click"]);
        }
        assert_eq!(source.state().drift_trigger(1, 0), Some(DriftKind::Stale));
    }

    #[test]
    fn update_only_turn_suppresses_the_self_induced_snapshot() {
        let mut source = TaskReminderSource::new();
        source.state_mut().turns_total = *REMINDER_WARMUP_TURNS;
        let mut records = vec![record(1, "step", TaskStatus::Pending)];
        source
            .render(ReminderPoint::PostToolUse, &records, None, &[])
            .unwrap();

        records[0].status = TaskStatus::InProgress;
        assert!(
            source
                .render(
                    ReminderPoint::PostToolUse,
                    &records,
                    None,
                    &names(&["task_update"]),
                )
                .is_none(),
            "a self-induced status flip must not re-dump the list"
        );
        // A concurrent/non-update change still surfaces on the next turn.
        assert!(
            source
                .render(
                    ReminderPoint::PostToolUse,
                    &records,
                    None,
                    &names(&["browser_click"]),
                )
                .is_some()
        );
    }

    // ---------------------------------------------------------------------
    // Persistence: reminder_state.json
    // ---------------------------------------------------------------------

    const DEFAULT_STATE_JSON: &str = "{\n  \"turns_total\": 0,\n  \"turns_since_task_op\": 0,\n  \"task_tool_ever_used\": false,\n  \"turns_since_last_reminder\": 1000000,\n  \"drift_reminders_sent\": 0,\n  \"turns_since_snapshot\": 1000000,\n  \"snapshots_sent\": 0,\n  \"last_snapshot_fingerprint\": null\n}";

    #[test]
    fn reminder_state_file_matches_upstream_format() {
        let dir = tempdir().unwrap();
        let session = "session_reminder_golden";
        save_reminder_state(session, dir.path(), &ReminderState::default()).unwrap();
        let path = state_path(session, dir.path()).unwrap();
        assert_eq!(path.file_name().unwrap(), STATE_FILENAME);
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(text, DEFAULT_STATE_JSON);
        assert!(!text.ends_with('\n'));
        assert!(path.parent().unwrap().join("tasks.json").parent().is_some());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "reminder_state.json must be owner-only");
        }
    }

    #[test]
    fn reminder_state_read_write_roundtrip() {
        let dir = tempdir().unwrap();
        let session = "session_reminder_roundtrip";
        let state = ReminderState {
            turns_total: 7,
            turns_since_task_op: 2,
            task_tool_ever_used: true,
            turns_since_last_reminder: 3,
            drift_reminders_sent: 1,
            turns_since_snapshot: 4,
            snapshots_sent: 5,
            last_snapshot_fingerprint: Some("abc".to_string()),
        };
        save_reminder_state(session, dir.path(), &state).unwrap();
        let loaded = load_reminder_state(session, dir.path()).unwrap();
        assert_eq!(loaded, state);
        assert_eq!(
            loaded.to_dict(),
            serde_json::from_str::<Value>(
                &std::fs::read_to_string(state_path(session, dir.path()).unwrap()).unwrap()
            )
            .unwrap()
        );
    }

    #[test]
    fn missing_and_corrupt_state_read_as_none() {
        let dir = tempdir().unwrap();
        assert!(load_reminder_state("session_reminder_absent", dir.path()).is_none());

        let session = "session_reminder_corrupt";
        let path = state_path(session, dir.path()).unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"{not json").unwrap();
        assert!(load_reminder_state(session, dir.path()).is_none());

        std::fs::write(&path, b"[1,2,3]").unwrap();
        assert!(load_reminder_state(session, dir.path()).is_none());
    }

    #[test]
    fn empty_session_id_is_rejected() {
        let dir = tempdir().unwrap();
        let error = state_path("", dir.path()).unwrap_err();
        assert_eq!(error.to_string(), "session_id must be a non-empty string");
    }

    // Parity: test_reminders.py::test_reminder_state_survives_resume
    #[test]
    fn reminder_state_survives_resume() {
        let dir = tempdir().unwrap();
        let session = "session_reminder_resume";
        let records = vec![record(1, "work", TaskStatus::Pending)];

        let mut first = TaskReminderSource::new();
        first.observe_turn(["task_create"]);
        for _ in 0..4 {
            first.observe_turn(["browser_click"]);
        }
        first.state_mut().drift_reminders_sent = 2;
        assert!(
            first
                .render_for_session(
                    session,
                    dir.path(),
                    ReminderPoint::PostToolUse,
                    &records,
                    None,
                    &[],
                )
                .is_some()
        );

        let mut second = TaskReminderSource::new();
        second.ensure_loaded(session, dir.path());
        assert_eq!(second.state().turns_since_task_op, 4);
        assert_eq!(second.state().drift_reminders_sent, 2);
        assert!(second.state().task_tool_ever_used);
    }

    #[test]
    fn empty_session_render_is_none() {
        let dir = tempdir().unwrap();
        let mut source = TaskReminderSource::new();
        let records = vec![record(1, "work", TaskStatus::Pending)];
        assert!(
            source
                .render_for_session(
                    "",
                    dir.path(),
                    ReminderPoint::SessionStart,
                    &records,
                    None,
                    &[],
                )
                .is_none()
        );
    }

    // Parity: test_reminders.py::test_read_records_excludes_archived
    // Parity: test_reminders.py::test_open_count_ignores_archived
    #[test]
    fn read_records_excludes_archived_and_reads_goal() {
        let dir = tempdir().unwrap();
        let store = TaskStore::new(dir.path());
        let session = "session_reminder_io";
        store.create_task(session, NewTask::new("active")).unwrap();
        store.create_task(session, NewTask::new("parked")).unwrap();
        store
            .update_task(
                session,
                2,
                &UpdateTaskOptions {
                    status: Some(TaskStatus::Archived),
                    ..UpdateTaskOptions::default()
                },
            )
            .unwrap();

        let records = read_records(&store, session);
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].subject, "active");
        assert!(read_records(&store, "session_reminder_missing").is_empty());

        store.set_goal(session, "Long-running goal").unwrap();
        assert_eq!(
            read_goal(&store, session).as_deref(),
            Some("Long-running goal")
        );
        assert_eq!(read_goal(&store, "session_reminder_missing"), None);
    }
}
