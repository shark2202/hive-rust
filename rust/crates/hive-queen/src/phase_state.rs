//! Queen phase state and the static system-prompt assembly.
//!
//! Trace: RT-10. Parity: `framework/tools/queen_lifecycle_tools.py`
//! (`QueenPhaseState.get_static_prompt`, `render_recall_block`,
//! `switch_to_independent`, `persist_phase`, `persist_loaded_tools`) and
//! `framework/server/queen_orchestrator.py` (phase prompt composition).
//!
//! The runtime keeps mutable state here; model calls and event publication
//! stay with the caller. `switch_to_independent` returns the transition data
//! the orchestrator uses to publish `QUEEN_PHASE_CHANGED` and inject the
//! phase-change notice.

use std::path::Path;

use serde_json::{Map, Value};

use crate::QueenResult;
use crate::identity_prompt::format_queen_identity_prompt;
use crate::phase::{PhasePrompts, QueenPhase, colony_tools, independent_tools};
use crate::profile::QueenProfile;

/// Mutable queen operating state.
#[derive(Clone, Debug, Default)]
pub struct QueenPhaseState {
    pub phase: QueenPhase,
    pub independent_tools: Vec<String>,
    pub colony_tools: Vec<String>,
    pub queen_id: Option<String>,
    pub queen_profile: Option<QueenProfile>,
    pub queen_identity_prompt: String,
    pub prompt_independent: String,
    pub prompt_colony: String,
    pub protocols_prompt: String,
    pub skills_catalog_prompt: String,
    /// Pre-rendered "Connected integrations" block.
    pub credentials_block: String,
    pub mcp_cli_prompt: String,
    pub cached_global_recall_block: String,
    pub cached_queen_recall_block: String,
}

impl QueenPhaseState {
    /// State for `phase` with the phase tool lists populated.
    pub fn new(phase: QueenPhase) -> Self {
        Self {
            phase,
            independent_tools: independent_tools(false),
            colony_tools: colony_tools(false),
            ..Self::default()
        }
    }

    /// Install the composed phase prompts and the phase tool lists.
    pub fn set_prompts(&mut self, prompts: PhasePrompts, crm: bool) {
        self.prompt_independent = prompts.independent;
        self.prompt_colony = prompts.colony;
        self.independent_tools = independent_tools(crm);
        self.colony_tools = colony_tools(crm);
    }

    /// Format and store the queen identity prompt.
    ///
    /// Parity: `queen_orchestrator.py::materialize_queen_identity` (runtime
    /// passes `max_examples=0` so the persona stays compact).
    pub fn set_identity(&mut self, queen_id: &str, profile: &QueenProfile) {
        self.queen_id = Some(queen_id.to_string());
        self.queen_profile = Some(profile.clone());
        self.queen_identity_prompt = format_queen_identity_prompt(profile, Some(0));
    }

    /// Copy the rendered skill prompts off a manager.
    pub fn set_skills_prompts(&mut self, protocols_prompt: &str, skills_catalog_prompt: &str) {
        self.protocols_prompt = protocols_prompt.to_string();
        self.skills_catalog_prompt = skills_catalog_prompt.to_string();
    }

    /// The phase-filtered skill catalog for a reminder.
    ///
    /// Parity: `queen_orchestrator.py` (`skills_catalog_prompt_for_phase`).
    pub fn phase_skills_catalog(manager: &hive_skills::SkillsManager, phase: QueenPhase) -> String {
        manager.skills_catalog_prompt_for_phase(Some(phase.as_str()))
    }

    /// The stable portion of the system prompt for the current phase.
    ///
    /// Parity: `QueenPhaseState.get_static_prompt`: identity, soul, phase
    /// base, credentials, MCP CLI servers, default skill protocols — in that
    /// order, empty parts skipped. The skills catalog, searchable-tool
    /// manifest and recalled memories deliberately ride the conversation as
    /// reminders instead, so the cached prefix stays warm.
    pub fn get_static_prompt(&self, soul: &str) -> String {
        let base = match self.phase {
            QueenPhase::Colony => &self.prompt_colony,
            QueenPhase::Independent => &self.prompt_independent,
        };
        let mut parts: Vec<&str> = Vec::new();
        if !self.queen_identity_prompt.is_empty() {
            parts.push(&self.queen_identity_prompt);
        }
        if !soul.is_empty() {
            parts.push(soul);
        }
        parts.push(base);
        if !self.credentials_block.is_empty() {
            parts.push(&self.credentials_block);
        }
        if !self.mcp_cli_prompt.is_empty() {
            parts.push(&self.mcp_cli_prompt);
        }
        if !self.protocols_prompt.is_empty() {
            parts.push(&self.protocols_prompt);
        }
        parts.join("\n\n")
    }

