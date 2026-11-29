//! Tool-gated pre-activation of bundled skills.
//!
//! Trace: DATA-07. Parity: `framework/skills/tool_gating.py`.
//!
//! Maps tool-name prefixes to bundled skills whose full body is appended to
//! the catalog prompt whenever a matching tool is available.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use crate::bundled;

/// Bundled trees searched for tool-gated skills, in order.
pub const BUNDLED_DIRS: &[&str] = &["_default_skills", "_preset_skills"];

/// One `(tool-name prefix, skill directory, display name)` mapping.
#[derive(Clone, Copy, Debug)]
pub struct ToolGatedSkill {
    pub prefix: &'static str,
    pub dir_name: &'static str,
    pub display: &'static str,
}

pub const TOOL_GATED_SKILLS: &[ToolGatedSkill] = &[
    ToolGatedSkill {
        prefix: "browser_",
        dir_name: "browser-automation",
        display: "hive.browser-automation",
    },
    ToolGatedSkill {
        prefix: "terminal_",
        dir_name: "terminal-tools-foundations",
        display: "hive.terminal-tools-foundations",
    },
    ToolGatedSkill {
        prefix: "chart_",
        dir_name: "chart-creation-foundations",
        display: "hive.chart-creation-foundations",
    },
];

fn body_cache() -> &'static Mutex<HashMap<String, String>> {
    static CACHE: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Clear the cached bodies (tests, or after a bundled-tree change).
pub fn reset_tool_gated_body_cache() {
    if let Ok(mut cache) = body_cache().lock() {
        cache.clear();
    }
}

fn load_body(root: &Path, dir_name: &str) -> String {
    let cache_key = format!("{}::{dir_name}", root.display());
    if let Ok(cache) = body_cache().lock()
        && let Some(body) = cache.get(&cache_key)
    {
        return body.clone();
    }

    let mut body = String::new();
    for parent in BUNDLED_DIRS {
        let candidate = root.join(parent).join(dir_name).join("SKILL.md");
        if candidate.exists() {
            body = read_body(&candidate);
            break;
        }
    }
    if let Ok(mut cache) = body_cache().lock() {
        cache.insert(cache_key, body.clone());
    }
    body
}

fn read_body(path: &Path) -> String {
    let Ok(raw) = fs::read_to_string(path) else {
        return String::new();
    };
    if raw.starts_with("---") {
        let parts: Vec<&str> = raw.splitn(3, "---").collect();
        if parts.len() >= 3 {
            return crate::pyutil::py_strip(parts[2]).to_string();
        }
    }
    crate::pyutil::py_strip(&raw).to_string()
}

/// Append matching pre-activated skill bodies to `base_catalog_prompt`.
pub fn augment_catalog_for_tools_with_root(
    base_catalog_prompt: &str,
    tool_names: &[String],
    bundled_root: &Path,
) -> String {
    let names: Vec<&String> = tool_names.iter().filter(|name| !name.is_empty()).collect();
    if names.is_empty() {
        return base_catalog_prompt.to_string();
    }

    let mut blocks = Vec::new();
    for gated in TOOL_GATED_SKILLS {
        if !names.iter().any(|name| name.starts_with(gated.prefix)) {
            continue;
        }
        let body = load_body(bundled_root, gated.dir_name);
        if body.is_empty() {
            continue;
        }
        blocks.push(format!(
            "--- Pre-Activated Skill: {} ---\n{body}",
            gated.display
        ));
    }
    if blocks.is_empty() {
        return base_catalog_prompt.to_string();
    }
    let suffix = blocks.join("\n\n");
    if base_catalog_prompt.is_empty() {
        suffix
    } else {
        format!("{base_catalog_prompt}\n\n{suffix}")
    }
}

