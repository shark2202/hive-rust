//! Eager/searchable tier engine.
//!
//! Trace: RT-07. Parity: `framework/tools/tool_tiers.py::ToolTierState`.
//!
//! Two gates, with the same precedence as `QueenPhaseState`:
//!
//! * [`ToolTierState::passes_allowlist`] — membership: may the agent use the
//!   tool at all?
//! * [`ToolTierState::is_eager`] — presentation: full schema up front or a
//!   one-line manifest entry?
//!
//! Views are memoized so the tool JSON sent to the model stays
//! content-identical turn to turn (prompt-cache stability). Promotion order is
//! preserved and persisted so a resumed session rebuilds the same eager order.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

use serde_json::Value;

use super::search::SearchToolsProvider;
use crate::tool::Tool;

#[derive(Debug, Default)]
struct TierView {
    filtered: Vec<Tool>,
    eager: Vec<Tool>,
    valid: bool,
}

/// Snapshot of a session's tool surface.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LiveToolsView {
    /// Callable tools (what the LLM request advertises).
    pub enabled: Vec<Tool>,
    /// Allowed-but-not-loaded tools (the manifest source).
    pub searchable: Vec<Tool>,
    /// Tools excluded by the allowlist.
    pub disabled: Vec<Tool>,
    /// Allowlisted names whose server never registered this session.
    pub unavailable: Vec<String>,
    /// Everything the agent may use.
    pub all: Vec<Tool>,
}

impl LiveToolsView {
    /// Sorted names per bucket, matching `ToolTierState.tool_inventory()`.
    pub fn inventory(&self) -> BTreeMap<String, Vec<String>> {
        BTreeMap::from([
            ("loaded".to_string(), sorted_names(&self.enabled)),
            ("searchable".to_string(), sorted_names(&self.searchable)),
            ("disabled".to_string(), sorted_names(&self.disabled)),
            ("unavailable".to_string(), self.unavailable.clone()),
        ])
    }
}

fn sorted_names(tools: &[Tool]) -> Vec<String> {
    let mut names: Vec<String> = tools.iter().map(|tool| tool.name.clone()).collect();
    names.sort();
    names
}

/// Eager/searchable split over a single tool pool.
#[derive(Debug)]
pub struct ToolTierState {
    pool: Vec<Tool>,
    always_enabled_names: BTreeSet<String>,
    gateable_names: BTreeSet<String>,
    enabled_allowlist: Option<Vec<String>>,
    loaded_tool_names: Vec<String>,
    persist_path: Option<PathBuf>,
    view: Mutex<TierView>,
}

impl Default for ToolTierState {
    fn default() -> Self {
        Self {
            pool: Vec::new(),
            always_enabled_names: BTreeSet::new(),
            gateable_names: BTreeSet::new(),
            enabled_allowlist: None,
            loaded_tool_names: Vec::new(),
            persist_path: None,
            view: Mutex::new(TierView::default()),
        }
    }
}

impl ToolTierState {
    /// An empty tier state (everything eager).
    pub fn new() -> Self {
        Self::default()
    }

    /// A tier state over `pool` with no gates configured.
    pub fn with_pool(pool: Vec<Tool>) -> Self {
        let mut state = Self::default();
        state.set_pool(pool);
        state
    }

    fn view(&self) -> MutexGuard<'_, TierView> {
        // A panic while holding the view cannot corrupt the tool list; recover
        // the data rather than propagating a panic (R-011: no panics on the
        // error path).
        self.view.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Replace the pool and invalidate the memoized views.
    pub fn set_pool(&mut self, pool: Vec<Tool>) {
        self.pool = pool;
        self.invalidate();
    }

    /// Set the eager names.
    pub fn set_always_enabled_names(&mut self, names: BTreeSet<String>) {
        self.always_enabled_names = names;
        self.invalidate();
    }

    /// Set the names the split may defer.
    pub fn set_gateable_names(&mut self, names: BTreeSet<String>) {
        self.gateable_names = names;
        self.invalidate();
    }

    /// Set the membership allowlist (`None` allows everything).
    pub fn set_enabled_allowlist(&mut self, allowlist: Option<Vec<String>>) {
        self.enabled_allowlist = allowlist;
        self.invalidate();
    }

    /// Set the sidecar path used to persist promoted names.
    pub fn set_persist_path(&mut self, path: Option<PathBuf>) {
        self.persist_path = path;
    }

