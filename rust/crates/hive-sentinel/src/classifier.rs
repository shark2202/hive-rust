//! Nudge-vs-escalate classifier for a parked colony queen.
//!
//! The queen often pauses *before its goal is done* — a progress paragraph
//! ending in "shall we continue?", or an `ask_user` that does the same. When
//! work remains, most of these are spurious permission-seeking the harness
//! should push through (`continue`). A few are genuine blockers a human must
//! resolve (`needs_human`): an expired login, a crashed browser, an ambiguous
//! requirement the agent cannot decide. `ParkReason` alone cannot tell these
//! apart, so a cheap one-shot LLM decides, grounded in the goal, open tasks,
//! the queen's last message, pending questions, the user's most recent steer
//! and recent tool errors. Hard blockers are decided before this is called.
//!
//! Parity: `framework/sentinel/classifier.py`.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use serde_json::{Map, Value};

pub use crate::pycompat::{format_elapsed, format_running_workers};
use crate::pycompat::{py_str, truncate_chars};

/// Boxed, `Send` future used by the async seams.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Verdict: keep going.
pub const VERDICT_CONTINUE: &str = "continue";
/// Verdict: a human is genuinely needed.
pub const VERDICT_NEEDS_HUMAN: &str = "needs_human";
/// Verdict: the goal is complete.
pub const VERDICT_DONE: &str = "done";

/// Everything the classifier (and the escalation message) needs.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ParkContext {
    /// Why the loop parked (`ask_user`, `turn_done`, …).
    pub park_reason: String,
    /// The session's goal, if recorded.
    pub goal: Option<String>,
    /// Open (not completed/archived) task subjects.
    pub open_tasks: Vec<String>,
    /// The queen's last message.
    pub last_assistant_text: String,
    /// The user's most recent message. Empty when the last turn was the
    /// queen's.
    pub recent_user_text: String,
    /// Explicit questions the queen asked.
    pub pending_questions: Vec<Map<String, Value>>,
    /// Recent tool errors.
    pub recent_errors: Vec<String>,
    /// Live worker snapshot at park time; a queen idling while its fan-out is
    /// still running is waiting, not stalled.
    pub running_workers: Vec<Map<String, Value>>,
    /// Precomputed deterministic hard-blocker signal; when true the source
    /// escalates without calling the classifier.
    pub hard_blocker: bool,
}

impl ParkContext {
    /// The goal or the empty string when unset.
    pub fn goal_text(&self) -> &str {
        self.goal.as_deref().unwrap_or("")
    }
}

/// The classifier's decision.
#[derive(Clone, Debug, PartialEq)]
pub struct ClassifierVerdict {
    /// [`VERDICT_CONTINUE`], [`VERDICT_NEEDS_HUMAN`] or [`VERDICT_DONE`].
    pub verdict: String,
    /// One short sentence.
    pub reason: String,
    /// True when this is the conservative fallback after a classifier failure
    /// (or with no LLM at all). Callers that would act on `continue` (e.g.
    /// emit a nudge) must skip instead.
    pub errored: bool,
}

impl ClassifierVerdict {
    /// Whether the verdict escalates.
    pub fn needs_human(&self) -> bool {
        self.verdict == VERDICT_NEEDS_HUMAN
    }

    /// Whether the verdict is a completion report.
    pub fn is_done(&self) -> bool {
        self.verdict == VERDICT_DONE
    }
}

/// One chat message sent to the classifier.
#[derive(Clone, Debug, PartialEq)]
pub struct ChatMessage {
    /// `"user"` / `"system"` / `"assistant"`.
    pub role: String,
    /// Message text.
    pub content: String,
}

/// A one-shot completion request (the subset of the LLM provider Sentinel
/// uses).
#[derive(Clone, Debug, PartialEq)]
pub struct CompletionRequest {
    /// Conversation messages.
    pub messages: Vec<ChatMessage>,
    /// System prompt.
    pub system: String,
    /// Output-token cap (`get_aux_max_tokens`).
    pub max_tokens: i64,
    /// Ask for a JSON object response.
    pub json_mode: bool,
}

/// A one-shot completion response.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Completion {
    /// Response text.
    pub content: String,
}

/// The LLM seam: a one-shot JSON-mode completion. Hosts wire the real provider;
/// tests use a scripted fake (ADR-012).
pub trait Completer: Send + Sync {
    /// Complete `request`. Errors are opaque strings (the caller's fallback
    /// does not branch on the provider).
    fn acomplete(&self, request: CompletionRequest) -> BoxFuture<'_, Result<Completion, String>>;
}

