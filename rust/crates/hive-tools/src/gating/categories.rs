//! Tool categories and default eager sets.
//!
//! Trace: RT-07. Parity: `framework/tools/harness_tools.py` (harness groups)
//! and `framework/agents/queen/queen_tools_defaults.py` (category tables and
//! keep-sets), ported through `go_hive/internal/tools/tier_defaults.go`.
//!
//! A category entry is either a concrete tool name or `@server:<name>`, which
//! expands to every tool the Tool Library catalog recorded for that server.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

/// Categories in their canonical presentation order.
const CATEGORY_ORDER: &[&str] = &[
    "file_ops",
    "code_editing",
    "terminal_basic",
    "terminal_advanced",
    "spreadsheet_advanced",
    "browser_basic",
    "browser_interaction",
    "browser_core",
    "browser_extended",
    "terminal_core",
    "terminal_extended",
    "files_core",
    "context_core",
    "web_core",
    "http_core",
    "research",
    "context_awareness",
    "charts",
    "media",
    "email_senders",
];

/// Queen default eager categories (the always-enabled keep-set).
const ALWAYS_ENABLED_CATEGORIES: &[&str] = &[
    "file_ops",
    "terminal_basic",
    "context_awareness",
    "browser_core",
];

/// Worker default eager categories (measured hot core).
const WORKER_ALWAYS_ENABLED_CATEGORIES: &[&str] = &[
    "browser_core",
    "terminal_core",
    "files_core",
    "context_core",
    "web_core",
];

fn entries(category: &str) -> &'static [&'static str] {
    match category {
        "file_ops" => &["pdf_read", "attach_file"],
        "code_editing" => &["read_file", "edit_file"],
        "terminal_basic" => &[
            "terminal_exec",
            "terminal_rg",
            "terminal_glob",
            "terminal_output_get",
            "terminal_job_logs",
            "terminal_job_manage",
        ],
        "terminal_advanced" => &[
            "terminal_job_start",
            "terminal_job_manage",
            "terminal_job_logs",
            "terminal_output_get",
            "terminal_pty_open",
            "terminal_pty_run",
            "terminal_pty_close",
        ],
        "spreadsheet_advanced" => &[
            "csv_read",
            "csv_info",
            "csv_write",
            "csv_append",
            "csv_sql",
            "excel_read",
            "excel_info",
            "excel_write",
            "excel_append",
            "excel_search",
            "excel_sheet_list",
            "excel_sql",
        ],
        "browser_basic" | "browser_interaction" | "browser_core" | "browser_extended" => {
            &["browser_setup"]
        }
        "terminal_core" => &[
            "terminal_exec",
            "terminal_output_get",
            "terminal_job_logs",
            "terminal_job_manage",
        ],
        "terminal_extended" => &["terminal_rg", "terminal_glob"],
        "files_core" => &["attach_file"],
        "context_core" => &["get_current_time", "get_account_info"],
        "web_core" => &["web_scrape"],
        "http_core" => &["http_request", "http_download", "http_upload"],
        "research" => &["web_scrape", "pdf_read"],
        "context_awareness" => &[
            "get_current_time",
            "get_account_info",
            "search_messages",
            "search_timeline",
        ],
        "charts" => &["@server:chart-tools"],
        "media" => &["image_generate"],
        "email_senders" => &[
            "list_senders",
            "setup_email_sender",
            "send_from_sender",
            "pick_sender",
            "send_campaign",
            "sender_history",
            "suppress_recipient",
            "list_suppressed",
            "adjust_sender",
        ],
        _ => &[],
    }
}

/// The category table (resolved to owned entries so callers can iterate it).
pub fn tool_categories() -> BTreeMap<&'static str, Vec<&'static str>> {
    CATEGORY_ORDER
        .iter()
        .map(|category| (*category, entries(category).to_vec()))
        .collect()
}

/// Category names in presentation order.
pub fn list_category_names() -> Vec<&'static str> {
    CATEGORY_ORDER.to_vec()
}

/// Expand one category to tool names.
///
/// Parity: `ResolveCategoryTools` (`go_hive/internal/tools/tier_defaults.go`).
/// Duplicates preserve first occurrence; an unresolvable `@server:` entry is
/// skipped.
pub fn resolve_category_tools(
    category: &str,
    catalog: Option<&BTreeMap<String, Vec<Value>>>,
) -> Vec<String> {
    let mut names = Vec::new();
    let mut seen = BTreeSet::new();
    for entry in entries(category) {
        if let Some(server) = entry.strip_prefix("@server:") {
            let Some(catalog) = catalog else {
                continue;
            };
            for tool in catalog.get(server).into_iter().flatten() {
                let Some(name) = tool.get("name").and_then(Value::as_str) else {
                    continue;
                };
                if name.is_empty() {
                    continue;
                }
                if seen.insert(name.to_string()) {
                    names.push(name.to_string());
                }
            }
            continue;
        }
        if seen.insert((*entry).to_string()) {
            names.push((*entry).to_string());
        }
    }
    names
}

