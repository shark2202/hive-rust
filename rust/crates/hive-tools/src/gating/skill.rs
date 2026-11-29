//! Skill pre-activation from tool names.
//!
//! Trace: RT-07 (tool gating) with DATA-07 (`hive-skills`). Parity:
//! `framework/skills/tool_gating.py::_TOOL_GATED_SKILLS`: a bundled skill is
//! pre-activated when a tool whose name starts with its prefix is available
//! (`browser_` → browser-automation, `terminal_` → terminal-tools-foundations,
//! `chart_` → chart-creation-foundations).

use hive_skills::tool_gating::TOOL_GATED_SKILLS;

/// The tool-name prefixes that pre-activate a bundled skill.
pub fn gated_skill_prefixes_for_tools(tool_names: &[String]) -> Vec<&'static str> {
    TOOL_GATED_SKILLS
        .iter()
        .filter(|gated| tool_names.iter().any(|name| name.starts_with(gated.prefix)))
        .map(|gated| gated.prefix)
        .collect()
}

/// Bundled skill directories pre-activated by `tool_names`, in table order.
pub fn preactivated_skill_dirs_for_tools(tool_names: &[String]) -> Vec<&'static str> {
    TOOL_GATED_SKILLS
        .iter()
        .filter(|gated| tool_names.iter().any(|name| name.starts_with(gated.prefix)))
        .map(|gated| gated.dir_name)
        .collect()
}

#[cfg(test)]
mod tests {
    // Parity: framework/skills/tool_gating.py (hive-skills integration).
    use super::*;

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|name| (*name).to_string()).collect()
    }

    #[test]
    fn prefix_matching_activates_the_bundled_skills() {
        assert_eq!(
            preactivated_skill_dirs_for_tools(&names(&["browser_setup", "read_file"])),
            vec!["browser-automation"]
        );
        assert_eq!(
            preactivated_skill_dirs_for_tools(&names(&["terminal_exec", "chart_render"])),
            vec!["terminal-tools-foundations", "chart-creation-foundations"]
        );
    }

    #[test]
    fn no_matching_prefix_activates_nothing() {
        assert!(preactivated_skill_dirs_for_tools(&names(&["read_file", "web_scrape"])).is_empty());
        assert!(gated_skill_prefixes_for_tools(&names(&[])).is_empty());
    }

    #[test]
    fn each_prefix_is_reported_once() {
        let prefixes = gated_skill_prefixes_for_tools(&names(&["browser_setup", "browser_click"]));
        assert_eq!(prefixes, vec!["browser_"]);
    }
}