/// Resolve the bundled root from `HIVE_HOME`, then augment.
pub fn augment_catalog_for_tools(base_catalog_prompt: &str, tool_names: &[String]) -> String {
    let root: Option<PathBuf> = bundled::cache_root()
        .and_then(|root| bundled::ensure_bundled(&root).ok())
        .map(|dirs| dirs.root);
    match root {
        Some(root) => augment_catalog_for_tools_with_root(base_catalog_prompt, tool_names, &root),
        None => base_catalog_prompt.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bundled_root() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let dirs = bundled::ensure_bundled(&dir.path().join("bundled")).unwrap();
        (dir, dirs.root)
    }

    // Parity-exempt: augment_catalog_for_tools is asserted only indirectly in
    // Python; an empty/blank tool list must not change the catalog.
    #[test]
    fn no_tool_names_leaves_catalog_unchanged() {
        let (_dir, root) = bundled_root();
        for names in [vec![], vec![String::new()]] {
            assert_eq!(
                augment_catalog_for_tools_with_root("<catalog>", &names, &root),
                "<catalog>"
            );
        }
    }

    // Parity-exempt: an unknown tool prefix passes through unchanged.
    #[test]
    fn unknown_tool_leaves_catalog_unchanged() {
        let (_dir, root) = bundled_root();
        assert_eq!(
            augment_catalog_for_tools_with_root("<catalog>", &["read_file".to_string()], &root),
            "<catalog>"
        );
    }

    // Parity: core/tests/test_worker_tool_tiers.py::test_gating_reads_eager_set_not_pool
    #[test]
    fn browser_tool_appends_stripped_body() {
        reset_tool_gated_body_cache();
        let (_dir, root) = bundled_root();
        let got =
            augment_catalog_for_tools_with_root("<catalog>", &["browser_click".to_string()], &root);
        assert!(got.starts_with("<catalog>\n\n"), "{got}");
        assert!(
            got.contains(
                "--- Pre-Activated Skill: hive.browser-automation ---\n# GCU Browser Automation"
            ),
            "{got}"
        );
        assert!(!got.contains("name: hive.browser-automation"));
    }

    // Parity-exempt: preset-skill lookup for chart_render has no direct Python
    // test; the body lives under `_preset_skills`.
    #[test]
    fn preset_skill_is_found_and_empty_base_has_no_leading_blank() {
        reset_tool_gated_body_cache();
        let (_dir, root) = bundled_root();
        let got = augment_catalog_for_tools_with_root("", &["chart_render".to_string()], &root);
        assert!(
            got.starts_with("--- Pre-Activated Skill: hive.chart-creation-foundations ---\n"),
            "{got}"
        );
        assert!(!got.starts_with('\n'));
    }

    // Parity-exempt: blocks are emitted in table order.
    #[test]
    fn blocks_follow_table_order() {
        reset_tool_gated_body_cache();
        let (_dir, root) = bundled_root();
        let got = augment_catalog_for_tools_with_root(
            "<catalog>",
            &["terminal_exec".to_string(), "browser_click".to_string()],
            &root,
        );
        let browser = got
            .find("Pre-Activated Skill: hive.browser-automation")
            .unwrap();
        let terminal = got
            .find("Pre-Activated Skill: hive.terminal-tools-foundations")
            .unwrap();
        assert!(browser < terminal);
    }

    #[test]
    fn missing_bundled_root_leaves_catalog_unchanged() {
        reset_tool_gated_body_cache();
        let dir = tempfile::tempdir().unwrap();
        let got = augment_catalog_for_tools_with_root(
            "<catalog>",
            &["browser_click".to_string()],
            dir.path(),
        );
        assert_eq!(got, "<catalog>");
    }

    #[test]
    fn body_without_frontmatter_is_trimmed_whole() {
        let dir = tempfile::tempdir().unwrap();
        let skill_dir = dir.path().join("_default_skills/browser-automation");
        fs::create_dir_all(&skill_dir).unwrap();
        fs::write(skill_dir.join("SKILL.md"), "  plain body  \n").unwrap();
        assert_eq!(read_body(&skill_dir.join("SKILL.md")), "plain body");
    }
}
