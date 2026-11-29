//! Queen lifecycle tools: definitions and the pure logic behind them.
//!
//! Trace: RT-09. Parity: `framework/tools/queen_lifecycle_tools.py`
//! (`normalize_legacy_phase`, `quest_phase` constants, `stop_worker`,
//! `run_worker`, `get_worker_status`, `inject_message`, `reply_to_worker`,
//! `set_trigger`, `remove_trigger`, `list_triggers`, `suggest_colony`), plus
//! the session task tool schemas in `framework/tasks/tools/session_tools.py`.
//! Reference: `go_hive/go-hive/internal/queen` (`lifecycle_tools.go`).
//!
//! This module is deliberately side-effect free: it validates arguments,
//! derives the bounded timeouts, and renders the JSON-result envelopes the
//! model sees. Executing a spawn/stop against a live colony is the runtime's
//! job (a colony crate), reached through that crate's own traits.

use std::collections::BTreeSet;

use serde_json::{Map, Value, json};

use crate::QueenError;
use crate::selector::{COLONY_NAME_MAX_LEN, is_valid_colony_name};

pub use crate::phase::{QueenPhase, normalize_legacy_phase};

/// The two current phases, as `QUEEN_PHASES` spells them.
pub const QUEEN_PHASES: [&str; 2] = ["independent", "colony"];

/// Default grace window for `stop_worker` (`_DEFAULT_STOP_GRACE_SEC`).
pub const DEFAULT_STOP_GRACE_SEC: f64 = 12.0;
/// Hard cap on the grace window (`_MAX_STOP_GRACE_SEC`).
pub const MAX_STOP_GRACE_SEC: f64 = 25.0;
/// `run_worker`'s default soft timeout (10 minutes).
pub const RUN_PARALLEL_DEFAULT_TIMEOUT: f64 = 600.0;
/// Absolute hard-timeout cap (1 hour).
pub const RUN_PARALLEL_HARD_TIMEOUT_CAP: f64 = 3600.0;
/// `get_worker_status`'s default recent-event count.
pub const DEFAULT_STATUS_LAST_N: i64 = 20;

/// The tool names registered by `register_queen_lifecycle_tools` that this
/// crate owns definitions for (search_tools is phase-state dependent).
pub const QUEEN_LIFECYCLE_TOOL_NAMES: [&str; 14] = [
    "suggest_colony",
    "stop_worker",
    "run_worker",
    "get_worker_status",
    "inject_message",
    "list_worker_questions",
    "reply_to_worker",
    "set_trigger",
    "remove_trigger",
    "list_triggers",
    "task_create",
    "task_update",
    "task_list",
    "task_get",
];

/// The four session task tools (`ALL_TASK_TOOLS`).
pub const PLAN_TOOL_NAMES: [&str; 4] = ["task_create", "task_update", "task_list", "task_get"];

/// Clamp `stop_worker`'s grace to `[0, 25]`.
///
/// Parity: `stop_worker` (`grace = min(max(0.0, grace_seconds), _MAX_STOP_GRACE_SEC)`).
/// `NaN` clamps to `0.0`, matching Python's `max(0.0, nan)` ordering;
/// `f64::clamp` would return `NaN`, so the max/min pair is intentional.
#[allow(clippy::manual_clamp)]
pub fn clamp_stop_grace(grace: f64) -> f64 {
    grace.max(0.0).min(MAX_STOP_GRACE_SEC)
}

/// Default hard cutoff: `max(4× soft, soft + 600)`, capped at 3600s.
///
/// Parity: `_compute_hard_timeout`. Not agent-tunable.
pub fn compute_hard_timeout(soft: f64) -> f64 {
    (soft * 4.0)
        .max(soft + 600.0)
        .min(RUN_PARALLEL_HARD_TIMEOUT_CAP)
}

/// The validated arguments of `stop_worker`.
#[derive(Clone, Debug, PartialEq)]
pub struct StopArgs {
    pub reason: String,
    pub grace_seconds: f64,
}

/// Apply `stop_worker` defaults and clamps.
pub fn stop_args(reason: Option<&str>, grace_seconds: Option<f64>) -> StopArgs {
    StopArgs {
        reason: reason.unwrap_or("Stopped by queen").to_string(),
        grace_seconds: clamp_stop_grace(grace_seconds.unwrap_or(DEFAULT_STOP_GRACE_SEC)),
    }
}

