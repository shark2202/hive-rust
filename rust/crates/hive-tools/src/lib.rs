//! Hive tool surface: definitions, registry, eager/lazy tiers, admission
//! gating, argument validation and the in-process builtin tools.
//!
//! Trace: RT-07. Upstream: `framework/tools/` (minus `queen_lifecycle`) and
//! `framework/loader/tool_registry.py`. Reference implementation:
//! `go_hive/go-hive/internal/tools` (registry, tiers, coerce, builtins) and
//! `go_hive/go-hive/internal/tools/builtin` (read/write/terminal).
//!
//! Parity: observable behaviour follows the Python implementation (ADR-003).
//! Logging text is not a contract, so diagnostics surface as [`ToolError`]
//! values or as the tool-result envelope fields the model sees.
//!
//! ADR-006: dynamic `importlib` discovery is replaced by an explicit
//! [`registry::ToolModule`] registry. `discover_from_module_path` returns the
//! explicit "register a Module instead" error rather than importing Python.
//!
//! ADR-002: `tools/src/aden_tools/` SaaS integrations are G5 and deliberately
//! absent. The builtins here are the in-process read/write/terminal tools the
//! runtime itself owns.

#![forbid(unsafe_code)]

pub mod builtin;
pub mod coerce;
pub mod context;
pub mod difflib;
pub mod error;
pub mod gating;
pub mod registry;
pub mod schema;
pub mod tool;

pub use error::{ToolError, ToolErrorKind};
pub use gating::{
    AdmissionGate, LiveToolsView, SessionToolGate, ToolTierState, VERIFIED_MANIFEST_TOOL,
    always_enabled_categories, always_enabled_tool_names, list_category_names,
    resolve_category_tools, search_tools, tool_categories, worker_always_enabled_categories,
    worker_always_enabled_tool_names,
};
pub use registry::{FuncParam, RegisteredTool, ToolExecutor, ToolModule, ToolRegistry};
pub use tool::ToolDefinition;
pub use tool::{CONCURRENCY_SAFE_TOOLS, CONTEXT_PARAMS, Tool, ToolResult, ToolUse};

/// Crate version marker used by the workspace surface checks.
pub const CRATE_NAME: &str = "hive-tools";
