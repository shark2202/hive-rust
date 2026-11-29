//! Queen phases, phase prompts and the queen node definition.
//!
//! Trace: RT-10. Parity: `framework/agents/queen/nodes/__init__.py` (prompt
//! fragments, tool lists, `queen_node`, `finalize_queen_prompt`) and
//! `framework/tools/queen_lifecycle_tools.py` (`QUEEN_PHASES`,
//! `normalize_legacy_phase`). Reference: `go_hive/go-hive/internal/queen`
//! (`phase.go`, `prompts.go`).
//!
//! The prompt fragments live in [`crate::phase_prompts_data`], generated
//! byte-for-byte from the upstream module (`tests/fixtures/phase_prompts/
//! generate.py`); `tests/phase_prompts_golden.rs` compares all four
//! `(has_vision, crm)` compositions against Python output.
//!
//! The CRM passages are gated at composition time because upstream gates them
//! on `CRM_IN_THIS_BUILD` (the `framework.crm` module being importable). The
//! Rust build has no dynamic module probe; callers pass the capability flag.

use std::sync::OnceLock;

use regex::Regex;

use crate::phase_prompts_data::{
    QUEEN_BEHAVIOR_ALWAYS_BASE, QUEEN_BEHAVIOR_ALWAYS_REST, QUEEN_BEHAVIOR_INDEPENDENT,
    QUEEN_CHARACTER_CORE, QUEEN_COLONY_RULES, QUEEN_COMMUNICATION, QUEEN_DELEGATION_CRM,
    QUEEN_DELEGATION_INTRO, QUEEN_DELEGATION_STEPS, QUEEN_MEMORY_INSTRUCTIONS, QUEEN_PLAN_CRM,
    QUEEN_PROMOTE_STEP_CRM, QUEEN_ROLE_COLONY, QUEEN_ROLE_COLONY_CRM, QUEEN_ROLE_INDEPENDENT,
    QUEEN_TOOLS_COLONY, QUEEN_TOOLS_INDEPENDENT,
};

/// The two current queen phases.
///
/// Parity: `queen_lifecycle_tools.py::QUEEN_PHASES` (`independent`, `colony`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum QueenPhase {
    #[default]
    Independent,
    Colony,
}

impl QueenPhase {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Independent => "independent",
            Self::Colony => "colony",
        }
    }

    /// Parse a current phase name (legacy names are normalized separately).
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "independent" => Some(Self::Independent),
            "colony" => Some(Self::Colony),
            _ => None,
        }
    }

    /// Normalize a legacy name, then parse.
    pub fn from_raw(raw: &str) -> Option<Self> {
        let normalized = normalize_legacy_phase(Some(raw))?;
        Self::parse(&normalized)
    }
}

impl std::fmt::Display for QueenPhase {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// Translate legacy phase strings to their current equivalents.
///
/// Parity: `queen_lifecycle_tools.py::normalize_legacy_phase`. `None` and
/// current names pass through unchanged.
pub fn normalize_legacy_phase(phase: Option<&str>) -> Option<String> {
    let phase = phase?;
    let mapped = match phase {
        "working" | "reviewing" => "colony",
        "incubating" => "independent",
        other => other,
    };
    Some(mapped.to_string())
}

/// The queen character core, immutable across phases.
pub fn character_core() -> &'static str {
    QUEEN_CHARACTER_CORE
}

/// The per-phase role prompt: what the queen DOES in that phase.
pub fn role_prompt(phase: QueenPhase, crm: bool) -> String {
    match phase {
        QueenPhase::Independent => QUEEN_ROLE_INDEPENDENT.to_string(),
        QueenPhase::Colony => {
            let mut text = QUEEN_ROLE_COLONY.to_string();
            if crm {
                text.push_str(QUEEN_ROLE_COLONY_CRM);
            }
            text
        }
    }
}

/// The per-phase tool documentation block.
pub fn tools_prompt(phase: QueenPhase) -> &'static str {
    match phase {
        QueenPhase::Independent => QUEEN_TOOLS_INDEPENDENT,
        QueenPhase::Colony => QUEEN_TOOLS_COLONY,
    }
}

/// The shared "System Rules" block, including CRM plan passages when enabled.
///
/// Parity: `_queen_behavior_always` (base + plan CRM + rest + communication +
/// memory instructions).
pub fn behavior_always(crm: bool) -> String {
    let mut text = String::from(QUEEN_BEHAVIOR_ALWAYS_BASE);
    if crm {
        text.push_str(QUEEN_PLAN_CRM);
    }
    text.push_str(QUEEN_BEHAVIOR_ALWAYS_REST);
    text.push_str(QUEEN_COMMUNICATION);
    text.push_str(QUEEN_MEMORY_INSTRUCTIONS);
    text
}

