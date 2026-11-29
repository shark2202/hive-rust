//! Hive loader: agent/queen/worker definitions, tool assembly, model and
//! token resolution, and skill runtime wiring.
//!
//! Trace: RT-23. Upstream (semantic source): `framework/loader/agent_loader.py`,
//! `framework/loader/tool_registry.py`, `framework/loader/preload_validation.py`,
//! `framework/loader/cli.py` (loader-facing command path), plus the agent-config
//! and graph models those loaders construct (`framework/schemas/agent_config.py`,
//! `framework/orchestrator/{goal,edge,node,context}.py`).
//! Reference implementation (structure and parity oracle, ADR-008):
//! `go_hive/go-hive/internal/agents/{agent_spec,discovery,validate}.go`,
//! `internal/tools` (registry, tiers, catalog), `internal/cli/loader*.go`.
//!
//! # Scope
//!
//! * [`agent_loader`] — colony worker loading ([`AgentLoader::load`]), declarative
//!   and export agent definitions, info/validation and pre-load checks.
//! * [`agent_config`] — `load_agent_config` / `load_agent_export` and template
//!   variable resolution.
//! * [`model`] — the graph/goal/node/edge models the loader constructs.
//! * [`paths`] — `Path.expanduser()`-compatible resolution, symlink-aware
//!   non-strict canonicalization, allowed-root checks and worker-config discovery.
//! * [`tools`] — explicit tool assembly: policy selection, session allowlists,
//!   credential admission, the static known-tool registry and skill pre-activation.
//! * [`provider`] — preferred model, provider/credential mapping and the
//!   config → subscription → credential-store → env API-key order. No network.
//! * [`skills`] — discovery plus [`skills::SkillRuntime`] load/hot-reload wiring.
//! * [`definitions`] — queen profile and worker definition loading.
//!
//! # Parity notes
//!
//! ADR-003: the boundary is the observable result (returned models, error text,
//! selected tool names, resolved key/token), not byte-identical source.
//! ADR-006: Python's `importlib`/`sys.path` agent module import is replaced by
//! explicit registration ([`AgentLoader::register_tool_module`]); the loader
//! never evaluates Python and `tools.py` is reported as present but not run.
//! R-020: subscription token readers only read local files; the OAuth refresh
//! requests are not performed, which matches upstream's observable result after
//! a failed refresh (the existing token is returned).
//!
//! # Not ported in this pass (reported, never faked)
//!
//! `agent_loader.py`'s macOS Keychain readers (`security find-generic-password`),
//! the Antigravity IDE SQLite state reader (would require a SQLite dependency),
//! live OAuth refresh, MCP server discovery/spawn (RT-08) and the `AgentHost`
//! runtime lifecycle (RT-11/RT-24). The loader exposes the seams those layers
//! consume but does not pretend to start a runtime.

#![forbid(unsafe_code)]

pub mod agent_config;
pub mod agent_loader;
pub mod definitions;
pub mod error;
pub mod model;
pub mod paths;
pub mod provider;
pub mod skills;
pub mod tools;

pub use agent_config::{AgentConfig, load_agent_config, load_agent_export, resolve_template_vars};
pub use agent_loader::{
    AgentLoader, FALLBACK_MAX_TOKENS, LoadOptions, PreloadResult, WorkerDefinition, agent_api_key,
    edge_condition, load_agent, load_definition_file, load_worker_definition,
    run_preload_validation,
};
pub use definitions::{load_queen_profile, load_queen_profile_in_home};
pub use error::{LoaderError, LoaderResult};
pub use model::{
    AgentInfo, AgentInfoConstraint, AgentInfoCriterion, AgentInfoEdge, AgentInfoNode, Constraint,
    EdgeCondition, EdgeSpec, Goal, GraphSpec, GraphValidation, NodeSpec, SuccessCriterion,
    ValidationResult,
};
pub use paths::{
    AllowedRoots, ResolvePathError, find_worker_config_files, is_relative_to, resolve_non_strict,
    resolve_path,
};
pub use provider::{
    ApiKeyResolution, ApiKeySource, DEFAULT_MODEL, EnvSource, LlmConfig, MapEnv, ModelSlot,
    ProcessEnv, SubscriptionTokens, api_key_env_var, credential_id_for_model,
    credential_id_for_provider, get_antigravity_token, get_claude_code_token, get_codex_account_id,
    get_codex_token, get_kimi_code_token, is_local_model, model_env_key_present,
    model_store_key_present, preferred_model, preferred_worker_model, resolve_api_key,
    resolve_model,
};
pub use skills::{SkillLoadout, SkillReloadReport, SkillRuntime};
pub use tools::{
    ALWAYS_AVAILABLE_TOOLS, ToolAssembly, ToolSelection, is_always_available, known_tool_names,
    provider_index, select_tool_names, tool_gated_skill_dirs,
};

/// Crate version marker used by the workspace surface checks.
pub const CRATE_NAME: &str = "hive-loader";
