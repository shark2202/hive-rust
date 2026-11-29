//! Queen runtime: persona profiles, phase/turn prompt assembly, soul,
//! timeline and reflection wiring, and the queen lifecycle tool surface.
//!
//! Trace: RT-09 (tracker/queen lifecycle tools) and RT-10 (queen runtime:
//! persona, phase, memory, session).
//!
//! Upstream (semantic source):
//! `reference/framework/agents/queen/` — `queen_profiles.py`, `config.py`,
//! `nodes/__init__.py`, `soul.py`, `timeline.py`, `reflection_agent.py`,
//! `queen_memory_v2.py`, `recall_selector.py` — and
//! `reference/framework/tools/queen_lifecycle_tools.py`,
//! `reference/framework/tasks/tools/session_tools.py`.
//! Reference implementation (structure and parity oracle, ADR-008):
//! `go_hive/go-hive/internal/queen`, `internal/agents`.
//! Contracts: `contracts/queen-profile.schema.json` (ADR-004).
//!
//! # Scope
//!
//! Ported here: profile loading and schema validation, the queen catalog,
//! persona prompt formatting, phase/node prompt composition, the static
//! system prompt and recall blocks, the soul data model/storage/edits, live
//! timeline and reflection wiring, memory scope resolution, routing selection,
//! and the lifecycle tool definitions with their pure argument/result logic.
//!
//! Deliberately delegated to callers (traits/seams, never network):
//! * model calls — [`hive_llm::LlmProvider`] for the selector and
//!   [`hive_memory::MemorySelector`]/[`hive_memory::TimelineCompleter`] for
//!   memory extraction;
//! * worker spawn/stop execution and event publication — the colony runtime;
//! * the session task store, tracker DB and session tree — the sibling
//!   crates. ADR-012: tests use scripted fakes; nothing here opens a socket.

#![forbid(unsafe_code)]

pub mod error;
pub mod identity_prompt;
pub mod lifecycle;
pub mod memory;
pub mod phase;
mod phase_prompts_data;
pub mod phase_state;
pub mod profile;
pub mod profile_store;
pub mod reflection;
pub mod selector;
pub mod soul;
pub mod timeline;
pub mod turn_context;

pub use error::{QueenError, QueenResult};

pub use identity_prompt::{format_queen_identity_prompt, profile_text_to_instruction, sentence};

pub use lifecycle::{
    ColonySuggestion, DEFAULT_STATUS_LAST_N, DEFAULT_STOP_GRACE_SEC, MAX_STOP_GRACE_SEC,
    PLAN_TOOL_NAMES, QUEEN_LIFECYCLE_TOOL_NAMES, QUEEN_PHASES, RUN_PARALLEL_DEFAULT_TIMEOUT,
    RUN_PARALLEL_HARD_TIMEOUT_CAP, RawRunWorkerArgs, RunWorkerMode, RunWorkerRequest, StopArgs,
    StopReport, TaskCreateArgs, WorkerStatusFocus, WorkerTask, clamp_stop_grace,
    compute_hard_timeout, lifecycle_tool_definitions, lifecycle_tool_names, parse_run_worker,
    parse_task_create, stop_args, stop_inject, suggest_colony_args, worker_status_args,
};

pub use memory::{
    QueenMemoryScopes, global_notes, index, queen_memory_scopes, queen_notes, recall_blocks,
    scopes, validate_agent_name,
};

pub use phase::{
    PhasePrompts, QueenNodeSpec, QueenPhase, all_queen_tools, behavior_always, behavior_colony,
    behavior_independent, build_phase_prompts, character_core, colony_tools, finalize_queen_prompt,
    independent_tools, normalize_legacy_phase, queen_node_spec, role_prompt, tools_prompt,
};

pub use phase_state::{PhaseTransition, QueenPhaseState, persisted_phase};

pub use profile::{
    BehaviorTrigger, DEFAULT_QUEEN_IDS, HiddenBackground, Portrait, ProfileKind,
    PsychologicalProfile, QueenExample, QueenProfile, WorldLore, is_default_queen,
    is_valid_queen_id, slugify_queen_id,
};

pub use profile_store::{
    CATALOG_FILE, DefaultQueens, QueenCatalog, QueenCatalogEntry, create_queen_profile,
    current_title, list_queens, load_queen_profile, materialize_default_queen, profile_path,
    queens_dir, removed_queen_ids, set_queen_removed, update_queen_profile,
};

pub use reflection::{QueenReflection, long_reflect_system_prompt, short_reflect_system_prompt};

pub use selector::{
    COLONY_NAME_MAX_LEN, DEFAULT_COLONY_NAME, DEFAULT_QUEEN_ID, QUEEN_SELECTOR_DESCRIPTIONS,
    QueenSelection, allowed_queen_ids, colony_selector_system_prompt, is_valid_colony_name,
    parse_json_object, queen_selector_system_prompt, sanitize_colony_name, select_queen,
    select_queen_and_colony, select_queen_with_reason,
};

pub use soul::{
    DEFAULT_SOUL_HEADER, Edit, EditOp, Evidence, Item, Proposal, SOUL_FILE, Soul, SoulConfig,
    SoulHistoryEntry, SoulSection, apply_edits, decide, default_soul_sections,
    history as soul_history, load as load_soul, load_proposal, load_version, pending_proposal,
    problems as soul_problems, prompt_for as soul_prompt_for, render as render_soul, rollback,
    save as save_soul, save_proposal, section_chars, soul_config, soul_dir,
};

pub use timeline::{
    QueenTimeline, backfill_timelines, cache_key, extract, live_batch_messages, live_cooldown,
    mark_extracted, pending as timeline_pending, session_started_at, should_extract_live,
    user_messages,
};

pub use turn_context::{QueenTurnContextProvider, QueenTurnContextSource, StaticTurnContextSource};

/// Crate version marker used by workspace surface checks.
pub const CRATE_NAME: &str = "hive-queen";