/// The `[STOP REQUESTED]` inject sent to each live worker.
pub fn stop_inject(reason: &str, grace_seconds: f64) -> String {
    let grace = clamp_stop_grace(grace_seconds);
    format!(
        "[STOP REQUESTED] {reason}. Call report_to_parent immediately with your latest progress, decisions, and partial findings. You have ~{grace:.0}s before a hard stop — anything not reported by then will be lost."
    )
}

/// The `stop_worker` result envelope.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct StopReport {
    pub workers_stopped: usize,
    pub queued_stopped: usize,
    pub playbooks_stopped: Vec<String>,
    pub reports: Vec<Value>,
    pub timers_paused: bool,
    pub reason: String,
    pub errors: Vec<String>,
}

impl StopReport {
    /// The `status` field: `stopped` when anything halted, else
    /// `no_active_workers`.
    ///
    /// Parity: `stop_worker` return value (`workers + playbooks`).
    pub fn status(&self) -> &'static str {
        if self.workers_stopped + self.playbooks_stopped.len() > 0 {
            "stopped"
        } else {
            "no_active_workers"
        }
    }

    /// Render the JSON string returned to the model.
    pub fn to_json_string(&self) -> String {
        let errors = if self.errors.is_empty() {
            Value::Null
        } else {
            json!(self.errors)
        };
        json!({
            "status": self.status(),
            "workers_stopped": self.workers_stopped,
            "queued_stopped": self.queued_stopped,
            "playbooks_stopped": self.playbooks_stopped,
            "reports": self.reports,
            "timers_paused": self.timers_paused,
            "reason": self.reason,
            "errors": errors,
        })
        .to_string()
    }
}

/// One worker task spec for `run_worker`.
#[derive(Clone, Debug, PartialEq)]
pub struct WorkerTask {
    pub task: String,
    pub data: Option<Map<String, Value>>,
    pub goal: Option<String>,
    pub preload_tools: Vec<String>,
}

/// A validated `run_worker` call.
#[derive(Clone, Debug, PartialEq)]
pub enum RunWorkerMode {
    /// Spawn fresh workers.
    Spawn(Vec<WorkerTask>),
    /// Resume stopped workers by id.
    Resume(Vec<String>),
}

/// A validated `run_worker` request.
#[derive(Clone, Debug, PartialEq)]
pub struct RunWorkerRequest {
    pub mode: RunWorkerMode,
    pub timeout: Option<f64>,
    pub max_iterations: Option<i64>,
    pub tool_call_lifetime_budget: Option<i64>,
    pub guidance: Option<String>,
}

/// Raw `run_worker` inputs before validation.
#[derive(Clone, Debug, Default)]
pub struct RawRunWorkerArgs<'a> {
    pub tasks: Option<&'a Value>,
    pub resume_worker_ids: Option<&'a Value>,
    pub timeout: Option<f64>,
    pub max_iterations: Option<i64>,
    pub tool_call_lifetime_budget: Option<i64>,
    pub guidance: Option<&'a str>,
}

fn invalid_argument(text: impl Into<String>) -> QueenError {
    QueenError::InvalidArgument(text.into())
}

