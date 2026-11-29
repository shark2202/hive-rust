//! Skill catalog — in-memory index plus system-prompt rendering.
//!
//! Trace: DATA-07. Parity: `framework/skills/catalog.py`.
//!
//! The catalog is the `## Skills (mandatory)` checklist followed by an
//! `<available_skills>` XML body. Descriptions are capped to the first
//! sentence or 300 characters; when the full body exceeds 5000 characters the
//! compact variant drops descriptions so every skill stays visible.

use std::collections::HashMap;

use crate::models::ParsedSkill;
use crate::pyutil::{py_is_space, py_len, py_rstrip, py_strip};

/// Upper bound on the raw XML body before the compact variant is used.
pub const COMPACT_THRESHOLD_CHARS: usize = 5000;
/// Per-skill description cap.
pub const DESCRIPTION_CAP_CHARS: usize = 300;

pub const MANDATORY_HEADER_FULL: &str = "## Skills (mandatory)
Before replying: scan <available_skills> <description> entries.
- If the user message contains <read_skill>NAME</read_skill> tags: these are
  explicit requests. Read EVERY tagged skill's SKILL.md with
  `terminal_exec(\"cat <location>\")` before planning or other tool use — the
  tags override the \"clearly applies\" test and the one-skill limit below.
- Otherwise, if exactly one skill clearly applies: read its SKILL.md at <location> with `terminal_exec(\"cat <location>\")`, then follow it.
- If multiple could apply: choose the most specific one, then read/follow it.
- If none clearly apply: do not read any SKILL.md.
- The read prevails over ask pressure: reading SKILL.md is pre-flight, not
  real work. Do it BEFORE any clarifying question (ask_user) and before any
  task plan — never defer it behind either.
Constraints: never read more than one skill up front unless <read_skill> tags name more; only read after selecting.
- When a skill drives external API writes (Gmail, Calendar, GitHub, etc.),
  assume rate limits: prefer fewer larger writes, avoid tight one-item loops,
  serialize bursts when possible, and respect 429/Retry-After.
- When a selected skill references a relative path, resolve it against the
  skill directory (parent of SKILL.md) and use that absolute path in tool commands.";

pub const MANDATORY_HEADER_COMPACT: &str = "## Skills (mandatory)
Before replying: scan <available_skills> <name> entries.
- If the user message contains <read_skill>NAME</read_skill> tags: these are
  explicit requests. Read EVERY tagged skill's SKILL.md with
  `terminal_exec(\"cat <location>\")` before planning or other tool use — the
  tags override the \"clearly applies\" test and the one-skill limit below.
- Otherwise, if exactly one skill clearly applies: read its SKILL.md at <location> with `terminal_exec(\"cat <location>\")`, then follow it.
- If multiple could apply: choose the most specific one, then read/follow it.
- If none clearly apply: do not read any SKILL.md.
- The read prevails over ask pressure: reading SKILL.md is pre-flight, not
  real work. Do it BEFORE any clarifying question (ask_user) and before any
  task plan — never defer it behind either.
Constraints: never read more than one skill up front unless <read_skill> tags name more; only read after selecting.
- When a skill drives external API writes (Gmail, Calendar, GitHub, etc.),
  assume rate limits: prefer fewer larger writes, avoid tight one-item loops,
  serialize bursts when possible, and respect 429/Retry-After.
- When a selected skill references a relative path, resolve it against the
  skill directory (parent of SKILL.md) and use that absolute path in tool commands.";

/// In-memory catalog of discovered skills.
#[derive(Clone, Debug, Default)]
pub struct SkillCatalog {
    skills: HashMap<String, ParsedSkill>,
    order: Vec<String>,
}

impl SkillCatalog {
    pub fn new(skills: Option<Vec<ParsedSkill>>) -> Self {
        let mut catalog = Self::default();
        if let Some(skills) = skills {
            for skill in skills {
                catalog.add(skill);
            }
        }
        catalog
    }

    /// Add a skill; a duplicate name overwrites the value but keeps its
    /// first-seen position (upstream dict semantics).
    pub fn add(&mut self, skill: ParsedSkill) {
        if !self.skills.contains_key(&skill.name) {
            self.order.push(skill.name.clone());
        }
        self.skills.insert(skill.name.clone(), skill);
    }

    pub fn get(&self, name: &str) -> Option<&ParsedSkill> {
        self.skills.get(name)
    }

    pub fn skill_count(&self) -> usize {
        self.skills.len()
    }

    /// All skill base directories, in first-seen order.
    pub fn allowlisted_dirs(&self) -> Vec<String> {
        self.order
            .iter()
            .filter_map(|name| self.skills.get(name))
            .map(|skill| skill.base_dir.clone())
            .collect()
    }