    /// Join the cached recall blocks into one deliverable block.
    ///
    /// Parity: `QueenPhaseState.render_recall_block`.
    pub fn render_recall_block(&self) -> String {
        let mut parts: Vec<&str> = Vec::new();
        if !self.cached_global_recall_block.is_empty() {
            parts.push(&self.cached_global_recall_block);
        }
        if !self.cached_queen_recall_block.is_empty() {
            parts.push(&self.cached_queen_recall_block);
        }
        parts.join("\n\n")
    }

    /// Cache the two recall blocks built for a user turn.
    pub fn set_cached_recall(&mut self, global: impl Into<String>, queen: impl Into<String>) {
        self.cached_global_recall_block = global.into();
        self.cached_queen_recall_block = queen.into();
    }

    /// Switch to the independent phase.
    ///
    /// Parity: `QueenPhaseState.switch_to_independent`. No-ops (and reports
    /// `changed=false`) when already independent.
    pub fn switch_to_independent(&mut self, source: &str) -> PhaseTransition {
        let from = self.phase;
        if from == QueenPhase::Independent {
            return PhaseTransition {
                changed: false,
                from,
                to: from,
                source: source.to_string(),
                tool_names: self.independent_tools.clone(),
            };
        }
        self.phase = QueenPhase::Independent;
        PhaseTransition {
            changed: true,
            from,
            to: QueenPhase::Independent,
            source: source.to_string(),
            tool_names: self.independent_tools.clone(),
        }
    }

    /// Merge the current phase into `meta.json`.
    ///
    /// Parity: `QueenPhaseState.persist_phase` / `_persist_meta`: read the
    /// existing object, skip a no-op, write compact JSON.
    pub fn persist_phase(&self, meta_path: &Path) -> QueenResult<()> {
        let mut updates = Map::new();
        updates.insert(
            "phase".to_string(),
            Value::String(self.phase.as_str().to_string()),
        );
        persist_meta(meta_path, updates)
    }

    /// Merge the searched-and-loaded tool names into `meta.json`.
    ///
    /// The loaded set lives on the tool-gating state in the ported runtime;
    /// this method mirrors upstream's write shape for callers that own it.
    pub fn persist_loaded_tools(
        &self,
        meta_path: &Path,
        loaded_tools: &[String],
    ) -> QueenResult<()> {
        let mut updates = Map::new();
        updates.insert(
            "loaded_tools".to_string(),
            Value::Array(loaded_tools.iter().cloned().map(Value::String).collect()),
        );
        persist_meta(meta_path, updates)
    }
}

/// The observable result of a phase switch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PhaseTransition {
    pub changed: bool,
    pub from: QueenPhase,
    pub to: QueenPhase,
    pub source: String,
    pub tool_names: Vec<String>,
}

impl PhaseTransition {
    /// The `[PHASE CHANGE]` notice upstream injects for non-tool sources.
    pub fn notification(&self) -> Option<String> {
        if !self.changed || self.source == "tool" {
            return None;
        }
        Some(format!(
            "[PHASE CHANGE] Switched to INDEPENDENT mode. You are the agent — execute the task directly. Available tools: {}.",
            self.tool_names.join(", ")
        ))
    }
}

fn persist_meta(meta_path: &Path, updates: Map<String, Value>) -> QueenResult<()> {
    let mut existing: Map<String, Value> = match std::fs::read(meta_path) {
        Ok(bytes) => serde_json::from_slice::<Value>(&bytes)
            .ok()
            .and_then(|value| value.as_object().cloned())
            .unwrap_or_default(),
        Err(_) => Map::new(),
    };
    if updates
        .iter()
        .all(|(key, value)| existing.get(key) == Some(value))
    {
        return Ok(());
    }
    existing.extend(updates);
    let data = serde_json::to_vec(&Value::Object(existing))?;
    hive_foundation::atomicfs::write_file(meta_path, &data, None)?;
    Ok(())
}