/// The independent-phase behavior block.
pub fn behavior_independent() -> &'static str {
    QUEEN_BEHAVIOR_INDEPENDENT
}

/// The colony-phase behavior block (delegation loop + operating rules).
pub fn behavior_colony(crm: bool) -> String {
    let mut text = String::from(QUEEN_DELEGATION_INTRO);
    if crm {
        text.push_str(QUEEN_DELEGATION_CRM);
    }
    text.push_str(QUEEN_DELEGATION_STEPS);
    if crm {
        text.push_str(QUEEN_PROMOTE_STEP_CRM);
    }
    text.push_str(QUEEN_COLONY_RULES);
    text
}

fn vision_block_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    // INFALLIBLE: constant literal; exercised by `vision_blocks_are_resolved`.
    RE.get_or_init(|| {
        Regex::new(r"(?s)<!-- vision-only -->(.*?)<!-- /vision-only -->")
            .expect("constant vision-only regex")
    })
}

/// Resolve `<!-- vision-only -->` blocks for a model's capability.
///
/// Parity: `nodes/__init__.py::finalize_queen_prompt`.
pub fn finalize_queen_prompt(text: &str, has_vision: bool) -> String {
    if has_vision {
        vision_block_re().replace_all(text, "$1").into_owned()
    } else {
        vision_block_re().replace_all(text, "").into_owned()
    }
}

/// The two composed phase prompts, exactly as `QueenPhaseState` stores them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PhasePrompts {
    pub independent: String,
    pub colony: String,
}

/// Compose the independent and colony prompts.
///
/// Parity: `queen_orchestrator.py` (composition order: independent keeps
/// `always` before `independent`; colony puts `colony` before `always`).
pub fn build_phase_prompts(has_vision: bool, crm: bool) -> PhasePrompts {
    let always = behavior_always(crm);
    let independent = finalize_queen_prompt(
        &format!(
            "{}{}{}{}{}",
            character_core(),
            role_prompt(QueenPhase::Independent, crm),
            tools_prompt(QueenPhase::Independent),
            always,
            behavior_independent()
        ),
        has_vision,
    );
    let colony = finalize_queen_prompt(
        &format!(
            "{}{}{}{}{}",
            character_core(),
            role_prompt(QueenPhase::Colony, crm),
            tools_prompt(QueenPhase::Colony),
            behavior_colony(crm),
            always
        ),
        has_vision,
    );
    PhasePrompts {
        independent,
        colony,
    }
}

/// Tools visible in INDEPENDENT mode.
///
/// Parity: `nodes/__init__.py::_QUEEN_INDEPENDENT_TOOLS` (+ `crm_summary`).
pub fn independent_tools(crm: bool) -> Vec<String> {
    let mut tools: Vec<String> = QUEEN_INDEPENDENT_TOOLS
        .iter()
        .map(|name| (*name).to_string())
        .collect();
    if crm {
        tools.push("crm_summary".to_string());
    }
    tools
}

/// Tools visible in COLONY mode.
///
/// Parity: `nodes/__init__.py::_QUEEN_COLONY_TOOLS` (+ `crm_summary`).
pub fn colony_tools(crm: bool) -> Vec<String> {
    let mut tools: Vec<String> = QUEEN_COLONY_TOOLS
        .iter()
        .map(|name| (*name).to_string())
        .collect();
    if crm {
        tools.push("crm_summary".to_string());
    }
    tools
}

/// The sorted union of phase tools (`ALL_QUEEN_TOOLS`).
pub fn all_queen_tools(crm: bool) -> Vec<String> {
    let mut tools = independent_tools(crm);
    tools.extend(colony_tools(crm));
    tools.sort();
    tools.dedup();
    tools
}

/// The queen node definition (`queen_node`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueenNodeSpec {
    pub id: String,
    pub name: String,
    pub description: String,
    pub node_type: String,
    pub max_node_visits: i64,
    pub input_keys: Vec<String>,
    pub output_keys: Vec<String>,
    pub nullable_output_keys: Vec<String>,
    pub skip_judge: bool,
    pub tools: Vec<String>,
    pub system_prompt: String,
}

/// Build the queen node spec.
///
/// Parity: `nodes/__init__.py::queen_node` (the static `system_prompt` uses
/// the independent composition; the runtime swaps in `prompt_colony` after a
/// phase transition).
pub fn queen_node_spec(crm: bool) -> QueenNodeSpec {
    QueenNodeSpec {
        id: "queen".into(),
        name: "Queen".into(),
        description: "User's primary interactive interface. Operates in DM (independent) or colony mode (workers running or finished) depending on whether the user has confirmed a colony fork via the Create Colony popup.".into(),
        node_type: "event_loop".into(),
        max_node_visits: 0,
        input_keys: vec!["greeting".into()],
        output_keys: Vec::new(),
        nullable_output_keys: Vec::new(),
        skip_judge: true,
        tools: all_queen_tools(crm),
        system_prompt: build_phase_prompts_for_node(crm),
    }
}

