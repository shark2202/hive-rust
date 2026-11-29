//! Queen persona profiles and their schema validation.
//!
//! Trace: RT-10. Parity: `framework/agents/queen/queen_profiles.py`;
//! contract: `contracts/queen-profile.schema.json` (ADR-004). Reference:
//! `go_hive/go-hive/internal/queen` (`profile.go`).
//!
//! A profile is either a *default* entry (`queen_defaults/<id>.yaml`, persona
//! plus capability defaults) or a *persona* copy written to
//! `queens/<id>/profile.yaml` (capability defaults stripped, upstream
//! `_persona_only`). Both shapes are validated separately because the schema
//! requires the capability keys only on the default catalog files.
//!
//! Rust additions over the Python loader (behaviour unchanged):
//! * `core_traits` accepts the legacy key `persona`; upstream's
//!   `create_queen_profile(persona=...)` wrote the value into `core_traits`,
//!   so old hand-written profiles keep loading.
//! * the CJK slug fallback is a stable FNV-1a of the name rather than
//!   Python's process-salted `hash()` (see `slugify_queen_id`).

use std::collections::BTreeSet;
use std::sync::OnceLock;

use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::{QueenError, QueenResult};

/// The 13 built-in queen ids, sorted (`DEFAULT_QUEENS` keys in catalog order).
pub const DEFAULT_QUEEN_IDS: [&str; 13] = [
    "queen_brand_design",
    "queen_content_creation",
    "queen_finance_fundraising",
    "queen_growth",
    "queen_lead_gen",
    "queen_legal",
    "queen_market_research",
    "queen_operations",
    "queen_outbound",
    "queen_product_strategy",
    "queen_sales",
    "queen_talent",
    "queen_technology",
];

/// Which shape of profile is being validated.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProfileKind {
    /// A shipped `queen_defaults/*.yaml` entry (capability keys required).
    Default,
    /// A materialized `profile.yaml` (persona only).
    Persona,
}

/// One default queen persona plus its capability defaults.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QueenProfile {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub title: String,
    /// Legacy alias `persona` is upstream's `create_queen_profile` spelling.
    #[serde(default, alias = "persona")]
    pub core_traits: String,
    #[serde(default)]
    pub skills: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hidden_background: Option<HiddenBackground>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub psychological_profile: Option<PsychologicalProfile>,
    #[serde(default)]
    pub behavior_triggers: Vec<BehaviorTrigger>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub world_lore: Option<WorldLore>,
    #[serde(default)]
    pub examples: Vec<QueenExample>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub portrait: Option<Portrait>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_tool_categories: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_preset_skills: Option<Vec<String>>,
}

impl QueenProfile {
    /// Parse and validate YAML text.
    pub fn from_yaml_str(text: &str, kind: ProfileKind) -> QueenResult<Self> {
        // Parse YAML first so syntax errors keep their own error variant; the
        // typed conversion then isolates schema violations.
        let value: serde_yaml::Value = serde_yaml::from_str(text)?;
        let profile: Self = serde_yaml::from_value(value)
            .map_err(|error| QueenError::invalid_profile(error.to_string()))?;
        profile.validate(kind)?;
        Ok(profile)
    }

    /// Parse and validate a `profile.yaml` on disk.
    pub fn from_yaml_file(path: &std::path::Path, kind: ProfileKind) -> QueenResult<Self> {
        let text = std::fs::read_to_string(path)?;
        Self::from_yaml_str(&text, kind)
    }

    /// Render the profile back to YAML (`sort_keys=False`, unicode preserved).
    pub fn to_yaml_string(&self) -> QueenResult<String> {
        Ok(serde_yaml::to_string(self)?)
    }

    /// The persona half written to `profile.yaml`: capability defaults removed.
    ///
    /// Parity: `queen_profiles.py::_persona_only`.
    pub fn persona_only(&self) -> Self {
        let mut persona = self.clone();
        persona.default_tool_categories = None;
        persona.default_preset_skills = None;
        persona
    }