    /// The configured pool.
    pub fn pool(&self) -> &[Tool] {
        &self.pool
    }

    /// The eager names.
    pub fn always_enabled_names(&self) -> &BTreeSet<String> {
        &self.always_enabled_names
    }

    /// The gateable names.
    pub fn gateable_names(&self) -> &BTreeSet<String> {
        &self.gateable_names
    }

    /// The membership allowlist.
    pub fn enabled_allowlist(&self) -> Option<&[String]> {
        self.enabled_allowlist.as_deref()
    }

    /// Promoted names, in promotion order.
    pub fn loaded_tool_names(&self) -> &[String] {
        &self.loaded_tool_names
    }

    fn invalidate(&self) {
        self.view().valid = false;
    }

    /// Membership gate: may the agent use this tool at all?
    ///
    /// Parity: `ToolTierState.passes_allowlist`.
    pub fn passes_allowlist(&self, name: &str) -> bool {
        if self.always_enabled_names.contains(name) || !self.gateable_names.contains(name) {
            return true;
        }
        match &self.enabled_allowlist {
            None => true,
            Some(allowlist) => allowlist.iter().any(|allowed| allowed == name),
        }
    }

    /// Schema-presentation gate: full schema up front vs manifest entry.
    ///
    /// Parity: `ToolTierState.is_eager`.
    pub fn is_eager(&self, name: &str) -> bool {
        if self.always_enabled_names.is_empty() {
            return true;
        }
        self.always_enabled_names.contains(name)
            || !self.gateable_names.contains(name)
            || self.loaded_tool_names.iter().any(|loaded| loaded == name)
    }

    /// Recompute the memoized allowed/eager lists.
    ///
    /// Parity: `ToolTierState.rebuild` (call after mutating any gate).
    pub fn rebuild(&mut self) {
        self.invalidate();
        self.refresh_view();
    }

    fn refresh_view(&self) {
        let mut view = self.view();
        if view.valid {
            return;
        }
        view.filtered = self
            .pool
            .iter()
            .filter(|tool| self.passes_allowlist(&tool.name))
            .cloned()
            .collect();
        view.eager = view
            .filtered
            .iter()
            .filter(|tool| self.is_eager(&tool.name))
            .cloned()
            .collect();
        view.valid = true;
    }

    /// The eager (callable) tools — what the LLM request advertises.
    pub fn get_current_tools(&self) -> Vec<Tool> {
        self.refresh_view();
        self.view().eager.clone()
    }

    /// Allowed-but-not-loaded tools — the manifest source.
    pub fn get_searchable_tools(&self) -> Vec<Tool> {
        self.refresh_view();
        let view = self.view();
        view.filtered
            .iter()
            .filter(|tool| !self.is_eager(&tool.name))
            .cloned()
            .collect()
    }

    /// Names currently in the searchable tier.
    pub fn searchable_names(&self) -> BTreeSet<String> {
        self.get_searchable_tools()
            .into_iter()
            .map(|tool| tool.name)
            .collect()
    }

    /// Allowlisted names absent from the gateable set (server never booted).
    pub fn unregistered_allowlisted_names(&self) -> BTreeSet<String> {
        let Some(allowlist) = &self.enabled_allowlist else {
            return BTreeSet::new();
        };
        allowlist
            .iter()
            .filter(|name| !self.gateable_names.contains(*name))
            .cloned()
            .collect()
    }

    /// Describe this session without loading tools or probing credentials.
    pub fn tool_inventory(&self) -> BTreeMap<String, Vec<String>> {
        self.live_view().inventory()
    }

    /// The full session view (enabled/searchable/disabled/unavailable).
    pub fn live_view(&self) -> LiveToolsView {
        let enabled = self.get_current_tools();
        let searchable = self.get_searchable_tools();
        let disabled: Vec<Tool> = self
            .pool
            .iter()
            .filter(|tool| !self.passes_allowlist(&tool.name))
            .cloned()
            .collect();
        let mut unavailable: Vec<String> =
            self.unregistered_allowlisted_names().into_iter().collect();
        unavailable.sort();
        LiveToolsView {
            enabled,
            searchable,
            disabled,
            unavailable,
            all: self.pool.clone(),
        }
    }