/// Validate a `run_worker` call.
///
/// Parity: `run_worker`'s up-front mode checks: spawn (`tasks`) and resume
/// (`resume_worker_ids`) are mutually exclusive, each must be a non-empty
/// list, and each task needs a non-empty `task` string.
pub fn parse_run_worker(raw: RawRunWorkerArgs<'_>) -> Result<RunWorkerRequest, QueenError> {
    if let Some(max_iterations) = raw.max_iterations
        && !(1..=1000).contains(&max_iterations)
    {
        return Err(invalid_argument(
            "max_iterations must be between 1 and 1000",
        ));
    }
    if let Some(budget) = raw.tool_call_lifetime_budget
        && !(0..=2000).contains(&budget)
    {
        return Err(invalid_argument(
            "tool_call_lifetime_budget must be between 0 and 2000",
        ));
    }
    let resume_mode = raw.resume_worker_ids.is_some();
    let tasks_non_empty = raw
        .tasks
        .and_then(Value::as_array)
        .is_some_and(|tasks| !tasks.is_empty());
    if resume_mode && tasks_non_empty {
        return Err(invalid_argument(
            "Pass either 'tasks' (spawn) or 'resume_worker_ids' (resume), not both.",
        ));
    }
    let mode = if resume_mode {
        let Some(items) = raw.resume_worker_ids.and_then(Value::as_array) else {
            return Err(invalid_argument(
                "resume_worker_ids must be a non-empty list of worker_id strings",
            ));
        };
        if items.is_empty() {
            return Err(invalid_argument(
                "resume_worker_ids must be a non-empty list of worker_id strings",
            ));
        }
        let mut ids = Vec::with_capacity(items.len());
        for item in items {
            let Some(id) = item.as_str() else {
                return Err(invalid_argument(
                    "resume_worker_ids must be a non-empty list of worker_id strings",
                ));
            };
            ids.push(id.to_string());
        }
        RunWorkerMode::Resume(ids)
    } else {
        let Some(items) = raw.tasks.and_then(Value::as_array) else {
            return Err(invalid_argument(
                "tasks must be a non-empty list of {task, data?} dicts",
            ));
        };
        if items.is_empty() {
            return Err(invalid_argument(
                "tasks must be a non-empty list of {task, data?} dicts",
            ));
        }
        let mut tasks = Vec::with_capacity(items.len());
        for (index, item) in items.iter().enumerate() {
            let Some(object) = item.as_object() else {
                return Err(invalid_argument(format!(
                    "tasks[{index}] must be an object with a 'task' string"
                )));
            };
            let task = object
                .get("task")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            if task.is_empty() {
                return Err(invalid_argument(format!(
                    "tasks[{index}].task must be a non-empty string"
                )));
            }
            let data = match object.get("data") {
                None | Some(Value::Null) => None,
                Some(Value::Object(map)) => Some(map.clone()),
                Some(_) => {
                    return Err(invalid_argument(format!(
                        "tasks[{index}].data must be an object"
                    )));
                }
            };
            let goal = object
                .get("goal")
                .and_then(Value::as_str)
                .map(str::to_string);
            let preload_tools = match object.get("preload_tools") {
                None | Some(Value::Null) => Vec::new(),
                Some(Value::Array(tools)) => {
                    let mut out = Vec::with_capacity(tools.len());
                    for tool in tools {
                        let Some(tool) = tool.as_str() else {
                            return Err(invalid_argument(format!(
                                "tasks[{index}].preload_tools must be an array of strings"
                            )));
                        };
                        out.push(tool.to_string());
                    }
                    out
                }
                Some(_) => {
                    return Err(invalid_argument(format!(
                        "tasks[{index}].preload_tools must be an array of strings"
                    )));
                }
            };
            tasks.push(WorkerTask {
                task: task.to_string(),
                data,
                goal,
                preload_tools,
            });
        }
        RunWorkerMode::Spawn(tasks)
    };
    Ok(RunWorkerRequest {
        mode,
        timeout: raw.timeout,
        max_iterations: raw.max_iterations,
        tool_call_lifetime_budget: raw.tool_call_lifetime_budget,
        guidance: raw.guidance.map(str::to_string),
    })
}

/// The `get_worker_status` focus options.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkerStatusFocus {
    Activity,
    Memory,
    Tools,
    Issues,
    Progress,
    Full,
}

impl WorkerStatusFocus {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim() {
            "activity" => Some(Self::Activity),
            "memory" => Some(Self::Memory),
            "tools" => Some(Self::Tools),
            "issues" => Some(Self::Issues),
            "progress" => Some(Self::Progress),
            "full" => Some(Self::Full),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Activity => "activity",
            Self::Memory => "memory",
            Self::Tools => "tools",
            Self::Issues => "issues",
            Self::Progress => "progress",
            Self::Full => "full",
        }
    }
}

/// Validate `get_worker_status` inputs: `(focus, last_n)`.
///
/// Parity: the handler's unknown-focus message; `last_n` defaults to 20.
pub fn worker_status_args(
    focus: Option<&str>,
    last_n: Option<i64>,
) -> Result<(Option<WorkerStatusFocus>, i64), QueenError> {
    let focus = match focus {
        None => None,
        Some(raw) if raw.trim().is_empty() => None,
        Some(raw) => Some(WorkerStatusFocus::parse(raw).ok_or_else(|| {
            invalid_argument(format!(
                "Unknown focus '{raw}'. Valid options: activity, memory, tools, issues, progress, full."
            ))
        })?),
    };
    Ok((focus, last_n.unwrap_or(DEFAULT_STATUS_LAST_N)))
}

/// The `suggest_colony` payload.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ColonySuggestion {
    pub colony_id: String,
    pub reason: String,
}

/// Validate `suggest_colony`'s proposed slug.
pub fn suggest_colony_args(
    colony_id: &str,
    reason: Option<&str>,
) -> Result<ColonySuggestion, QueenError> {
    let colony_id = colony_id.trim();
    if !is_valid_colony_name(colony_id) {
        return Err(invalid_argument(
            "colony_id must be lowercase letters, digits, and underscores only",
        ));
    }
    if colony_id.len() > COLONY_NAME_MAX_LEN {
        return Err(invalid_argument(format!(
            "colony_id must be at most {COLONY_NAME_MAX_LEN} characters"
        )));
    }
    Ok(ColonySuggestion {
        colony_id: colony_id.to_string(),
        reason: reason.unwrap_or("").to_string(),
    })
}