pub(crate) const SYSTEM_PROMPT: &str = "You are the supervisor of an autonomous agent (the 'queen') that is working toward a goal with a task list. The queen has paused. Decide whether it should keep going on its own, or whether a human is genuinely needed.\n\nAnswer 'continue' when the pause is just the queen seeking permission or reporting progress while work clearly remains (e.g. 'shall I continue?', 'should I proceed to the next batch?'). The queen has standing authority to finish its goal without asking.\nAnswer 'needs_human' ONLY for a genuine blocker the queen cannot resolve alone: expired/invalid login or credentials, a crashed or unavailable tool/browser, missing information only the human has, or a real decision with materially different outcomes. When unsure and work can still proceed, prefer 'continue'.\nAnswer 'done' when the queen has clearly COMPLETED its goal — all work finished and a final result or summary delivered, with nothing left to do (e.g. a closing report, a final scoreboard, 'all done'). Judge completion from the goal, the absence of remaining work, and the queen's last message — never from an empty task list alone (a queen can stall before it ever records tasks).\nBLOCKED-REMAINDER — when the goal is substantially complete but a remainder is blocked by something the queen cannot resolve on its own (an external limit it has hit — rate/credit/quota/InMail/monthly limit — billing, exhausted capacity, or a dependency outside its control), do NOT answer 'continue': continuing is futile because the work cannot make progress. Answer 'done' if the queen has delivered a completion/closing report on what it finished, or 'needs_human' if the human must act on the blocker. 'continue' is ONLY for work that can actually progress now.\nEXCEPTION — user intent overrides standing authority: if the user's most recent message asked the queen to stop, pause, hold, wait for them, or hand control back, answer 'needs_human' even if work remains. (A message that merely redirects the work — 'stop using X, do Y instead' — is NOT a request to halt; keep going.)\nIf workers from an earlier fan-out are still running, an idle queen is normally just waiting for their reports — that is healthy autonomous progress, not a blocker: answer 'continue'.\n\nRespond ONLY with JSON: {\"verdict\": \"continue\" | \"needs_human\" | \"done\", \"reason\": \"<one short sentence>\"}";

fn question_value(question: &Map<String, Value>) -> String {
    match question.get("prompt") {
        Some(value) => py_str(value),
        None => py_str(&Value::Object(question.clone())),
    }
}

/// Assemble the user prompt sent to the classifier.
pub fn build_prompt(context: &ParkContext) -> String {
    let tasks = context
        .open_tasks
        .iter()
        .take(10)
        .map(|task| format!("- {task}"))
        .collect::<Vec<_>>()
        .join("\n");
    let tasks = if tasks.is_empty() {
        "(none recorded)".to_string()
    } else {
        tasks
    };

    let mut questions = String::new();
    if !context.pending_questions.is_empty() {
        let joined = context
            .pending_questions
            .iter()
            .take(5)
            .map(question_value)
            .collect::<Vec<_>>()
            .join("; ");
        questions = format!("\nExplicit question(s) the queen asked: {joined}");
    }

    let mut errors = String::new();
    if !context.recent_errors.is_empty() {
        let lines = context
            .recent_errors
            .iter()
            .take(5)
            .map(|error| format!("- {error}"))
            .collect::<Vec<_>>()
            .join("\n");
        errors = format!("\nRecent tool errors:\n{lines}");
    }

    let mut workers = String::new();
    if !context.running_workers.is_empty() {
        workers = format!(
            "\nWorkers still running ({}):\n{}",
            context.running_workers.len(),
            format_running_workers(&context.running_workers, 8)
        );
    }

    let mut user_message = String::new();
    if !context.recent_user_text.trim().is_empty() {
        user_message = format!(
            "\nUser's most recent message:\n\"\"\"\n{}\n\"\"\"",
            truncate_chars(&context.recent_user_text, 1500)
        );
    }

    let goal = if context.goal_text().is_empty() {
        "(no goal recorded)"
    } else {
        context.goal_text()
    };

    format!(
        "Goal: {goal}\nOpen tasks still to do:\n{tasks}\nPark reason: {}\nQueen's last message:\n\"\"\"\n{}\n\"\"\"{user_message}{questions}{errors}{workers}\n\nShould the queen continue on its own, or does it need a human?",
        context.park_reason,
        truncate_chars(&context.last_assistant_text, 1500)
    )
}