    /// Render the catalog prompt, optionally filtered by queen phase.
    pub fn to_prompt(&self, phase: Option<&str>) -> String {
        let mut skills: Vec<&ParsedSkill> = self
            .skills
            .values()
            .filter(|skill| match (phase, &skill.visibility) {
                (Some(phase), Some(visibility)) => visibility.iter().any(|item| item == phase),
                _ => true,
            })
            .collect();
        if skills.is_empty() {
            return String::new();
        }
        skills.sort_by(|left, right| left.name.cmp(&right.name));

        let full_xml = render_xml(&skills, false);
        if py_len(&full_xml) <= COMPACT_THRESHOLD_CHARS {
            return format!("{MANDATORY_HEADER_FULL}\n\n{full_xml}");
        }
        format!(
            "{MANDATORY_HEADER_COMPACT}\n\n{}",
            render_xml(&skills, true)
        )
    }
}

/// Return the first sentence or the first 300 characters with an ellipsis.
pub fn cap_description(description: &str) -> String {
    let text = py_strip(description);
    if text.is_empty() {
        return String::new();
    }
    let chars: Vec<char> = text.chars().collect();
    for (index, ch) in chars.iter().enumerate() {
        if matches!(ch, '.' | '!' | '?') {
            let at_end = index + 1 == chars.len();
            let followed_by_space = chars.get(index + 1).is_some_and(|next| py_is_space(*next));
            if at_end || followed_by_space {
                let sentence: String = chars[..=index].iter().collect();
                if py_len(&sentence) <= DESCRIPTION_CAP_CHARS {
                    return sentence;
                }
                break;
            }
        }
    }
    if chars.len() <= DESCRIPTION_CAP_CHARS {
        return text.to_string();
    }
    let prefix: String = chars[..DESCRIPTION_CAP_CHARS - 1].iter().collect();
    format!("{}…", py_rstrip(&prefix))
}

fn render_xml(skills: &[&ParsedSkill], compact: bool) -> String {
    let mut lines = vec!["<available_skills>".to_string()];
    for skill in skills {
        lines.push("  <skill>".to_string());
        lines.push(format!("    <name>{}</name>", xml_escape(&skill.name)));
        if !compact {
            lines.push(format!(
                "    <description>{}</description>",
                xml_escape(&cap_description(&skill.description))
            ));
        }
        lines.push(format!(
            "    <location>{}</location>",
            xml_escape(&skill.location)
        ));
        lines.push("  </skill>".to_string());
    }
    lines.push("</available_skills>".to_string());
    lines.join("\n")
}