    /// Move searched names into the loaded (eager) set, preserving order and
    /// persisting the sidecar. Returns only the newly loaded names.
    ///
    /// Parity: `ToolTierState.promote_searched_tools`.
    pub fn promote_searched_tools(&mut self, names: &[String]) -> Vec<String> {
        let mut newly = Vec::new();
        for name in names {
            if !self.loaded_tool_names.iter().any(|loaded| loaded == name) {
                self.loaded_tool_names.push(name.clone());
                newly.push(name.clone());
            }
        }
        if !newly.is_empty() {
            self.persist_loaded_tools();
            self.rebuild();
        }
        newly
    }

    /// Adopt previously persisted names that are still valid ("heal on read").
    ///
    /// Parity: `ToolTierState.restore_loaded_tools`.
    pub fn restore_loaded_tools(
        &mut self,
        persisted: &[String],
        registered_names: &BTreeSet<String>,
    ) {
        self.loaded_tool_names = persisted
            .iter()
            .filter(|name| registered_names.contains(*name) && self.passes_allowlist(name))
            .cloned()
            .collect();
        self.invalidate();
    }

    /// Merge `{"loaded_tools": [...]}` into the sidecar file, best-effort.
    ///
    /// Parity: `ToolTierState.persist_loaded_tools` (errors are swallowed;
    /// persistence is a cache, never a source of truth).
    pub fn persist_loaded_tools(&self) {
        let Some(path) = &self.persist_path else {
            return;
        };
        let mut existing: serde_json::Map<String, Value> = match std::fs::read(path) {
            Ok(data) => serde_json::from_slice::<Value>(&data)
                .ok()
                .and_then(|value| value.as_object().cloned())
                .unwrap_or_default(),
            Err(_) => serde_json::Map::new(),
        };
        let loaded = Value::Array(
            self.loaded_tool_names
                .iter()
                .cloned()
                .map(Value::String)
                .collect(),
        );
        if existing.get("loaded_tools") == Some(&loaded) {
            return;
        }
        existing.insert("loaded_tools".into(), loaded);
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(data) = serde_json::to_vec(&existing) {
            let _ = std::fs::write(path, data);
        }
    }

    /// Read the persisted `loaded_tools` list, or an empty list.
    ///
    /// Parity: `ToolTierState.load_persisted_tools`.
    pub fn load_persisted_tools(&self) -> Vec<String> {
        let Some(path) = &self.persist_path else {
            return Vec::new();
        };
        persisted_names(path)
    }
}