    /// Every schema violation, in field order.
    ///
    /// The full `contracts/queen-profile.schema.json` applies to shipped
    /// default files. Materialized persona copies are deliberately lenient:
    /// upstream's `create_queen_profile` writes only `name`, `title` and
    /// (optionally) `core_traits`, and the loader never required the rest.
    pub fn issues(&self, kind: ProfileKind) -> Vec<String> {
        if kind == ProfileKind::Persona {
            return Vec::new();
        }
        let mut issues = Vec::new();
        require_non_empty(&mut issues, "name", &self.name);
        require_non_empty(&mut issues, "title", &self.title);

        match &self.hidden_background {
            None => issues.push("hidden_background: required".to_string()),
            Some(background) => {
                require_present(
                    &mut issues,
                    "hidden_background.past_wound",
                    &background.past_wound,
                );
                require_present(
                    &mut issues,
                    "hidden_background.deep_motive",
                    &background.deep_motive,
                );
                require_present(
                    &mut issues,
                    "hidden_background.behavioral_mapping",
                    &background.behavioral_mapping,
                );
            }
        }

        if self.behavior_triggers.is_empty() {
            issues.push("behavior_triggers: at least one trigger is required".to_string());
        }
        for (index, trigger) in self.behavior_triggers.iter().enumerate() {
            require_present(
                &mut issues,
                &format!("behavior_triggers[{index}].trigger"),
                &trigger.trigger,
            );
            require_present(
                &mut issues,
                &format!("behavior_triggers[{index}].reaction"),
                &trigger.reaction,
            );
        }

        match &self.world_lore {
            None => issues.push("world_lore: required".to_string()),
            Some(lore) => {
                require_present(&mut issues, "world_lore.habitat", &lore.habitat);
                require_present(&mut issues, "world_lore.lexicon", &lore.lexicon);
            }
        }

        if self.examples.is_empty() {
            issues.push("examples: at least one example is required".to_string());
        }
        for (index, example) in self.examples.iter().enumerate() {
            require_present(
                &mut issues,
                &format!("examples[{index}].user"),
                &example.user,
            );
            require_present(
                &mut issues,
                &format!("examples[{index}].internal"),
                &example.internal,
            );
            require_present(
                &mut issues,
                &format!("examples[{index}].response"),
                &example.response,
            );
        }

        match &self.portrait {
            None => issues.push("portrait: required".to_string()),
            Some(portrait) => {
                require_present(&mut issues, "portrait.cut", &portrait.cut);
                require_present(&mut issues, "portrait.face", &portrait.face);
                require_present(&mut issues, "portrait.hair", &portrait.hair);
                require_present(&mut issues, "portrait.skin", &portrait.skin);
            }
        }

        if kind == ProfileKind::Default {
            if self.default_tool_categories.is_none() {
                issues.push("default_tool_categories: required".to_string());
            }
            if self.default_preset_skills.is_none() {
                issues.push("default_preset_skills: required".to_string());
            }
        }
        issues
    }

    /// Validate against the profile schema for `kind`.
    pub fn validate(&self, kind: ProfileKind) -> QueenResult<()> {
        let issues = self.issues(kind);
        if issues.is_empty() {
            Ok(())
        } else {
            Err(QueenError::invalid_profile(issues.join("; ")))
        }
    }

    /// The role-default MCP tool categories, when the profile carries them.
    pub fn default_tools(&self) -> Option<Vec<String>> {
        self.default_tool_categories
            .as_ref()
            .filter(|tools| !tools.is_empty())
            .cloned()
    }

    /// Preset-scope skills that are on by default.
    pub fn default_preset_skills(&self) -> BTreeSet<String> {
        self.default_preset_skills
            .iter()
            .flatten()
            .cloned()
            .collect()
    }
}

fn require_non_empty(issues: &mut Vec<String>, field: &str, value: &str) {
    if value.trim().is_empty() {
        issues.push(format!("{field}: must be a non-empty string"));
    }
}