/// One task spec for `task_create` (`subject` required).
#[derive(Clone, Debug, PartialEq)]
pub struct PlanTaskEntry {
    pub subject: String,
    pub description: Option<String>,
    pub active_form: Option<String>,
    pub metadata: Option<Map<String, Value>>,
}

/// Validated `task_create` arguments.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TaskCreateArgs {
    pub goal: Option<String>,
    pub tasks: Vec<PlanTaskEntry>,
}

/// Validate `task_create`'s `tasks` array.
///
/// Parity: `session_tools.py::_create_schema` and the handler's up-front
/// "task_create requires a non-empty `tasks` array." error.
pub fn parse_task_create(
    tasks: Option<&Value>,
    goal: Option<&str>,
) -> Result<TaskCreateArgs, QueenError> {
    let Some(items) = tasks.and_then(Value::as_array) else {
        return Err(invalid_argument(
            "task_create requires a non-empty `tasks` array.",
        ));
    };
    if items.is_empty() {
        return Err(invalid_argument(
            "task_create requires a non-empty `tasks` array.",
        ));
    }
    let mut parsed = Vec::with_capacity(items.len());
    for (index, item) in items.iter().enumerate() {
        let Some(object) = item.as_object() else {
            return Err(invalid_argument(format!(
                "tasks[{index}] must be an object with a 'subject' string"
            )));
        };
        let subject = object
            .get("subject")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        if subject.is_empty() {
            return Err(invalid_argument(format!(
                "tasks[{index}].subject must be a non-empty string"
            )));
        }
        let metadata = match object.get("metadata") {
            None | Some(Value::Null) => None,
            Some(Value::Object(map)) => Some(map.clone()),
            Some(_) => {
                return Err(invalid_argument(format!(
                    "tasks[{index}].metadata must be an object"
                )));
            }
        };
        parsed.push(PlanTaskEntry {
            subject: subject.to_string(),
            description: object
                .get("description")
                .and_then(Value::as_str)
                .map(str::to_string),
            active_form: object
                .get("active_form")
                .and_then(Value::as_str)
                .map(str::to_string),
            metadata,
        });
    }
    Ok(TaskCreateArgs {
        goal: goal
            .map(str::trim)
            .filter(|goal| !goal.is_empty())
            .map(str::to_string),
        tasks: parsed,
    })
}

fn object_schema(properties: Value, required: &[&str]) -> Value {
    json!({
        "type": "object",
        "properties": properties,
        "required": required,
    })
}

