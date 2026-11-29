//! Memory storage, notes, retrieval, timeline and reflection.
//!
//! Trace: DATA-08. Parity: `framework/agents/queen/memory_log.py`,
//! `queen_memory_v2.py`, `recall_selector.py`, `timeline.py`,
//! `reflection_agent.py`, `framework/agent_loop/memory_reminders.py`,
//! `framework/server/routes_memories.py`; reference
//! `go_hive/go-hive/internal/memory` (memory.go, notes.go, memory_log.go,
//! recall*.go, search*.go, timeline.go, reflection*.go).
//!
//! The crate never calls an LLM itself. Model-backed decisions (recall picks,
//! timeline extraction) take a trait object supplied by the caller, so tests
//! use a fake implementation and production wires the real LLM client.

#![forbid(unsafe_code)]

use std::io;

use thiserror::Error;

/// Errors from the memory layer. The variants mirror the Python exceptions
/// that callers observe: `OwnerWritten`, `TooLarge`, `LookupError`.
#[derive(Debug, Error)]
pub enum MemoryError {
    #[error("{0}")]
    Message(String),
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    /// The owner wrote the file; only they may change or retire it.
    #[error("{0}")]
    OwnerWritten(String),
    /// The stamped document would exceed the per-file byte limit.
    #[error("{0}")]
    TooLarge(String),
    /// A restore named a change that is not in the file's history.
    #[error("{0}")]
    NoChange(String),
    #[error("{0}")]
    InvalidPath(String),
}

impl MemoryError {
    pub fn message(text: impl Into<String>) -> Self {
        Self::Message(text.into())
    }

    pub fn owner_written(text: impl Into<String>) -> Self {
        Self::OwnerWritten(text.into())
    }

    pub fn too_large(text: impl Into<String>) -> Self {
        Self::TooLarge(text.into())
    }

    pub fn no_change(text: impl Into<String>) -> Self {
        Self::NoChange(text.into())
    }

    /// Whether this is the owner-file guard (Python's `OwnerWritten`).
    pub fn is_owner_written(&self) -> bool {
        matches!(self, Self::OwnerWritten(_))
    }

    /// Whether this is the size guard (Python's `TooLarge`).
    pub fn is_too_large(&self) -> bool {
        matches!(self, Self::TooLarge(_))
    }
}

pub type MemoryResult<T> = Result<T, MemoryError>;

pub mod log;
pub mod memory;
pub mod recall;
pub mod reflection;
pub mod search;
pub mod sha256;
pub mod timeline;

pub use log::{
    AUTHOR_OWNER, AUTHORS, HistoryEntry, LOG_FILE, WriteOptions, author_of, confirmed_on, day,
    history, restore, retire, retired, write,
};
pub use memory::{
    GLOBAL_MEMORY_CATEGORIES, HEADER_LINE_LIMIT, MAX_FILE_SIZE_BYTES, MAX_FILES, MemoryFile,
    MemoryPaths, allocate_memory_filename, build_memory_document, format_memory_manifest,
    init_memory_dir, parse_frontmatter, parse_global_memory_category, scan_memory_files,
    slugify_memory_name,
};
pub use recall::{
    INDEX_CHANGED_HEADER, INDEX_HEADER, MEMORY_RECALL_MODES, MemoryIndexEntry, MemoryIndexReminder,
    MemoryIndexScope, MemoryIndexScopeListing, MemoryMode, MemoryRecallConfig, MemorySelector,
    RECALL_HEADER, ReminderPoint, build_scoped_recall_blocks, format_recall_injection,
    format_relative_age, memory_index, memory_recall_config, memory_recall_env_mode,
    render_recall_reminder, select_memories,
};
pub use reflection::{
    ConclusionsFromReflection, LoopResult, MaxReflectionConclusions, ReflectionConclusion,
    ReflectionConfig, ReflectionPass, ReflectionTrigger, ScopeDir, ToolOptions,
    conclusions_from_reflection, execute_tool as ExecuteTool, format_multi_scope_manifest,
    reflection_config, resolve_memory_scope, safe_memory_path as SafeMemoryPath, scope_label,
    scope_label as ScopeLabel,
};
pub use search::{
    MemoryMessage, SEARCH_TIMELINE_MAX_RESULTS, ScopeRef, SearchMessageMatch,
    SearchMessagesOptions, SearchMessagesResult, SearchScope, SearchTimelineItem,
    SearchTimelineOptions, SearchTimelineResult, SearchTurnMessage, ToolError,
    resolve_injected_scope, search_list_owners, search_list_sessions, search_messages,
    search_messages_envelope, search_owner_dir, search_scope_root, search_session_dir,
    search_session_messages, search_session_roots, search_timeline, search_timeline_envelope,
    validate_search_pattern,
};
pub use timeline::{
    BackfillOptions, SessionText, TimelineCompleter, TimelineItem, TimelineTrigger,
    backfill_timelines, cache_key, clean_timeline_item, extract, mark_extracted,
    memory_timeline_enabled, parse_timeline_json, session_started_at, should_extract_live,
    timeline_batches, timeline_pending, timeline_prompt, update_session_timeline, user_messages,
};
