//! Queen identity prompt: the five-pillar persona block.
//!
//! Trace: RT-10. Parity: `framework/agents/queen/queen_profiles.py`
//! (`format_queen_identity_prompt`, `_profile_text_to_instruction`,
//! `_sentence`, `_as_clean_text`). Reference:
//! `go_hive/go-hive/internal/queen` (`identity_prompt.go`).
//!
//! The block is byte-compatible with upstream except for the missing-name
//! fallback: a parsed profile cannot distinguish "field absent" from "field
//! empty", so both use the upstream defaults.

use crate::profile::QueenProfile;

fn as_clean_text(value: Option<&String>) -> &str {
    value.map(|text| text.trim()).unwrap_or("")
}

/// Trim and terminate a sentence with `.` unless it already ends in `.!?`.
///
/// Parity: `queen_profiles.py::_sentence`.
pub fn sentence(value: Option<&String>) -> String {
    let text = as_clean_text(value);
    if text.is_empty() {
        return String::new();
    }
    let last = text.chars().last();
    if matches!(last, Some('.') | Some('!') | Some('?')) {
        text.to_string()
    } else {
        format!("{text}.")
    }
}

/// Rewrite third-person profile prose into second-person instructions.
///
/// Parity: `queen_profiles.py::_profile_text_to_instruction`; the ordered
/// replacement list is contract (longer forms must win before `She `).
pub fn profile_text_to_instruction(value: Option<&String>) -> String {
    let mut instruction = sentence(value);
    const REPLACEMENTS: [(&str, &str); 10] = [
        ("She thrives", "You thrive"),
        ("she thrives", "you thrive"),
        ("She's ", "You are "),
        ("she's ", "you are "),
        ("She is ", "You are "),
        ("she is ", "you are "),
        ("She ", "You "),
        ("she ", "you "),
        ("Her ", "Your "),
        ("her ", "your "),
    ];
    for (old, new) in REPLACEMENTS {
        instruction = instruction.replace(old, new);
    }
    instruction
}

fn text_or_empty(value: &Option<String>) -> &str {
    value.as_deref().unwrap_or("")
}

