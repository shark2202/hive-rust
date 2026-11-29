//! Agent loop runtime: types, conversation projection, tool dispatch,
//! reminders, compaction, cursor persistence and the multi-turn loop.
//!
//! Trace: RT-05 (AgentLoop core: messages, turns, tool loop, streaming) and
//! RT-06 (internals: compaction, reminders, turn context, judge).
//! Upstream: `core/framework/agent_loop/agent_loop.py` (7501 lines),
//! `conversation.py`, `types.py`, `reminders.py`, `memory_reminders.py`,
//! `prompting.py`, and `internals/`. Reference: `go_hive/go-hive/internal/
//! agentloop` (structure and parity oracle; Python remains the semantic
//! source, ADR-008).
//!
//! # Scope
//!
//! Ported here: the loop's deterministic core — message projection and
//! repair, conversation persistence/cursor restore, output accumulation,
//! microcompaction/compaction thresholds, reminders (hub + memory sources),
//! stall/doom-loop detection, schema-driven tool-argument coercion, tool
//! result spillover/truncation, judge short-circuits, and the stream/tool
//! turn loop with injected LLM, tool executor and event sink.
//!
//! Deliberately delegated to the caller (traits, not network calls):
//! LLM streaming ([`hive_llm::LlmProvider`]), tool execution
//! ([`loop_runner::ToolExecutor`]), event publication
//! ([`loop_runner::LoopEmitter`]) and LLM-backed compaction summaries.
//! ADR-012: tests use scripted fakes; nothing here opens a socket.
//!
//! Not ported in this pass (reported as risk): the reminder hub's temporal
//! ticker task, the session/turn background-tool machinery, subagent
//! delegation, vision fallback, sentinel/credential synthetic tools, and the
//! full LLM-summary compaction pipeline (a deterministic fallback summary and
//! the compaction hooks are present).

#![forbid(unsafe_code)]

pub mod compaction;
pub mod config;
pub mod conversation;
pub mod cursor;
pub mod error;
pub mod judge;
pub mod loop_runner;
pub mod memory_reminders;
pub mod output;
pub mod prompting;
pub mod reminders;
pub mod stall;
pub mod store;
pub mod tool_input;
pub mod tool_result;
pub mod turn_context;
pub mod types;

pub use compaction::{
    COMPACTABLE_TOOLS, MAX_VERBATIM_CLIENT_MESSAGES, MICROCOMPACT_KEEP_RECENT,
    compaction_target_chars, llm_compact_char_limit, microcompact, strip_images_from_messages,
    truncate_oversized_user_messages,
};
pub use config::LoopConfig;
pub use conversation::{
    LEGACY_RUN_ID, Message, MessageRole, NodeConversation, extract_tool_call_history,
    is_legacy_run_id,
};
pub use cursor::{RestoredState, restore, write_cursor};
pub use error::{AgentLoopError, AgentLoopResult};
pub use judge::{JudgeAction, JudgeProtocol, JudgeVerdict, SubagentJudge, judge_turn};
pub use loop_runner::{
    AgentLoop, Compactor, EventBusEmitter, LoopEmitter, LoopEvent, NullEmitter, ReportSink,
    ToolExecutor, build_initial_message, plain_spec,
};
pub use memory_reminders::{
    MemoryIndexProvider, MemoryIndexReminderSource, MemoryModeProvider, MemoryRecallProvider,
    MemoryRecallReminderSource, StaticMemoryMode, render_index, render_scope,
};
pub use output::OutputAccumulator;
pub use prompting::{
    PromptSpec, build_binding_prompt, build_prompt_spec, build_system_prompt,
    build_system_prompt_dynamic_suffix, build_system_prompt_for_context,
    build_system_prompt_parts_for_context, build_system_prompt_static, stamp_prompt_datetime,
};
pub use reminders::{
    InterruptCause, LoopActivity, LoopSignals, ParkReason, Placement, Reminder, ReminderContext,
    ReminderHub, ReminderPoint, ReminderSource, wrap_reminder,
};
pub use stall::{fingerprint_tool_calls, is_stalled, is_tool_doom_loop, ngram_similarity};
#[cfg(feature = "hive-session-store")]
pub use store::HiveSessionStore;
pub use store::{
    ConversationStore, MemoryConversationStore, StoreError, StoreResult, cursor_next_seq,
    update_cursor_next_seq,
};
pub use tool_input::coerce_tool_input;
pub use tool_result::{
    build_json_preview, extract_json_metadata, next_spill_filename, restore_spill_counter,
    truncate_tool_result,
};
pub use turn_context::{TurnContextProvider, TurnContextReminderSource};
pub use types::{
    AgentContext, AgentProtocol, AgentReport, AgentResult, AgentSpec, TriggerEvent,
    deprecated_client_facing_warning,
};

/// Crate name used by workspace surface checks.
pub const CRATE_NAME: &str = "hive-agentloop";