/// Emit the full classifier input + verdict as one structured line — the
/// canonical record for debugging spurious nudges/escalations.
fn log_decision(context: &ParkContext, verdict: &ClassifierVerdict) {
    let mut payload = Map::new();
    payload.insert(
        "verdict".to_string(),
        Value::String(verdict.verdict.clone()),
    );
    payload.insert("reason".to_string(), Value::String(verdict.reason.clone()));
    payload.insert(
        "park_reason".to_string(),
        Value::String(context.park_reason.clone()),
    );
    payload.insert(
        "goal".to_string(),
        context.goal.clone().map_or(Value::Null, Value::String),
    );
    payload.insert(
        "open_tasks".to_string(),
        Value::Array(
            context
                .open_tasks
                .iter()
                .map(|task| Value::String(task.clone()))
                .collect(),
        ),
    );
    payload.insert(
        "last_assistant_text".to_string(),
        Value::String(truncate_chars(&context.last_assistant_text, 1500).to_string()),
    );
    payload.insert(
        "recent_user_text".to_string(),
        Value::String(truncate_chars(&context.recent_user_text, 500).to_string()),
    );
    payload.insert(
        "pending_questions".to_string(),
        Value::Array(
            context
                .pending_questions
                .iter()
                .map(|question| Value::Object(question.clone()))
                .collect(),
        ),
    );
    payload.insert(
        "recent_errors".to_string(),
        Value::Array(
            context
                .recent_errors
                .iter()
                .take(5)
                .map(|error| Value::String(error.clone()))
                .collect(),
        ),
    );
    payload.insert(
        "running_workers".to_string(),
        Value::from(context.running_workers.len()),
    );
    payload.insert(
        "hard_blocker".to_string(),
        Value::Bool(context.hard_blocker),
    );
    eprintln!("[sentinel] classify_decision {}", Value::Object(payload));
}

fn errored(reason: &str) -> ClassifierVerdict {
    ClassifierVerdict {
        verdict: VERDICT_CONTINUE.to_string(),
        reason: reason.to_string(),
        errored: true,
    }
}