/// The lifecycle tool definitions exposed to the queen model.
///
/// Searchable-tool handling (`search_tools`) is built from `QueenPhaseState`
/// in the runtime and is intentionally absent here.
pub fn lifecycle_tool_definitions() -> Vec<hive_tools::Tool> {
    use hive_tools::Tool;

    let stop_worker = Tool::new(
        "stop_worker",
        "Halt ALL colony work and pause timers. Cancels running playbook convergence loops, then stops every active worker — including queued ones. Live workers first receive a [STOP REQUESTED] inject asking for a report; workers that do not report within grace_seconds are force-stopped. Call once and report the result; do not retry in a loop. `grace_seconds` is clamped to [0, 25]; pass 0 for an immediate hard stop.",
        object_schema(
            json!({
                "reason": {
                    "type": "string",
                    "description": "Why the workers are being stopped; surfaced in the stop inject."
                },
                "grace_seconds": {
                    "type": "number",
                    "description": "Seconds to wait for a report before force-stopping. Clamped to [0, 25]; omit for a short window, 0 for an immediate hard stop."
                }
            }),
            &[],
        ),
    );

    let run_worker = Tool::new(
        "run_worker",
        "Spawn N parallel workers (or resume stopped ones) and return immediately. Workers report back as [WORKER_REPORT] turns. Pass either `tasks` (spawn) or `resume_worker_ids` (resume), never both. `timeout` is a SOFT deadline (default 600s); the hard cutoff is derived and not agent-tunable.",
        object_schema(
            json!({
                "tasks": {
                    "type": "array",
                    "minItems": 1,
                    "description": "Task specs to fan out. Each task string becomes the worker's initial user message; keep it per-worker unique.",
                    "items": {
                        "type": "object",
                        "properties": {
                            "task": {"type": "string", "description": "Task description for the worker."},
                            "data": {"type": "object", "description": "Optional structured input fields."},
                            "goal": {"type": "string", "description": "One-sentence end-user description shown as the worker's title."},
                            "preload_tools": {"type": "array", "items": {"type": "string"}, "description": "Tool names to pre-load into the worker's eager set."}
                        },
                        "required": ["task"]
                    }
                },
                "max_iterations": {"type": "integer", "minimum": 1, "maximum": 1000, "description": "Cap on each worker's AgentLoop iterations."},
                "timeout": {"type": "number", "description": "SOFT deadline in seconds; default 600."},
                "tool_call_lifetime_budget": {"type": "integer", "minimum": 0, "maximum": 2000, "description": "Cap on each worker's cumulative tool calls across turns."},
                "resume_worker_ids": {"type": "array", "items": {"type": "string"}, "minItems": 1, "description": "RESUME mode: worker ids that stopped before reporting."},
                "guidance": {"type": "string", "description": "RESUME mode: one steering instruction injected into every resumed worker."}
            }),
            &[],
        ),
    );

    let get_worker_status = Tool::new(
        "get_worker_status",
        "Check on the loaded graph. Returns a brief prose summary by default; use `focus` to drill into activity, memory, tools, issues, progress, or full JSON. For a playbook run use get_playbook_status(run_id=...) instead.",
        object_schema(
            json!({
                "focus": {
                    "type": "string",
                    "enum": ["activity", "memory", "tools", "issues", "progress", "full"],
                    "description": "Aspect to inspect. Omit for a brief summary."
                },
                "last_n": {"type": "integer", "description": "Recent events per category (default 20). Only for activity, tools, full."}
            }),
            &[],
        ),
    );

    let inject_message = Tool::new(
        "inject_message",
        "Send a message to the running graph. The message is injected into the graph's active node conversation. Use this to relay user instructions or concerns. The graph must be running.",
        object_schema(
            json!({"content": {"type": "string", "description": "Message content to send to the graph"}}),
            &["content"],
        ),
    );

    let list_worker_questions = Tool::new(
        "list_worker_questions",
        "List all worker escalations currently awaiting your reply. Each entry has a request_id that you pass to reply_to_worker().",
        object_schema(json!({}), &[]),
    );

    let reply_to_worker = Tool::new(
        "reply_to_worker",
        "Reply to a specific worker escalation. The reply is injected into the identified worker's conversation so it can resume. Use list_worker_questions() to discover pending request_ids.",
        object_schema(
            json!({
                "request_id": {"type": "string", "description": "The escalation request_id from list_worker_questions."},
                "reply": {"type": "string", "description": "Guidance or answer text to hand back to the worker."}
            }),
            &["request_id", "reply"],
        ),
    );

    let set_trigger = Tool::new(
        "set_trigger",
        "Activate a trigger (timer) so it fires periodically. Use trigger_id of an available trigger, or provide trigger_type + trigger_config to create a custom one. A task must be configured before activation — either pre-set on the trigger or provided here.",
        object_schema(
            json!({
                "trigger_id": {"type": "string", "description": "ID of the trigger to activate (from list_triggers) or a new custom ID"},
                "trigger_type": {"type": "string", "description": "Type of trigger ('timer'). Only needed for custom triggers."},
                "trigger_config": {"type": "object", "description": "Config for the trigger. Timer: {cron: '*/5 * * * *'} or {interval_minutes: 5}."},
                "task": {"type": "string", "description": "The task/instructions for the worker when this trigger fires."}
            }),
            &["trigger_id"],
        ),
    );

    let remove_trigger = Tool::new(
        "remove_trigger",
        "Deactivate an active trigger. The trigger stops firing but remains available for re-activation.",
        object_schema(
            json!({"trigger_id": {"type": "string", "description": "ID of the trigger to deactivate"}}),
            &["trigger_id"],
        ),
    );

    let list_triggers = Tool::new(
        "list_triggers",
        "List all available triggers (from the loaded worker) and their active/inactive status.",
        object_schema(json!({}), &[]),
    );

    let suggest_colony = Tool::new(
        "suggest_colony",
        "Propose forking this chat into a colony when the user wants persistent, recurring, headless, or parallel work. The frontend opens a Create Colony popup pre-filled with your colony_id and reason; the current queen is auto-selected. Use a clean lowercase-snake_case slug.",
        object_schema(
            json!({
                "colony_id": {"type": "string", "description": "Lowercase snake_case colony slug (e.g. morning_hn_digest)."},
                "reason": {"type": "string", "description": "Why a colony is the right shape for this work."}
            }),
            &["colony_id"],
        ),
    );

    let task_create = Tool::new(
        "task_create",
        "Create one or more tasks atomically for the session task list. The plan renders as a live widget. The first task_create of a session must also pass `goal`.",
        object_schema(
            json!({
                "goal": {"type": "string", "description": "One-sentence statement of what this plan is for, in the user's terms."},
                "tasks": {
                    "type": "array",
                    "minItems": 1,
                    "items": {
                        "type": "object",
                        "properties": {
                            "subject": {"type": "string", "description": "Imperative title (e.g. 'Crawl target URL')."},
                            "description": {"type": "string"},
                            "active_form": {"type": "string", "description": "Present-continuous label shown while in_progress."},
                            "metadata": {"type": "object"}
                        },
                        "required": ["subject"]
                    }
                }
            }),
            &["tasks"],
        ),
    );

    let task_statuses: Vec<Value> = hive_tasks::TaskStatus::ALL
        .iter()
        .map(|status| serde_json::to_value(status).unwrap_or(Value::Null))
        .collect();

    let task_update = Tool::new(
        "task_update",
        "Update ONE task on the session task list. Mark a task in_progress before starting and completed as soon as it finishes.",
        object_schema(
            json!({
                "task_id": {"type": "string"},
                "status": {"type": "string", "enum": task_statuses},
                "subject": {"type": "string"},
                "description": {"type": "string"},
                "active_form": {"type": "string"}
            }),
            &["task_id"],
        ),
    );

    let task_list = Tool::new(
        "task_list",
        "List the session task list, including the stored goal.",
        object_schema(json!({}), &[]),
    );

    let task_get = Tool::new(
        "task_get",
        "Get one task from the session task list by id.",
        object_schema(json!({"task_id": {"type": "string"}}), &["task_id"]),
    );

    vec![
        suggest_colony,
        stop_worker,
        run_worker,
        get_worker_status,
        inject_message,
        list_worker_questions,
        reply_to_worker,
        set_trigger,
        remove_trigger,
        list_triggers,
        task_create,
        task_update,
        task_list,
        task_get,
    ]
}