/// Read the persisted phase from `meta.json` (legacy names normalized).
///
/// Parity: `queen_orchestrator.py` (meta.json `phase` is canonical on resume).
pub fn persisted_phase(meta_path: &Path) -> Option<QueenPhase> {
    let bytes = std::fs::read(meta_path).ok()?;
    let value: Value = serde_json::from_slice(&bytes).ok()?;
    let raw = value.get("phase")?.as_str()?;
    QueenPhase::from_raw(raw)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profile::ProfileKind;

    fn prompts() -> PhasePrompts {
        crate::phase::build_phase_prompts(false, false)
    }

    #[test]
    fn static_prompt_order_and_empty_parts_skipped() {
        let mut state = QueenPhaseState::new(QueenPhase::Independent);
        state.set_prompts(prompts(), false);
        state.queen_identity_prompt = "IDENTITY".into();
        state.credentials_block = "CREDS".into();
        state.protocols_prompt = "PROTOCOLS".into();
        let text = state.get_static_prompt("SOUL");
        let identity = text.find("IDENTITY").unwrap();
        let soul = text.find("SOUL").unwrap();
        let base = text.find("INDEPENDENT mode").unwrap();
        let creds = text.find("CREDS").unwrap();
        let protocols = text.find("PROTOCOLS").unwrap();
        assert!(identity < soul && soul < base && base < creds && creds < protocols);

        let bare = QueenPhaseState::new(QueenPhase::Independent);
        assert_eq!(bare.get_static_prompt(""), "");
    }

    #[test]
    fn identity_uses_zero_examples() {
        let profile = QueenProfile::from_yaml_str(
            "name: Ada\ntitle: Head\ncore_traits: C\nhidden_background:\n  past_wound: w\n  deep_motive: m\n  behavioral_mapping: b\nbehavior_triggers:\n  - trigger: t\n    reaction: r\nworld_lore:\n  habitat: h\n  lexicon: l\nexamples:\n  - user: u\n    internal: i\n    response: r\nportrait:\n  cut: c\n  face: f\n  hair: h\n  skin: s\ndefault_tool_categories: []\ndefault_preset_skills: []\n",
            ProfileKind::Default,
        )
        .unwrap();
        let mut state = QueenPhaseState::new(QueenPhase::Independent);
        state.set_identity("queen_growth", &profile);
        assert_eq!(state.queen_id.as_deref(), Some("queen_growth"));
        assert!(!state.queen_identity_prompt.contains("<roleplay_examples>"));
    }

    #[test]
    fn recall_blocks_join_in_scope_order() {
        let mut state = QueenPhaseState::new(QueenPhase::Independent);
        state.set_cached_recall("GLOBAL", "QUEEN");
        assert_eq!(state.render_recall_block(), "GLOBAL\n\nQUEEN");
        state.set_cached_recall("", "QUEEN");
        assert_eq!(state.render_recall_block(), "QUEEN");
    }

    #[test]
    fn phase_switch_reports_transition_and_notification() {
        let mut state = QueenPhaseState::new(QueenPhase::Colony);
        let transition = state.switch_to_independent("frontend");
        assert!(transition.changed);
        assert_eq!(transition.from, QueenPhase::Colony);
        assert_eq!(state.phase, QueenPhase::Independent);
        assert!(
            transition
                .notification()
                .unwrap()
                .contains("INDEPENDENT mode")
        );

        let again = state.switch_to_independent("tool");
        assert!(!again.changed);
        assert!(again.notification().is_none());
    }

    #[test]
    fn persist_phase_merges_existing_meta() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("meta.json");
        std::fs::write(&path, r#"{"keep":true,"phase":"colony"}"#).unwrap();
        let state = QueenPhaseState::new(QueenPhase::Independent);
        state.persist_phase(&path).unwrap();
        let value: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(value["keep"], Value::Bool(true));
        assert_eq!(value["phase"], Value::String("independent".into()));
        assert_eq!(persisted_phase(&path), Some(QueenPhase::Independent));
    }

    #[test]
    fn persist_loaded_tools_writes_list() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("meta.json");
        let state = QueenPhaseState::new(QueenPhase::Colony);
        state
            .persist_loaded_tools(&path, &["alpha".into(), "beta".into()])
            .unwrap();
        let value: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(value["loaded_tools"][1], Value::String("beta".into()));
    }

    #[test]
    fn invalid_meta_reads_as_none() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("meta.json");
        std::fs::write(&path, "not json").unwrap();
        assert_eq!(persisted_phase(&path), None);
        std::fs::write(&path, r#"{"phase":"working"}"#).unwrap();
        assert_eq!(persisted_phase(&path), Some(QueenPhase::Colony));
    }

    #[test]
    fn phase_skills_catalog_uses_manager_prompt() {
        let manager = hive_skills::SkillsManager::from_precomputed("CATALOG", "PROTOCOLS");
        assert_eq!(
            QueenPhaseState::phase_skills_catalog(&manager, QueenPhase::Colony),
            "CATALOG"
        );
    }
}