/// Classify an ambiguous park. On any failure it defaults to `continue` (keep
/// the colony moving; never raise a false alarm), flagged `errored` so the
/// caller can decline to nudge.
pub async fn classify_park(
    park: ParkContext,
    llm: Option<Arc<dyn Completer>>,
    max_tokens: i64,
) -> ClassifierVerdict {
    let Some(llm) = llm else {
        let verdict = errored("no llm available");
        log_decision(&park, &verdict);
        return verdict;
    };
    let request = CompletionRequest {
        messages: vec![ChatMessage {
            role: "user".to_string(),
            content: build_prompt(&park),
        }],
        system: SYSTEM_PROMPT.to_string(),
        max_tokens,
        json_mode: true,
    };
    let response = match llm.acomplete(request).await {
        Ok(response) => response,
        Err(_error) => {
            let verdict = errored("classifier error");
            log_decision(&park, &verdict);
            return verdict;
        }
    };
    let decoded: Value = match serde_json::from_str(response.content.trim()) {
        Ok(Value::Object(object)) => Value::Object(object),
        _ => {
            let verdict = errored("classifier error");
            log_decision(&park, &verdict);
            return verdict;
        }
    };
    let object = decoded.as_object().cloned().unwrap_or_default();
    let verdict_text = object
        .get("verdict")
        .map_or_else(String::new, py_str)
        .trim()
        .to_ascii_lowercase();
    let reason = object.get("reason").map_or_else(String::new, py_str);
    let verdict = match verdict_text.as_str() {
        VERDICT_NEEDS_HUMAN => VERDICT_NEEDS_HUMAN.to_string(),
        VERDICT_DONE => VERDICT_DONE.to_string(),
        _ => VERDICT_CONTINUE.to_string(),
    };
    let result = ClassifierVerdict {
        verdict,
        reason,
        errored: false,
    };
    log_decision(&park, &result);
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[derive(Default)]
    struct FakeCompleter {
        content: String,
        error: Option<String>,
        captured: Mutex<Option<CompletionRequest>>,
    }

    impl Completer for FakeCompleter {
        fn acomplete(
            &self,
            request: CompletionRequest,
        ) -> BoxFuture<'_, Result<Completion, String>> {
            *self
                .captured
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(request);
            let content = self.content.clone();
            let error = self.error.clone();
            Box::pin(async move {
                match error {
                    Some(error) => Err(error),
                    None => Ok(Completion { content }),
                }
            })
        }
    }

    fn context() -> ParkContext {
        ParkContext {
            park_reason: "turn_done".to_string(),
            goal: Some("enrich 1000 leads".to_string()),
            open_tasks: vec!["enrich batch 3".to_string()],
            last_assistant_text: "I've done 200. Shall I continue?".to_string(),
            ..ParkContext::default()
        }
    }

    fn fake(content: &str) -> Arc<FakeCompleter> {
        Arc::new(FakeCompleter {
            content: content.to_string(),
            ..FakeCompleter::default()
        })
    }

    // Parity: test_sentinel_classifier.py::test_needs_human_verdict
    #[tokio::test]
    async fn needs_human_verdict() {
        let model = fake(r#"{"verdict": "needs_human", "reason": "login expired"}"#);
        let verdict = classify_park(context(), Some(model), 8192).await;
        assert_eq!(verdict.verdict, VERDICT_NEEDS_HUMAN);
        assert!(verdict.needs_human());
        assert!(!verdict.errored);
    }

    // Parity: test_sentinel_classifier.py::test_continue_verdict
    #[tokio::test]
    async fn continue_and_done_verdicts() {
        let verdict = classify_park(
            context(),
            Some(fake(r#"{"verdict": "continue", "reason": "checkpoint"}"#)),
            8192,
        )
        .await;
        assert_eq!(verdict.verdict, VERDICT_CONTINUE);
        assert!(!verdict.needs_human());

        let done = classify_park(
            context(),
            Some(fake(r#"{"verdict": " DONE ", "reason": "finished"}"#)),
            8192,
        )
        .await;
        assert_eq!(done.verdict, VERDICT_DONE);
        assert!(done.is_done());
        assert!(!done.errored);
    }

    // Parity: test_sentinel_classifier.py::test_no_llm_defaults_continue
    #[tokio::test]
    async fn no_llm_defaults_continue() {
        let verdict = classify_park(context(), None, 8192).await;
        assert_eq!(verdict.verdict, VERDICT_CONTINUE);
        assert!(verdict.errored);
        assert_eq!(verdict.reason, "no llm available");
    }

    // Parity: test_sentinel_classifier.py::test_bad_json_defaults_continue
    #[tokio::test]
    async fn bad_json_defaults_continue() {
        for content in ["not json at all", "[]", "42", "\"done\"", ""] {
            let verdict = classify_park(context(), Some(fake(content)), 8192).await;
            assert_eq!(verdict.verdict, VERDICT_CONTINUE, "{content}");
            assert!(verdict.errored, "{content}");
        }
    }

    // Parity: test_sentinel_classifier.py::test_llm_exception_defaults_continue
    #[tokio::test]
    async fn llm_exception_defaults_continue() {
        let model = Arc::new(FakeCompleter {
            error: Some("llm down".to_string()),
            ..FakeCompleter::default()
        });
        let verdict = classify_park(context(), Some(model), 8192).await;
        assert_eq!(verdict.verdict, VERDICT_CONTINUE);
        assert!(verdict.errored);
        assert_eq!(verdict.reason, "classifier error");
    }

    // Parity: test_sentinel_classifier.py::test_unknown_verdict_defaults_continue
    #[tokio::test]
    async fn unknown_verdict_defaults_continue() {
        let verdict = classify_park(
            context(),
            Some(fake(r#"{"verdict": "maybe", "reason": "hm"}"#)),
            8192,
        )
        .await;
        assert_eq!(verdict.verdict, VERDICT_CONTINUE);
        assert!(!verdict.errored);
        assert_eq!(verdict.reason, "hm");
    }

    // Parity: test_sentinel_classifier.py::test_recent_user_message_reaches_classifier
    #[tokio::test]
    async fn recent_user_message_reaches_classifier() {
        let mut park = context();
        park.recent_user_text =
            "Stop here and wait for me, I want to review before you continue.".to_string();
        let model = fake(r#"{"verdict": "needs_human", "reason": "user asked to wait"}"#);
        classify_park(park, Some(Arc::clone(&model) as Arc<dyn Completer>), 8192).await;
        let captured = model
            .captured
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
            .expect("captured");
        let prompt = &captured.messages[0].content;
        assert!(prompt.contains("wait for me"));
        assert!(prompt.to_lowercase().contains("most recent message"));
        let system = captured.system.to_lowercase();
        assert!(system.contains("stop") && system.contains("needs_human"));
        assert_eq!(captured.max_tokens, 8192);
        assert!(captured.json_mode);
        assert_eq!(captured.messages[0].role, "user");
    }

    // Parity: test_sentinel_classifier.py::test_no_user_message_omits_section
    #[tokio::test]
    async fn no_user_message_omits_section() {
        let model = fake(r#"{"verdict": "needs_human"}"#);
        classify_park(
            context(),
            Some(Arc::clone(&model) as Arc<dyn Completer>),
            8192,
        )
        .await;
        let prompt = model
            .captured
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
            .expect("captured")
            .messages[0]
            .content
            .clone();
        assert!(!prompt.to_lowercase().contains("most recent message"));
    }

    // Parity: test_sentinel_classifier.py::test_running_workers_reach_classifier
    #[tokio::test]
    async fn running_workers_reach_classifier() {
        let mut park = context();
        park.running_workers = vec![
            serde_json::json!({
                "worker_id": "w1",
                "status": "running",
                "task": "scrape influencer A",
                "elapsed_seconds": 750,
            })
            .as_object()
            .cloned()
            .expect("object"),
        ];
        let model = fake(r#"{"verdict": "needs_human"}"#);
        classify_park(park, Some(Arc::clone(&model) as Arc<dyn Completer>), 8192).await;
        let captured = model
            .captured
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
            .expect("captured");
        let prompt = &captured.messages[0].content;
        for expected in ["w1", "scrape influencer A", "12m", "still running"] {
            assert!(prompt.to_lowercase().contains(&expected.to_lowercase()));
        }
        assert!(captured.system.to_lowercase().contains("still running"));
    }

    // Parity: test_sentinel_classifier.py::test_no_running_workers_omits_section
    #[test]
    fn prompt_omits_empty_sections_and_caps_lists() {
        let mut park = context();
        park.open_tasks = (0..12).map(|index| format!("task {index}")).collect();
        park.pending_questions = (0..7)
            .map(|index| {
                serde_json::json!({"prompt": format!("question {index}")})
                    .as_object()
                    .cloned()
                    .expect("object")
            })
            .collect();
        park.recent_errors = (0..7).map(|index| format!("error {index}")).collect();
        let prompt = build_prompt(&park);
        assert!(prompt.contains("task 9"));
        assert!(!prompt.contains("task 10"));
        assert!(prompt.contains("question 4"));
        assert!(!prompt.contains("question 5"));
        assert!(prompt.contains("error 4"));
        assert!(!prompt.contains("error 5"));
        assert!(!prompt.to_lowercase().contains("still running"));
        assert!(!prompt.to_lowercase().contains("most recent message"));

        let empty = build_prompt(&ParkContext {
            park_reason: "unknown".to_string(),
            ..ParkContext::default()
        });
        assert!(empty.contains("Goal: (no goal recorded)"));
        assert!(empty.contains("(none recorded)"));
    }

    #[test]
    fn pending_question_without_prompt_falls_back_to_object() {
        let park = ParkContext {
            pending_questions: vec![
                serde_json::json!({"id": "q1"})
                    .as_object()
                    .cloned()
                    .expect("object"),
            ],
            ..ParkContext::default()
        };
        let prompt = build_prompt(&park);
        assert!(prompt.contains("q1"));
    }

    // R-013: 1500-char cuts are by character, not byte.
    #[test]
    fn prompt_truncates_non_ascii_by_char() {
        let mut park = context();
        park.last_assistant_text = "🙂".repeat(2000);
        park.recent_user_text = "猫".repeat(2000);
        let prompt = build_prompt(&park);
        assert_eq!(prompt.matches('🙂').count(), 1500);
        assert_eq!(prompt.matches('猫').count(), 1500);
        // Cutting mid-string cannot have produced a replacement character.
        assert!(!prompt.contains('\u{FFFD}'));
    }

    #[test]
    fn format_helpers_are_exposed() {
        let workers = vec![
            serde_json::json!({
                "worker_id": "w1",
                "status": "running",
                "elapsed_seconds": 45,
            })
            .as_object()
            .cloned()
            .expect("object"),
        ];
        assert_eq!(format_running_workers(&workers, 8), "- w1 [running, 45s]");
        assert_eq!(format_elapsed(90.0), "1m");
    }
}
