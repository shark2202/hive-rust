//! Colony runtime and host lifecycle for the Hive Rust port.
//!
//! Trace: RT-11 (Colony runtime: spawn/schedule/collect, bounded worker
//! clones, queueing, concurrency budget, cancel/stop, resume derivation,
//! overseer, colony.db bookkeeping, seeding, browser reap) and RT-12
//! (Host/AgentHost/ColonyBinding lifecycle, worker definitions/profiles,
//! binding propagation, loop-config override whitelist, started_at, adaptive
//! operating budget).
//!
//! Upstream: `core/framework/host/colony_runtime.py`, `worker.py`,
//! `agent_host.py`, `execution_manager.py`, `colony_binding.py`,
//! `colony_metadata.py`, `colony_db.py`, `worker_profiles.py`,
//! `runtime_resources.py`, `runtime_health.py`, `seed` flows.
//! Reference: `go_hive/go-hive/internal/colony` (structure and parity oracle;
//! Python remains the semantic source — ADR-003/ADR-008).
//!
//! # Design
//!
//! * [`ColonyRuntime`] owns the worker registry, the bounded concurrency
//!   queue, dispatch blocking, triggers, the overseer, result retention and
//!   the colony-adaptive budget.
//! * The LLM/agent loop is **injected** as a [`WorkerRun`] built by a
//!   [`RunFactory`]. This crate never calls a model; tests use fakes and no
//!   test touches the network (ADR-012).
//! * Events, tasks and tracker binding go through the already-ported
//!   `hive-eventbus`, `hive-tasks` and `hive-tracker` crates.
//!
//! # Deliberately delegated
//!
//! The graph-based `AgentHost` execution streams (§ `execution_manager.py`)
//! are injected as [`StreamExecutor`]; the graph node check is [`GraphNodes`].
//! Process enumeration for `runtime_resources` is host-supplied — the
//! deterministic verdict/history logic lives in [`resources`].

#![forbid(unsafe_code)]

pub mod adaptive;
pub mod agent_host;
pub mod binding;
pub mod colony_db;
pub mod config;
pub mod error;
pub mod metadata;
pub mod reap;
pub mod resources;
pub mod runtime;
pub mod seed;
pub mod worker;

pub(crate) mod clock;

/// Runtime network-health state (re-exported from `hive-foundation`).
pub mod health {
    pub use hive_foundation::runtimehealth::*;
}

pub use adaptive::{AdaptiveBudget, BudgetPolicy};
pub use agent_host::{
    AgentHost, AgentHostConfig, EntryPointSpec, ExecutionResult, GraphNodes, StreamExecutor,
};
pub use binding::{
    binding_for_name, binding_from_input_data, binding_from_value, colony_id_for_session_dir,
    derive_resume_colony_id, iter_queen_session_dirs,
};
pub use colony_db::{
    PlaybookRun, PlaybookRunInput, colony_db_path, list_playbook_runs, list_playbook_runs_value,
    record_playbook_run, record_playbook_run_value,
};
pub use config::{
    ALLOWED_WORKER_LOOP_OVERRIDES, BROWSER_REAP_TIMEOUT_SEC, ColonyConfig,
    DEFAULT_MAX_CONCURRENT_WORKERS, DEFAULT_REPORT_WAIT_SEC, LOOP_OVERRIDE_BOUNDS,
    STOP_TIMEOUT_SEC, TriggerSpec, WorkerLoopConfig, build_worker_loop_config,
};
pub use error::{ColonyError, ColonyResult, LoopOverrideError, MetadataError};
pub use hive_tracker::binding::ColonyBinding;
pub use metadata::{
    DEFAULT_PROFILE_NAME, WorkerProfile, colony_metadata_path, delete_worker_profile,
    get_worker_profile, is_colony_soft_deleted, list_colony_ids, list_worker_profiles,
    load_colony_metadata, save_worker_profiles, update_colony_metadata, upsert_worker_profile,
    vacate_soft_deleted_colony, validate_profile_name, worker_spec_path,
};
pub use reap::{
    BrowserCloser, BrowserReaper, COLONY_SHUTDOWN_REASON, ProfileResolver, WORKER_SHUTDOWN_REASON,
};
pub use resources::{
    ChromeUsage, CompactSample, ComponentUsage, ResourceMonitor, ResourceSample, SystemMemory,
    Thresholds, Verdict, classify, record_resource_sample, resource_rollup, resource_snapshot,
};
pub use runtime::{
    BatchTask, ColonyRuntime, OverseerOptions, RuntimeOptions, SpawnBatchOptions, SpawnOptions,
    StopSummary, mint_batch_id,
};
pub use seed::{QueenNode, SeedOptions, SeedSession, seed_colony_queen};
pub use worker::{
    ExplicitReport, FixedRunFactory, RunFactory, RunOutcome, Worker, WorkerInfo, WorkerResult,
    WorkerRun, WorkerSpec, WorkerStatus,
};