fn require_present(issues: &mut Vec<String>, field: &str, value: &Option<String>) {
    if value.is_none() {
        issues.push(format!("{field}: required"));
    }
}

/// The behavioral engine behind the persona (never shown to users).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HiddenBackground {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub past_wound: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deep_motive: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub behavioral_mapping: Option<String>,
}

impl HiddenBackground {
    /// Whether every field is absent (upstream's empty-dict falsiness).
    pub fn is_empty(&self) -> bool {
        self.past_wound.is_none() && self.deep_motive.is_none() && self.behavioral_mapping.is_none()
    }
}

/// Optional psychological framing fields.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PsychologicalProfile {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub social_masks: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anti_stereotype: Option<String>,
}

impl PsychologicalProfile {
    pub fn is_empty(&self) -> bool {
        self.social_masks.is_none() && self.anti_stereotype.is_none()
    }
}

/// One interaction trigger and its reaction.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BehaviorTrigger {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trigger: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reaction: Option<String>,
}

/// The queen's habitat and vocabulary.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorldLore {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub habitat: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lexicon: Option<String>,
}

impl WorldLore {
    pub fn is_empty(&self) -> bool {
        self.habitat.is_none() && self.lexicon.is_none()
    }
}

/// One worked example showing the internal-then-external pattern.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QueenExample {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub internal: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response: Option<String>,
}

/// The portrait description used by the avatar renderer.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Portrait {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cut: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub face: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hair: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skin: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub beard: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub brow: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub collar: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub eyes: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub glasses: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mouth: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub neck: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shirt: Option<String>,
}

fn queen_id_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    // INFALLIBLE: constant literal, exercised by `queen_id_regex_matches_upstream`.
    RE.get_or_init(|| Regex::new(r"^[a-z0-9][a-z0-9_-]{0,62}$").expect("constant queen-id regex"))
}

/// Whether an id is a valid on-disk queen id.
///
/// Parity: `queen_profiles.py::_QUEEN_ID_RE` used with Python `re.match`.
/// Python's `$` also matches just before a single trailing newline, so
/// `"abc\n"` is valid upstream while Rust's `$` would reject it; strip exactly
/// one trailing `\n` before matching to keep that behaviour. Two trailing
/// newlines and `\r\n` remain invalid (Python `$` does not match before them).
pub fn is_valid_queen_id(id: &str) -> bool {
    let candidate = id.strip_suffix('\n').unwrap_or(id);
    queen_id_re().is_match(candidate)
}

/// Whether a queen id is one of the shipped defaults.
pub fn is_default_queen(id: &str) -> bool {
    DEFAULT_QUEEN_IDS.contains(&id)
}