fn expand_categories(
    categories: &[&str],
    catalog: Option<&BTreeMap<String, Vec<Value>>>,
) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    let mut ordered: Vec<&str> = categories.to_vec();
    ordered.sort_unstable();
    for category in ordered {
        names.extend(resolve_category_tools(category, catalog));
    }
    names
}

/// Queen default eager tool names.
pub fn always_enabled_tool_names(
    catalog: Option<&BTreeMap<String, Vec<Value>>>,
) -> BTreeSet<String> {
    expand_categories(ALWAYS_ENABLED_CATEGORIES, catalog)
}

/// Worker default eager tool names.
pub fn worker_always_enabled_tool_names(
    catalog: Option<&BTreeMap<String, Vec<Value>>>,
) -> BTreeSet<String> {
    expand_categories(WORKER_ALWAYS_ENABLED_CATEGORIES, catalog)
}

/// Queen default eager categories.
pub fn always_enabled_categories() -> &'static [&'static str] {
    ALWAYS_ENABLED_CATEGORIES
}

/// Worker default eager categories.
pub fn worker_always_enabled_categories() -> &'static [&'static str] {
    WORKER_ALWAYS_ENABLED_CATEGORIES
}

#[cfg(test)]
mod tests {
    // Parity: framework/tools/harness_tools.py, queen_tools_defaults.py and
    // core/tests/test_toolset_tier_invariants.py (go tier_invariants_test.go).
    use super::*;
    use serde_json::json;

    #[test]
    fn category_names_are_stable_and_ordered() {
        let names = list_category_names();
        assert_eq!(names.first(), Some(&"file_ops"));
        assert_eq!(names.len(), 20);
        assert_eq!(tool_categories().len(), 20);
    }

    #[test]
    fn server_shorthand_expands_from_catalog_and_dedupes() {
        let catalog = BTreeMap::from([(
            "chart-tools".to_string(),
            vec![
                json!({"name": "chart_render"}),
                json!({"name": "chart_render"}),
            ],
        )]);
        assert_eq!(
            resolve_category_tools("charts", Some(&catalog)),
            vec!["chart_render".to_string()]
        );
        assert!(resolve_category_tools("charts", None).is_empty());
    }

    #[test]
    fn browser_split_partitions_legacy_categories() {
        let core: BTreeSet<String> = resolve_category_tools("browser_core", None)
            .into_iter()
            .collect();
        let extended: BTreeSet<String> = resolve_category_tools("browser_extended", None)
            .into_iter()
            .collect();
        let legacy: BTreeSet<String> = [
            resolve_category_tools("browser_basic", None),
            resolve_category_tools("browser_interaction", None),
        ]
        .concat()
        .into_iter()
        .collect();
        assert_eq!(core, BTreeSet::from(["browser_setup".to_string()]));
        assert_eq!(core.intersection(&extended).count(), 1);
        let union: BTreeSet<String> = core.union(&extended).cloned().collect();
        assert_eq!(union, legacy);
    }

    #[test]
    fn terminal_split_partitions_basic() {
        let core: BTreeSet<String> = resolve_category_tools("terminal_core", None)
            .into_iter()
            .collect();
        let extended: BTreeSet<String> = resolve_category_tools("terminal_extended", None)
            .into_iter()
            .collect();
        let basic: BTreeSet<String> = resolve_category_tools("terminal_basic", None)
            .into_iter()
            .collect();
        assert!(core.is_disjoint(&extended));
        let union: BTreeSet<String> = core.union(&extended).cloned().collect();
        assert_eq!(union, basic);
    }

    #[test]
    fn worker_keep_set_excludes_measured_cold_tail_and_stays_small() {
        let eager = worker_always_enabled_tool_names(None);
        let measured_cold = [
            "browser_upload",
            "browser_dialog_respond",
            "browser_console",
            "browser_html",
            "browser_get_text",
            "browser_select",
            "browser_resize",
            "search_messages",
            "terminal_rg",
            "terminal_glob",
            "pdf_read",
        ];
        for cold in measured_cold {
            assert!(
                !eager.contains(cold),
                "{cold} re-entered the worker eager tier"
            );
        }
        assert!(
            eager.len() <= 24,
            "worker keep-set grew to {} names",
            eager.len()
        );
        for hot in [
            "browser_setup",
            "terminal_exec",
            "attach_file",
            "web_scrape",
        ] {
            assert!(
                eager.contains(hot),
                "{hot} missing from the worker keep-set"
            );
        }
    }

    #[test]
    fn queen_eager_tier_excludes_browser_cold_tail() {
        let eager = always_enabled_tool_names(None);
        for cold in ["browser_upload", "browser_console", "browser_html"] {
            assert!(!eager.contains(cold));
        }
        assert!(eager.contains("browser_setup"));
    }
}