fn xml_escape(text: &str) -> String {
    if !text.contains(['&', '<', '>']) {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len() + 8);
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            other => out.push(other),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn skill(name: &str, description: &str, scope: &str) -> ParsedSkill {
        ParsedSkill {
            name: name.to_string(),
            description: description.to_string(),
            location: format!("/tmp/skills/{name}/SKILL.md"),
            base_dir: format!("/tmp/skills/{name}"),
            source_scope: scope.to_string(),
            body: "Instructions here.".to_string(),
            ..ParsedSkill::default()
        }
    }

    // Parity: tests/test_skill_catalog.py::TestSkillCatalog::test_add_and_get
    #[test]
    fn add_and_get() {
        let mut catalog = SkillCatalog::new(None);
        let entry = skill("my-skill", "A test skill.", "project");
        catalog.add(entry);
        assert_eq!(catalog.get("my-skill").unwrap().name, "my-skill");
        assert!(catalog.get("nonexistent").is_none());
        assert_eq!(catalog.skill_count(), 1);
    }

    // Parity: tests/test_skill_catalog.py::TestSkillCatalog::test_init_with_skills_list
    #[test]
    fn init_with_list() {
        let catalog = SkillCatalog::new(Some(vec![
            skill("a", "Skill A", "project"),
            skill("b", "Skill B", "project"),
        ]));
        assert_eq!(catalog.skill_count(), 2);
    }

    // Parity: tests/test_skill_catalog.py::TestSkillCatalog::test_allowlisted_dirs
    #[test]
    fn allowlisted_dirs_follow_insertion_order() {
        let catalog = SkillCatalog::new(Some(vec![
            ParsedSkill {
                base_dir: "/skills/a".to_string(),
                ..skill("a", "A", "project")
            },
            ParsedSkill {
                base_dir: "/skills/b".to_string(),
                ..skill("b", "B", "project")
            },
        ]));
        assert_eq!(catalog.allowlisted_dirs(), ["/skills/a", "/skills/b"]);
    }

    // Parity: tests/test_skill_catalog.py::TestSkillCatalog::test_to_prompt_empty_catalog
    #[test]
    fn empty_prompt() {
        assert_eq!(SkillCatalog::new(None).to_prompt(None), "");
    }

    // Parity: tests/test_skill_catalog.py::TestSkillCatalog::test_to_prompt_framework_only
    #[test]
    fn prompt_contains_name() {
        let catalog =
            SkillCatalog::new(Some(vec![skill("my-skill", "A test skill.", "framework")]));
        let prompt = catalog.to_prompt(None);
        assert!(prompt.contains("<available_skills>"));
        assert!(prompt.contains("<name>my-skill</name>"));
    }

    // Parity: tests/test_skill_catalog.py::TestSkillCatalog::test_to_prompt_xml_generation
    #[test]
    fn prompt_xml_generation() {
        let catalog = SkillCatalog::new(Some(vec![
            ParsedSkill {
                location: "/p/alpha/SKILL.md".to_string(),
                ..skill("alpha", "Alpha skill", "project")
            },
            skill("beta", "Beta skill", "user"),
        ]));
        let prompt = catalog.to_prompt(None);
        for want in [
            "<available_skills>",
            "</available_skills>",
            "<name>alpha</name>",
            "<name>beta</name>",
            "<description>Alpha skill</description>",
            "<location>/p/alpha/SKILL.md</location>",
        ] {
            assert!(prompt.contains(want), "prompt missing {want}:\n{prompt}");
        }
        assert!(!prompt.contains("<base_dir>"));
    }

    // Parity: tests/test_skill_catalog.py::TestSkillCatalog::test_to_prompt_sorted_by_name
    #[test]
    fn prompt_is_sorted_by_name() {
        let catalog = SkillCatalog::new(Some(vec![
            skill("zebra", "Z", "project"),
            skill("alpha", "A", "project"),
        ]));
        let prompt = catalog.to_prompt(None);
        assert!(prompt.find("alpha") < prompt.find("zebra"));
    }

    // Parity: tests/test_skill_catalog.py::TestSkillCatalog::test_to_prompt_xml_escaping
    #[test]
    fn xml_escaping() {
        let catalog = SkillCatalog::new(Some(vec![skill(
            "test",
            "Has <special> & \"chars\"",
            "project",
        )]));
        let prompt = catalog.to_prompt(None);
        assert!(prompt.contains("&lt;special&gt;"));
        assert!(prompt.contains("&amp;"));
    }

    // Parity: tests/test_skill_catalog.py::TestSkillCatalog::test_to_prompt_contains_mandatory_header
    #[test]
    fn mandatory_header() {
        let catalog = SkillCatalog::new(Some(vec![skill("my-skill", "A test skill.", "project")]));
        let prompt = catalog.to_prompt(None);
        for want in [
            "## Skills (mandatory)",
            "Before replying: scan <available_skills>",
            "never read more than one skill up front",
            "terminal_exec",
            "SKILL.md",
        ] {
            assert!(prompt.contains(want), "prompt missing {want}");
        }
    }

    // Parity: tests/test_skill_catalog.py::TestSkillCatalog::test_to_prompt_compact_fallback_drops_descriptions
    #[test]
    fn compact_fallback_drops_descriptions() {
        let skills: Vec<ParsedSkill> = (0..60)
            .map(|index| {
                let name = format!("skill-{index:03}");
                skill(
                    &name,
                    &"A reasonably long description ".repeat(4),
                    "project",
                )
            })
            .collect();
        let prompt = SkillCatalog::new(Some(skills)).to_prompt(None);
        assert!(prompt.contains("scan <available_skills> <name>"));
        for index in 0..60 {
            assert!(prompt.contains(&format!("<name>skill-{index:03}</name>")));
        }
        assert!(!prompt.contains("<description>"));
    }

    // Parity: tests/test_skill_catalog.py::TestSkillCatalog::test_duplicate_add_overwrites
    #[test]
    fn duplicate_add_overwrites() {
        let mut catalog = SkillCatalog::new(None);
        catalog.add(skill("x", "First", "project"));
        catalog.add(skill("x", "Second", "project"));
        assert_eq!(catalog.skill_count(), 1);
        assert_eq!(catalog.get("x").unwrap().description, "Second");
    }

    // Parity-exempt: phase visibility is an untested Python path.
    #[test]
    fn phase_visibility_filters_catalog() {
        let always = skill("always", "All phases", "project");
        let mut build_only = skill("build-only", "Build phase", "project");
        build_only.visibility = Some(vec!["build".to_string()]);
        let catalog = SkillCatalog::new(Some(vec![always, build_only]));

        let build = catalog.to_prompt(Some("build"));
        assert!(build.contains("<name>always</name>"));
        assert!(build.contains("<name>build-only</name>"));
        let plan = catalog.to_prompt(Some("plan"));
        assert!(plan.contains("<name>always</name>"));
        assert!(!plan.contains("<name>build-only</name>"));
    }

    // Parity-exempt: the description-cap helper has no direct Python test.
    #[test]
    fn description_cap() {
        assert_eq!(
            cap_description("Short sentence. Second sentence."),
            "Short sentence."
        );
        let long = "x".repeat(400);
        let capped = cap_description(&long);
        assert_eq!(py_len(&capped), DESCRIPTION_CAP_CHARS);
        assert!(capped.ends_with('…'));
    }

    #[test]
    fn description_cap_avoids_decimal_periods() {
        assert_eq!(
            cap_description("Version 1.5 works well."),
            "Version 1.5 works well."
        );
        assert_eq!(
            cap_description("No punctuation here"),
            "No punctuation here"
        );
        assert_eq!(cap_description(""), "");
    }

    #[test]
    fn description_cap_trims_python_whitespace() {
        let long = format!("{}\u{1c}", "x".repeat(400));
        let capped = cap_description(&long);
        assert_eq!(py_len(&capped), DESCRIPTION_CAP_CHARS);
    }
}