/// The sorted names of [`lifecycle_tool_definitions`].
pub fn lifecycle_tool_names() -> BTreeSet<String> {
    lifecycle_tool_definitions()
        .into_iter()
        .map(|tool| tool.name)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::selector::DEFAULT_COLONY_NAME;

    #[test]
    fn legacy_phase_reexport_matches_phase_module() {
        assert_eq!(
            normalize_legacy_phase(Some("working")).as_deref(),
            Some("colony")
        );
        assert_eq!(QUEEN_PHASES, ["independent", "colony"]);
    }

    #[test]
    fn stop_grace_clamps_including_nan() {
        assert_eq!(clamp_stop_grace(-1.0), 0.0);
        assert_eq!(clamp_stop_grace(12.0), 12.0);
        assert_eq!(clamp_stop_grace(99.0), 25.0);
        assert_eq!(clamp_stop_grace(f64::NAN), 0.0);
        let args = stop_args(None, None);
        assert_eq!(args.reason, "Stopped by queen");
        assert_eq!(args.grace_seconds, DEFAULT_STOP_GRACE_SEC);
        let args = stop_args(Some("user asked"), Some(100.0));
        assert_eq!(args.reason, "user asked");
        assert_eq!(args.grace_seconds, 25.0);
    }

    #[test]
    fn hard_timeout_derivation_is_bounded() {
        assert_eq!(compute_hard_timeout(600.0), 2400.0);
        assert_eq!(compute_hard_timeout(100.0), 700.0);
        assert_eq!(compute_hard_timeout(2000.0), RUN_PARALLEL_HARD_TIMEOUT_CAP);
    }

    #[test]
    fn stop_report_status_and_error_null() {
        let report = StopReport {
            workers_stopped: 2,
            queued_stopped: 1,
            reason: "pause".into(),
            ..StopReport::default()
        };
        let value: Value = serde_json::from_str(&report.to_json_string()).unwrap();
        assert_eq!(value["status"], "stopped");
        assert_eq!(value["workers_stopped"], 2);
        assert!(value["errors"].is_null());

        let mut report = StopReport::default();
        report.playbooks_stopped.push("pb".into());
        assert_eq!(report.status(), "stopped");
        report.playbooks_stopped.clear();
        assert_eq!(report.status(), "no_active_workers");
        report.errors.push("boom".into());
        let value: Value = serde_json::from_str(&report.to_json_string()).unwrap();
        assert_eq!(value["errors"][0], "boom");
    }

    #[test]
    fn stop_inject_mentions_reason_and_clamped_grace() {
        let text = stop_inject("user asked", 99.0);
        assert!(text.contains("[STOP REQUESTED] user asked."));
        assert!(text.contains("~25s before a hard stop"));
    }

    #[test]
    fn run_worker_rejects_both_modes_and_empty_lists() {
        let tasks = json!([{"task": "a"}]);
        let resume = json!(["w1"]);
        let error = parse_run_worker(RawRunWorkerArgs {
            tasks: Some(&tasks),
            resume_worker_ids: Some(&resume),
            ..RawRunWorkerArgs::default()
        })
        .unwrap_err();
        assert!(error.to_string().contains("not both"));

        let empty = json!([]);
        let error = parse_run_worker(RawRunWorkerArgs {
            resume_worker_ids: Some(&empty),
            ..RawRunWorkerArgs::default()
        })
        .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("resume_worker_ids must be a non-empty list")
        );

        let error = parse_run_worker(RawRunWorkerArgs {
            tasks: Some(&empty),
            ..RawRunWorkerArgs::default()
        })
        .unwrap_err();
        assert!(error.to_string().contains("tasks must be a non-empty list"));
    }

    #[test]
    fn run_worker_parses_spawn_and_resume() {
        let tasks = json!([
            {"task": "slice one", "data": {"id": 1}, "goal": "Do one", "preload_tools": ["t"]},
            {"task": "slice two"}
        ]);
        let request = parse_run_worker(RawRunWorkerArgs {
            tasks: Some(&tasks),
            timeout: Some(30.0),
            max_iterations: Some(5),
            tool_call_lifetime_budget: Some(0),
            guidance: Some("ignored"),
            ..RawRunWorkerArgs::default()
        })
        .unwrap();
        assert_eq!(request.timeout, Some(30.0));
        assert_eq!(request.max_iterations, Some(5));
        match request.mode {
            RunWorkerMode::Spawn(parsed) => {
                assert_eq!(parsed.len(), 2);
                assert_eq!(parsed[0].task, "slice one");
                assert_eq!(parsed[0].data.as_ref().unwrap()["id"], 1);
                assert_eq!(parsed[0].goal.as_deref(), Some("Do one"));
                assert_eq!(parsed[0].preload_tools, vec!["t"]);
                assert!(parsed[1].data.is_none());
            }
            RunWorkerMode::Resume(_) => panic!("expected spawn"),
        }

        let resume = json!(["w1", "w2"]);
        let request = parse_run_worker(RawRunWorkerArgs {
            resume_worker_ids: Some(&resume),
            guidance: Some("try the API"),
            ..RawRunWorkerArgs::default()
        })
        .unwrap();
        assert_eq!(request.guidance.as_deref(), Some("try the API"));
        assert_eq!(
            request.mode,
            RunWorkerMode::Resume(vec!["w1".into(), "w2".into()])
        );
    }

    #[test]
    fn run_worker_validates_task_shape_and_ranges() {
        let bad_task = json!([{"task": "  "}]);
        let error = parse_run_worker(RawRunWorkerArgs {
            tasks: Some(&bad_task),
            ..RawRunWorkerArgs::default()
        })
        .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("tasks[0].task must be a non-empty string")
        );

        let bad_data = json!([{"task": "x", "data": []}]);
        let error = parse_run_worker(RawRunWorkerArgs {
            tasks: Some(&bad_data),
            ..RawRunWorkerArgs::default()
        })
        .unwrap_err();
        assert!(error.to_string().contains("data must be an object"));

        let tasks = json!([{"task": "x"}]);
        let error = parse_run_worker(RawRunWorkerArgs {
            tasks: Some(&tasks),
            max_iterations: Some(1001),
            ..RawRunWorkerArgs::default()
        })
        .unwrap_err();
        assert!(error.to_string().contains("max_iterations"));

        let error = parse_run_worker(RawRunWorkerArgs {
            tasks: Some(&tasks),
            tool_call_lifetime_budget: Some(-1),
            ..RawRunWorkerArgs::default()
        })
        .unwrap_err();
        assert!(error.to_string().contains("tool_call_lifetime_budget"));
    }

    #[test]
    fn worker_status_args_validate_focus_and_default_last_n() {
        let (focus, last_n) = worker_status_args(None, None).unwrap();
        assert!(focus.is_none());
        assert_eq!(last_n, DEFAULT_STATUS_LAST_N);
        let (focus, last_n) = worker_status_args(Some("full"), Some(5)).unwrap();
        assert_eq!(focus, Some(WorkerStatusFocus::Full));
        assert_eq!(last_n, 5);
        let error = worker_status_args(Some("bogus"), None).unwrap_err();
        assert!(error.to_string().contains("Unknown focus 'bogus'"));
        assert_eq!(
            WorkerStatusFocus::parse("activity").unwrap().as_str(),
            "activity"
        );
    }

    #[test]
    fn suggest_colony_validates_slug() {
        let suggestion = suggest_colony_args(" morning_hn ", Some("recurring")).unwrap();
        assert_eq!(suggestion.colony_id, "morning_hn");
        assert_eq!(suggestion.reason, "recurring");
        assert!(suggest_colony_args("Morning HN", None).is_err());
        assert!(suggest_colony_args("李雷", None).is_err());
        let long = "a".repeat(65);
        assert!(suggest_colony_args(&long, None).is_err());
        assert_eq!(
            suggest_colony_args(DEFAULT_COLONY_NAME, None)
                .unwrap()
                .colony_id,
            DEFAULT_COLONY_NAME
        );
    }

    #[test]
    fn task_create_parses_subjects_and_metadata() {
        let tasks = json!([
            {"subject": "爬取目标", "description": "d", "active_form": "爬取中", "metadata": {"k": 1}},
            {"subject": "Verify"}
        ]);
        let args = parse_task_create(Some(&tasks), Some("  Ship the port  ")).unwrap();
        assert_eq!(args.goal.as_deref(), Some("Ship the port"));
        assert_eq!(args.tasks[0].subject, "爬取目标");
        assert_eq!(args.tasks[0].metadata.as_ref().unwrap()["k"], 1);
        assert_eq!(args.tasks[1].subject, "Verify");
        assert!(args.tasks[1].metadata.is_none());
    }

    #[test]
    fn task_create_rejects_empty_and_missing_subject() {
        let empty = json!([]);
        let error = parse_task_create(Some(&empty), None).unwrap_err();
        assert!(error.to_string().contains("non-empty `tasks` array"));
        assert!(parse_task_create(None, None).is_err());

        let missing = json!([{"description": "no subject"}]);
        let error = parse_task_create(Some(&missing), None).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("tasks[0].subject must be a non-empty string")
        );

        let bad_metadata = json!([{"subject": "s", "metadata": []}]);
        let error = parse_task_create(Some(&bad_metadata), None).unwrap_err();
        assert!(error.to_string().contains("metadata must be an object"));
    }

    #[test]
    fn definitions_cover_expected_names_and_schemas() {
        let definitions = lifecycle_tool_definitions();
        let names: BTreeSet<String> = definitions.iter().map(|tool| tool.name.clone()).collect();
        assert_eq!(
            names,
            QUEEN_LIFECYCLE_TOOL_NAMES
                .iter()
                .map(|n| (*n).to_string())
                .collect()
        );
        assert_eq!(names, lifecycle_tool_names());
        for tool in &definitions {
            assert_eq!(tool.parameters["type"], "object", "{}", tool.name);
        }

        let stop = definitions
            .iter()
            .find(|tool| tool.name == "stop_worker")
            .unwrap();
        assert!(
            stop.parameters["properties"]["grace_seconds"]["description"]
                .as_str()
                .unwrap()
                .contains("[0, 25]")
        );

        let run = definitions
            .iter()
            .find(|tool| tool.name == "run_worker")
            .unwrap();
        assert_eq!(
            run.parameters["properties"]["tasks"]["items"]["required"][0],
            "task"
        );
        assert_eq!(run.parameters["properties"]["max_iterations"]["minimum"], 1);

        let suggest = definitions
            .iter()
            .find(|tool| tool.name == "suggest_colony")
            .unwrap();
        assert_eq!(suggest.parameters["required"][0], "colony_id");

        let create = definitions
            .iter()
            .find(|tool| tool.name == "task_create")
            .unwrap();
        assert_eq!(create.parameters["properties"]["tasks"]["minItems"], 1);

        let status = definitions
            .iter()
            .find(|tool| tool.name == "get_worker_status")
            .unwrap();
        assert_eq!(
            status.parameters["properties"]["focus"]["enum"]
                .as_array()
                .unwrap()
                .len(),
            6
        );
    }

    #[test]
    fn plan_tools_are_a_subset_of_lifecycle_names() {
        let names = lifecycle_tool_names();
        for tool in PLAN_TOOL_NAMES {
            assert!(names.contains(tool), "{tool}");
        }
    }
}