fn persisted_names(path: &Path) -> Vec<String> {
    let Ok(data) = std::fs::read(path) else {
        return Vec::new();
    };
    let Ok(parsed) = serde_json::from_slice::<Value>(&data) else {
        return Vec::new();
    };
    parsed
        .get("loaded_tools")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

impl SearchToolsProvider for ToolTierState {
    fn get_searchable_tools(&self) -> Vec<Tool> {
        ToolTierState::get_searchable_tools(self)
    }

    fn get_current_tools(&self) -> Vec<Tool> {
        ToolTierState::get_current_tools(self)
    }

    fn unregistered_allowlisted_names(&self) -> BTreeSet<String> {
        ToolTierState::unregistered_allowlisted_names(self)
    }

    fn promote_searched_tools(&mut self, names: &[String]) -> Vec<String> {
        ToolTierState::promote_searched_tools(self, names)
    }

    fn tool_inventory(&self) -> BTreeMap<String, Vec<String>> {
        ToolTierState::tool_inventory(self)
    }
}

#[cfg(test)]
mod tests {
    // Parity: framework/tools/tool_tiers.py::ToolTierState and
    // core/tests/test_worker_tool_tiers.py (go tiers_test.go).
    use super::*;
    use serde_json::json;

    fn tool(name: &str) -> Tool {
        Tool::new(name, format!("desc of {name}"), json!({"type": "object"}))
    }

    fn names(tools: &[Tool]) -> BTreeSet<String> {
        tools.iter().map(|tool| tool.name.clone()).collect()
    }

    fn state() -> ToolTierState {
        let mut state = ToolTierState::with_pool(vec![
            tool("browser_interact"),
            tool("browser_upload"),
            tool("send_email"),
            tool("task_update"),
        ]);
        state.set_always_enabled_names(BTreeSet::from(["browser_interact".to_string()]));
        state.set_gateable_names(BTreeSet::from([
            "browser_interact".to_string(),
            "browser_upload".to_string(),
            "send_email".to_string(),
        ]));
        state
    }

    #[test]
    fn split_partitions_pool() {
        let state = state();
        assert_eq!(
            names(&state.get_current_tools()),
            BTreeSet::from(["browser_interact".to_string(), "task_update".to_string()])
        );
        assert_eq!(
            names(&state.get_searchable_tools()),
            BTreeSet::from(["browser_upload".to_string(), "send_email".to_string()])
        );
        assert_eq!(
            state.searchable_names(),
            names(&state.get_searchable_tools())
        );
    }

    #[test]
    fn empty_keep_set_disables_split() {
        let mut state = state();
        state.set_always_enabled_names(BTreeSet::new());
        assert_eq!(state.get_current_tools().len(), 4);
        assert!(state.get_searchable_tools().is_empty());
    }

    #[test]
    fn allowlist_excludes_unlisted_gateable_tools() {
        let mut state = state();
        state.set_enabled_allowlist(Some(vec![
            "browser_upload".to_string(),
            "browser_interact".to_string(),
        ]));
        let enabled = names(&state.get_current_tools());
        let searchable = names(&state.get_searchable_tools());
        assert!(enabled.contains("browser_interact"));
        assert_eq!(searchable, BTreeSet::from(["browser_upload".to_string()]));
        // send_email is gateable but not allowlisted, so it is disabled.
        assert!(!state.passes_allowlist("send_email"));
        assert_eq!(
            state
                .live_view()
                .disabled
                .iter()
                .map(|tool| tool.name.clone())
                .collect::<Vec<_>>(),
            vec!["send_email".to_string()]
        );
    }

    #[test]
    fn promote_moves_to_eager_and_persists() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("tool_tiers.json");
        let mut state = state();
        state.set_persist_path(Some(path.clone()));

        let newly =
            state.promote_searched_tools(&["send_email".to_string(), "send_email".to_string()]);
        assert_eq!(newly, vec!["send_email".to_string()]);
        assert!(names(&state.get_current_tools()).contains("send_email"));
        assert!(!state.searchable_names().contains("send_email"));
        assert_eq!(state.load_persisted_tools(), vec!["send_email".to_string()]);
        assert!(
            state
                .promote_searched_tools(&["send_email".to_string()])
                .is_empty()
        );
    }

    #[test]
    fn persist_merges_other_keys() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("nested/tool_tiers.json");
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(&path, br#"{"saved_on_version":"0.2.19"}"#).expect("write");
        let mut state = state();
        state.set_persist_path(Some(path.clone()));
        state.promote_searched_tools(&["browser_upload".to_string()]);
        let parsed: Value =
            serde_json::from_slice(&std::fs::read(&path).expect("read")).expect("json");
        assert_eq!(parsed["saved_on_version"], "0.2.19");
        assert_eq!(parsed["loaded_tools"], json!(["browser_upload"]));
    }

    #[test]
    fn restore_heals_against_registered_and_allowlist() {
        let mut state = state();
        state.set_enabled_allowlist(Some(vec![
            "browser_upload".to_string(),
            "browser_interact".to_string(),
        ]));
        let registered = BTreeSet::from([
            "browser_upload".to_string(),
            "browser_interact".to_string(),
            "send_email".to_string(),
        ]);
        state.restore_loaded_tools(
            &[
                "browser_upload".to_string(),
                "send_email".to_string(),
                "gone".to_string(),
            ],
            &registered,
        );
        assert_eq!(state.loaded_tool_names(), &["browser_upload".to_string()]);
    }

    #[test]
    fn unregistered_allowlisted_names_are_reported() {
        let mut state = state();
        state.set_enabled_allowlist(Some(vec![
            "browser_interact".to_string(),
            "chart_render".to_string(),
        ]));
        assert_eq!(
            state.unregistered_allowlisted_names(),
            BTreeSet::from(["chart_render".to_string()])
        );
        assert_eq!(
            state.live_view().unavailable,
            vec!["chart_render".to_string()]
        );
    }

    #[test]
    fn inventory_is_sorted() {
        let state = state();
        let inventory = state.tool_inventory();
        assert_eq!(inventory["loaded"], vec!["browser_interact", "task_update"]);
        assert_eq!(
            inventory["searchable"],
            vec!["browser_upload", "send_email"]
        );
    }
}