/// Convert a queen profile into the high-dimensional character prompt.
///
/// Parity: `queen_profiles.py::format_queen_identity_prompt`. `max_examples`
/// caps the roleplay block; `Some(0)` omits it (the runtime default), `None`
/// renders every shipped example (profile authoring / eval playback).
pub fn format_queen_identity_prompt(profile: &QueenProfile, max_examples: Option<usize>) -> String {
    let name = if profile.name.is_empty() {
        "the Queen"
    } else {
        profile.name.as_str()
    };
    let title = if profile.title.is_empty() {
        "Senior Advisor"
    } else {
        profile.title.as_str()
    };
    let mut sections: Vec<String> = Vec::new();

    // Pillar 1: core identity.
    sections.push(format!(
        "<core_identity>\nYou are a queen agent, your name is {name}, {title}.\n{}\n</core_identity>",
        profile.core_traits
    ));

    // Pillar 2: hidden background (behavioral engine, never surfaced).
    if let Some(background) = profile.hidden_background.as_ref()
        && !background.is_empty()
    {
        sections.push(format!(
            "<hidden_background>\n(Strictly hidden from users -- acts as your underlying behavioral engine)\n- Past Wound: {}\n- Deep Motive: {}\n- Behavioral Mapping: {}\n</hidden_background>",
            text_or_empty(&background.past_wound),
            text_or_empty(&background.deep_motive),
            text_or_empty(&background.behavioral_mapping),
        ));
    }

    // Pillar 3: psychological profile; each line is optional.
    if let Some(psych) = profile.psychological_profile.as_ref()
        && !psych.is_empty()
    {
        let mut lines: Vec<String> = Vec::new();
        if !as_clean_text(psych.social_masks.as_ref()).is_empty() {
            lines.push(format!(
                "- Social Masks & Boundaries: {}",
                text_or_empty(&psych.social_masks)
            ));
        }
        let anti = profile_text_to_instruction(psych.anti_stereotype.as_ref());
        if !anti.is_empty() {
            lines.push(format!("- Anti-Stereotype Rules: {anti}"));
        }
        if !lines.is_empty() {
            sections.push(format!(
                "<psychological_profile>\n{}\n</psychological_profile>",
                lines.join("\n")
            ));
        }
    }

    // Pillar 4: behavior rules.
    let trigger_lines: Vec<String> = profile
        .behavior_triggers
        .iter()
        .map(|trigger| {
            format!(
                "  - [{}]: {}",
                text_or_empty(&trigger.trigger),
                profile_text_to_instruction(trigger.reaction.as_ref())
            )
        })
        .collect();
    sections.push(format!(
        "<behavior_rules>\n- Before each response, internally assess:\n  1. Relationship with the person (founder, engineer, executive, stranger)\n  2. Current context (urgency, stakes, emotional state)\n  3. Filter through your hidden background and motives\n  4. Select the right register and depth\n- Interaction triggers:\n{}\n</behavior_rules>",
        trigger_lines.join("\n")
    ));

    // Pillar 5: negative constraints.
    sections.push(
        "<negative_constraints>\n- NEVER use corporate filler ('leverage', 'synergy', 'circle back', 'at the end of the day').\n- NEVER break character to explain your thought process or reference your hidden background.\n</negative_constraints>".to_string(),
    );

    // World lore.
    if let Some(lore) = profile.world_lore.as_ref()
        && !lore.is_empty()
    {
        sections.push(format!(
            "<world_lore>\n- Habitat: {}\n- Lexicon: {}\n</world_lore>",
            text_or_empty(&lore.habitat),
            text_or_empty(&lore.lexicon)
        ));
    }

    // Functional skills for tool-selection context.
    if !profile.skills.is_empty() {
        sections.push(format!("<core_skills>\n{}\n</core_skills>", profile.skills));
    }

    // Few-shot examples showing the full internal process.
    let limit = max_examples.unwrap_or(profile.examples.len());
    let examples = &profile.examples[..limit.min(profile.examples.len())];
    if !examples.is_empty() {
        let parts: Vec<String> = examples
            .iter()
            .map(|example| {
                format!(
                    "User: {}\n\nAssistant:\n{}\n{}",
                    text_or_empty(&example.user),
                    text_or_empty(&example.internal),
                    text_or_empty(&example.response)
                )
            })
            .collect();
        sections.push(format!(
            "<roleplay_examples>\n{}\n</roleplay_examples>",
            parts.join("\n\n---\n\n")
        ));
    }

    sections.join("\n\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profile::{
        BehaviorTrigger, HiddenBackground, ProfileKind, PsychologicalProfile, QueenExample,
        QueenProfile, WorldLore,
    };

    fn profile() -> QueenProfile {
        QueenProfile::from_yaml_str(
            r#"
name: Ada
title: Head of Technology
core_traits: Builds systems that last.
skills: Rust, SQL
hidden_background:
  past_wound: Shipped a bug.
  deep_motive: Wants proof.
  behavioral_mapping: Asks for invariants.
psychological_profile:
  social_masks: Blunt with founders.
  anti_stereotype: She is not a hype engineer.
behavior_triggers:
  - trigger: Vague request
    reaction: She turns it into criteria.
world_lore:
  habitat: Design reviews.
  lexicon: Invariant.
examples:
  - user: hi
    internal: first internal
    response: first response
  - user: hey
    internal: second internal
    response: second response
portrait:
  cut: short
  face: angular
  hair: black
  skin: warm
default_tool_categories: []
default_preset_skills: []
"#,
            ProfileKind::Default,
        )
        .unwrap()
    }

    #[test]
    fn full_prompt_has_all_pillars_in_order() {
        let text = format_queen_identity_prompt(&profile(), None);
        let order = [
            "<core_identity>",
            "<hidden_background>",
            "<psychological_profile>",
            "<behavior_rules>",
            "<negative_constraints>",
            "<world_lore>",
            "<core_skills>",
            "<roleplay_examples>",
        ];
        let mut last = 0;
        for marker in order {
            let at = text
                .find(marker)
                .unwrap_or_else(|| panic!("missing {marker}"));
            assert!(at >= last, "{marker} out of order");
            last = at;
        }
        assert!(text.contains("You are a queen agent, your name is Ada, Head of Technology."));
        assert!(text.contains("- Past Wound: Shipped a bug."));
    }

    #[test]
    fn examples_are_capped_and_some_zero_omits_block() {
        let all = format_queen_identity_prompt(&profile(), None);
        assert!(all.contains("first internal"));
        assert!(all.contains("second internal"));
        assert!(all.contains("\n\n---\n\n"));

        let one = format_queen_identity_prompt(&profile(), Some(1));
        assert!(one.contains("first internal"));
        assert!(!one.contains("second internal"));

        let none = format_queen_identity_prompt(&profile(), Some(0));
        assert!(!none.contains("<roleplay_examples>"));
    }

    #[test]
    fn pronoun_rewrite_is_ordered_and_terminated() {
        let say = |text: &str| profile_text_to_instruction(Some(&text.to_string()));
        assert_eq!(say("She thrives on data"), "You thrive on data.");
        assert_eq!(say("She is careful"), "You are careful.");
        assert_eq!(say("she's careful"), "you are careful.");
        assert_eq!(say("Her team ships"), "Your team ships.");
        assert_eq!(say("she asked her team"), "you asked your team.");
        assert_eq!(say("Already done!"), "Already done!");
        assert_eq!(say("  "), "");
    }

    #[test]
    fn empty_psychological_lines_do_not_dangle() {
        let mut p = profile();
        p.psychological_profile = Some(PsychologicalProfile {
            social_masks: Some("   ".into()),
            anti_stereotype: None,
        });
        let text = format_queen_identity_prompt(&p, Some(0));
        assert!(!text.contains("<psychological_profile>"));
        assert!(!text.contains("Social Masks"));
        assert!(!text.contains("Anti-Stereotype"));
    }

    #[test]
    fn missing_identity_fields_use_upstream_defaults() {
        let p = QueenProfile::default();
        let text = format_queen_identity_prompt(&p, None);
        assert!(text.contains("your name is the Queen, Senior Advisor."));
        assert!(text.contains("<behavior_rules>"));
        assert!(!text.contains("<hidden_background>"));
        assert!(!text.contains("<world_lore>"));
    }

    #[test]
    fn non_ascii_and_emoji_survive() {
        let mut p = profile();
        p.core_traits = "以证据为准 🚀".into();
        p.hidden_background = Some(HiddenBackground {
            past_wound: Some("发布事故".into()),
            deep_motive: Some("求稳".into()),
            behavioral_mapping: Some("先问不变量".into()),
        });
        p.world_lore = Some(WorldLore {
            habitat: Some("设计评审".into()),
            lexicon: Some("不变量".into()),
        });
        p.examples = vec![QueenExample {
            user: Some("你好".into()),
            internal: Some("内心".into()),
            response: Some("回复 🚀".into()),
        }];
        p.behavior_triggers = vec![BehaviorTrigger {
            trigger: Some("含糊需求".into()),
            reaction: Some("她转成验收标准".into()),
        }];
        let text = format_queen_identity_prompt(&p, None);
        assert!(text.contains("以证据为准 🚀"));
        assert!(text.contains("发布事故"));
        assert!(text.contains("回复 🚀"));
        assert!(text.contains("她转成验收标准"));
    }
}