/// The unfinalized independent composition used as `queen_node.system_prompt`.
fn build_phase_prompts_for_node(crm: bool) -> String {
    format!(
        "{}{}{}{}{}",
        character_core(),
        role_prompt(QueenPhase::Independent, crm),
        tools_prompt(QueenPhase::Independent),
        behavior_always(crm),
        behavior_independent()
    )
}

const QUEEN_INDEPENDENT_TOOLS: &[&str] = &[
    "suggest_colony",
    "task_create",
    "task_update",
    "task_list",
    "task_get",
    "search_tools",
    "write_skill",
    "list_queens",
    "message_queen",
];

const QUEEN_COLONY_TOOLS: &[&str] = &[
    "get_worker_status",
    "inject_message",
    "run_playbook",
    "get_playbook_status",
    "stop_playbook",
    "list_playbook_runs",
    "run_worker",
    "stop_worker",
    "write_skill",
    "set_trigger",
    "remove_trigger",
    "list_triggers",
    "tracker_sql",
    "tracker_register_writable",
    "tracker_upsert",
    "tracker_query",
    "task_create",
    "task_update",
    "task_list",
    "task_get",
    "search_tools",
    "list_queens",
    "message_queen",
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_phase_names_normalize() {
        assert_eq!(
            normalize_legacy_phase(Some("working")).as_deref(),
            Some("colony")
        );
        assert_eq!(
            normalize_legacy_phase(Some("reviewing")).as_deref(),
            Some("colony")
        );
        assert_eq!(
            normalize_legacy_phase(Some("incubating")).as_deref(),
            Some("independent")
        );
        assert_eq!(
            normalize_legacy_phase(Some("colony")).as_deref(),
            Some("colony")
        );
        assert_eq!(normalize_legacy_phase(None), None);
        assert_eq!(QueenPhase::from_raw("working"), Some(QueenPhase::Colony));
        assert_eq!(QueenPhase::from_raw("bogus"), None);
    }

    #[test]
    fn vision_blocks_are_resolved() {
        let text = "a<!-- vision-only -->pic<!-- /vision-only -->b";
        assert_eq!(finalize_queen_prompt(text, true), "apicb");
        assert_eq!(finalize_queen_prompt(text, false), "ab");
        assert_eq!(
            finalize_queen_prompt("no markers 😀", false),
            "no markers 😀"
        );
    }

    #[test]
    fn phase_prompts_keep_upstream_ordering() {
        let prompts = build_phase_prompts(false, false);
        let independent = &prompts.independent;
        let tools = independent.find("# Tools").unwrap();
        let rules = independent.find("# System Rules").unwrap();
        let execution = independent.find("## Independent execution").unwrap();
        assert!(tools < rules && rules < execution);

        let colony = &prompts.colony;
        let delegation = colony.find("## Delegation loop").unwrap();
        let rules = colony.find("# System Rules").unwrap();
        assert!(
            delegation < rules,
            "colony behavior must read before shared rules"
        );
    }

    #[test]
    fn crm_flag_gates_crm_passages_and_tool() {
        let without = build_phase_prompts(false, false);
        assert!(!without.colony.contains("shared team CRM"));
        assert!(!without.independent.contains("CRM"));
        let with = build_phase_prompts(false, true);
        assert!(with.colony.contains("shared team CRM"));
        assert!(with.independent.contains("GTM work plans the CRM"));

        assert!(
            all_queen_tools(false)
                .iter()
                .all(|tool| tool != "crm_summary")
        );
        assert!(
            all_queen_tools(true)
                .iter()
                .any(|tool| tool == "crm_summary")
        );
    }

    #[test]
    fn node_spec_tools_are_sorted_and_deduplicated() {
        let node = queen_node_spec(false);
        assert_eq!(node.id, "queen");
        assert_eq!(node.node_type, "event_loop");
        assert!(node.skip_judge);
        let mut sorted = node.tools.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(node.tools, sorted);
        assert!(node.tools.iter().any(|tool| tool == "suggest_colony"));
        assert!(node.tools.iter().any(|tool| tool == "run_worker"));
        assert!(node.system_prompt.contains("INDEPENDENT mode"));
    }

    #[test]
    fn prompts_carry_non_ascii_verbatim() {
        let prompts = build_phase_prompts(false, false);
        assert!(prompts.independent.contains("—"));
        assert!(prompts.colony.contains("→"));
    }
}
