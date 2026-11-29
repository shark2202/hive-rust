//! Tool gating: eager/lazy tiers, session allowlists, credential admission
//! and skill pre-activation.
//!
//! Trace: RT-07. Parity: `framework/tools/tool_tiers.py`,
//! `framework/tools/harness_tools.py` (categories), the admission gate in
//! `framework/loader/tool_registry.py`, and
//! `framework/skills/tool_gating.py` (via `hive-skills`).
//!
//! The eager tier ships full schemas in every request; the searchable tier is
//! advertised by name only until `search_tools` promotes it. An empty
//! `always_enabled_names` set disables the split (fail-open): every allowed
//! tool is eager.

mod admission;
mod categories;
mod search;
mod session;
mod skill;
mod tier;

pub use admission::{AdmissionGate, VERIFIED_MANIFEST_TOOL};
pub use categories::{
    always_enabled_categories, always_enabled_tool_names, list_category_names,
    resolve_category_tools, tool_categories, worker_always_enabled_categories,
    worker_always_enabled_tool_names,
};
pub use search::{
    SearchToolsProvider, build_search_tools_executor, first_line, match_names,
    match_searchable_tools, run_search_tools, search_tools_definition,
};
pub use session::SessionToolGate;
pub use skill::{gated_skill_prefixes_for_tools, preactivated_skill_dirs_for_tools};
pub use tier::{LiveToolsView, ToolTierState};

/// Re-exported name so callers can build the `search_tools` definition the
/// same way Python's `build_search_tools` returns `(tool, handler)`.
pub mod search_tools {
    pub use super::search::{
        build_search_tools_executor, run_search_tools, search_tools_definition,
    };
}