fn fnv1a(text: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in text.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// Derive a queen id from a display name (`queen_<asii slug>`).
///
/// Parity: `queen_profiles.py::_slugify_queen_id`. The Python fallback uses
/// `abs(hash(name))`, which is salted per process; this port uses FNV-1a so a
/// CJK-only name still yields the same id across runs (documented deviation).
pub fn slugify_queen_id(name: &str) -> String {
    let mut slug = String::new();
    let mut pending_separator = false;
    for ch in name.to_lowercase().chars() {
        if ch.is_ascii_lowercase() || ch.is_ascii_digit() {
            if pending_separator && !slug.is_empty() {
                slug.push('_');
            }
            pending_separator = false;
            slug.push(ch);
        } else {
            pending_separator = true;
        }
    }
    slug.truncate(40);
    if slug.is_empty() {
        let suffix = fnv1a(&name.to_lowercase()) % 100_000;
        slug = format!("custom_{suffix:05}");
    }
    if slug.starts_with("queen_") {
        slug
    } else {
        format!("queen_{slug}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn full_yaml() -> String {
        r#"
name: 李雷
title: Head of Technology
core_traits: Builds systems that last. "Think Different" grade craft.
skills: Rust, distributed systems
hidden_background:
  past_wound: Shipped a database that lost writes.
  deep_motive: Wants proof over vibes.
  behavioral_mapping: Asks for the invariant first.
psychological_profile:
  social_masks: With founders, blunt.
  anti_stereotype: Not a hype engineer.
behavior_triggers:
  - trigger: A vague requirement
    reaction: Turns it into acceptance criteria.
world_lore:
  habitat: Design reviews and profilers.
  lexicon: Invariant, backpressure.
examples:
  - user: hi
    internal: '<relationship>Returning engineer.</relationship>'
    response: What are we building?
portrait:
  cut: short
  face: angular
  hair: black
  skin: warm
default_tool_categories: [files, terminal]
default_preset_skills: []
"#
        .to_string()
    }

    #[test]
    fn default_profile_validates_and_keeps_unicode() {
        let profile = QueenProfile::from_yaml_str(&full_yaml(), ProfileKind::Default).unwrap();
        assert_eq!(profile.name, "李雷");
        assert_eq!(profile.title, "Head of Technology");
        assert_eq!(
            profile.default_tools(),
            Some(vec!["files".into(), "terminal".into()])
        );
        assert!(profile.default_preset_skills().is_empty());
        assert!(profile.validate(ProfileKind::Default).is_ok());
    }

    #[test]
    fn missing_name_and_title_are_reported() {
        let yaml = full_yaml()
            .replace("name: 李雷", "")
            .replace("title: Head of Technology", "");
        let error = QueenProfile::from_yaml_str(&yaml, ProfileKind::Default).unwrap_err();
        let text = error.to_string();
        assert!(text.contains("name: must be a non-empty string"), "{text}");
        assert!(text.contains("title: must be a non-empty string"), "{text}");
    }

    #[test]
    fn missing_hidden_background_field_is_reported() {
        let yaml = full_yaml().replace("  past_wound: Shipped a database that lost writes.\n", "");
        let error = QueenProfile::from_yaml_str(&yaml, ProfileKind::Default).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("hidden_background.past_wound: required"),
            "{error}"
        );
    }

    #[test]
    fn empty_behavior_triggers_and_examples_are_invalid() {
        let yaml = full_yaml()
            .replace("behavior_triggers:\n  - trigger: A vague requirement\n    reaction: Turns it into acceptance criteria.\n", "behavior_triggers: []\n")
            .replace(
                "examples:\n  - user: hi\n    internal: '<relationship>Returning engineer.</relationship>'\n    response: What are we building?\n",
                "examples: []\n",
            );
        let error = QueenProfile::from_yaml_str(&yaml, ProfileKind::Default).unwrap_err();
        let text = error.to_string();
        assert!(
            text.contains("behavior_triggers: at least one trigger"),
            "{text}"
        );
        assert!(text.contains("examples: at least one example"), "{text}");
    }

    #[test]
    fn portrait_requires_all_four_base_fields() {
        let yaml = full_yaml().replace("  skin: warm\n", "");
        let error = QueenProfile::from_yaml_str(&yaml, ProfileKind::Default).unwrap_err();
        assert!(
            error.to_string().contains("portrait.skin: required"),
            "{error}"
        );
    }

    #[test]
    fn persona_file_may_omit_capability_keys() {
        let mut value: serde_yaml::Value = serde_yaml::from_str(&full_yaml()).unwrap();
        let map = value.as_mapping_mut().unwrap();
        map.remove(serde_yaml::Value::from("default_tool_categories"));
        map.remove(serde_yaml::Value::from("default_preset_skills"));
        let text = serde_yaml::to_string(&value).unwrap();

        assert!(QueenProfile::from_yaml_str(&text, ProfileKind::Persona).is_ok());
        let error = QueenProfile::from_yaml_str(&text, ProfileKind::Default).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("default_tool_categories: required"),
            "{error}"
        );
    }

    #[test]
    fn legacy_persona_alias_maps_to_core_traits() {
        let yaml = full_yaml().replace("core_traits:", "persona:");
        let profile = QueenProfile::from_yaml_str(&yaml, ProfileKind::Default).unwrap();
        assert!(profile.core_traits.starts_with("Builds systems"));
    }

    #[test]
    fn unknown_top_level_field_is_rejected() {
        let yaml = format!("{}\nmystery: 1\n", full_yaml());
        let error = QueenProfile::from_yaml_str(&yaml, ProfileKind::Default).unwrap_err();
        assert!(error.to_string().contains("unknown field"), "{error}");
    }

    #[test]
    fn unknown_portrait_field_is_rejected() {
        let yaml = full_yaml().replace("  skin: warm\n", "  skin: warm\n  hat: beret\n");
        let error = QueenProfile::from_yaml_str(&yaml, ProfileKind::Default).unwrap_err();
        assert!(error.to_string().contains("unknown field"), "{error}");
    }

    #[test]
    fn psychological_profile_may_be_empty_object() {
        let yaml = full_yaml().replace(
            "psychological_profile:\n  social_masks: With founders, blunt.\n  anti_stereotype: Not a hype engineer.\n",
            "psychological_profile: {}\n",
        );
        assert!(QueenProfile::from_yaml_str(&yaml, ProfileKind::Default).is_ok());
    }

    #[test]
    fn persona_only_strips_capabilities_and_round_trips() {
        let profile = QueenProfile::from_yaml_str(&full_yaml(), ProfileKind::Default).unwrap();
        let persona = profile.persona_only();
        assert!(persona.default_tool_categories.is_none());
        assert!(persona.default_preset_skills.is_none());
        let text = persona.to_yaml_string().unwrap();
        assert!(!text.contains("default_tool_categories"));
        assert!(text.contains("李雷"));
        let reparsed = QueenProfile::from_yaml_str(&text, ProfileKind::Persona).unwrap();
        assert_eq!(reparsed.name, profile.name);
    }

    #[test]
    fn queen_id_regex_matches_upstream() {
        assert!(is_valid_queen_id("queen_growth"));
        assert!(is_valid_queen_id("a"));
        assert!(is_valid_queen_id(&format!("a{}", "b".repeat(62))));
        assert!(!is_valid_queen_id(&format!("a{}", "b".repeat(63))));
        assert!(!is_valid_queen_id("Queen_growth"));
        assert!(!is_valid_queen_id("-queen"));
        assert!(!is_valid_queen_id("queen/growth"));
        assert!(!is_valid_queen_id(""));
    }

    #[test]
    fn queen_id_allows_one_trailing_newline_like_python_dollar() {
        // Python `re.match(r"^[a-z0-9][a-z0-9_-]{0,62}$", value)`:
        // `$` matches immediately before a single final newline.
        assert!(is_valid_queen_id("queen_growth\n"));
        assert!(is_valid_queen_id("a\n"));
        assert!(!is_valid_queen_id("queen_growth\n\n"));
        assert!(!is_valid_queen_id("queen_growth\r\n"));
        assert!(!is_valid_queen_id("\nqueen_growth"));
        assert!(!is_valid_queen_id("queen_growth\nx"));
        assert!(!is_valid_queen_id("\n"));
    }

    #[test]
    fn slugify_ascii_and_cjk_are_deterministic() {
        assert_eq!(slugify_queen_id("Head of Growth"), "queen_head_of_growth");
        assert_eq!(slugify_queen_id("queen_growth"), "queen_growth");
        let cjk = slugify_queen_id("李雷");
        assert!(cjk.starts_with("queen_custom_"), "{cjk}");
        assert_eq!(cjk, slugify_queen_id("李雷"));
        assert_eq!(slugify_queen_id("李雷").len(), "queen_custom_00000".len());
    }

    #[test]
    fn default_ids_are_sorted_and_known() {
        let mut sorted = DEFAULT_QUEEN_IDS.to_vec();
        sorted.sort_unstable();
        assert_eq!(sorted, DEFAULT_QUEEN_IDS.to_vec());
        assert!(is_default_queen("queen_sales"));
        assert!(!is_default_queen("queen_custom"));
    }
}
