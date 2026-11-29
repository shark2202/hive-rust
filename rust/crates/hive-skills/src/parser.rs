//! SKILL.md parser — YAML frontmatter plus markdown body.
//!
//! Trace: DATA-07. Parity: `framework/skills/parser.py::parse_skill_md`.
//! Lenient validation: warns on non-critical issues and returns `None` only
//! for unreadable/empty files, missing `---` delimiters, an empty or
//! unparseable YAML block, a non-mapping frontmatter, or a missing
//! `description`.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use regex::Regex;
use serde_json::{Map, Value};
use serde_yaml::Value as YamlValue;

use crate::models::ParsedSkill;
use crate::pyutil::{py_len, py_str_yaml, py_strip, yaml_truthy};

/// Maximum name length before the upstream parser warns (warn-only).
pub const MAX_NAME_LENGTH: usize = 64;

fn fixup_regex() -> &'static Regex {
    static REGEX: OnceLock<Regex> = OnceLock::new();
    // INFALLIBLE: this constant regex is valid; the match is checked in tests.
    REGEX.get_or_init(|| Regex::new(r"^(\s*\w[\w-]*:\s*)(.+)$").expect("static skill regex"))
}

/// Best-effort fix for unquoted values that contain a colon.
///
/// Parity: `parser.py::_try_fix_yaml`.
pub fn try_fix_yaml(raw: &str) -> String {
    let mut fixed = Vec::new();
    for line in raw.split('\n') {
        let Some(captures) = fixup_regex().captures(line) else {
            fixed.push(line.to_string());
            continue;
        };
        let key_part = captures
            .get(1)
            .map(|part| part.as_str())
            .unwrap_or_default();
        let mut value_part = captures
            .get(2)
            .map(|part| part.as_str())
            .unwrap_or_default()
            .to_string();
        if value_part.contains(':') && !value_part.starts_with('"') && !value_part.starts_with('\'')
        {
            value_part = format!("\"{value_part}\"");
        }
        fixed.push(format!("{key_part}{value_part}"));
    }
    fixed.join("\n")
}

/// Parse a SKILL.md file into a [`ParsedSkill`], or `None` when invalid.
///
/// Parity: `parser.py::parse_skill_md(path, source_scope)`.
pub fn parse_skill_md(path: &Path, source_scope: &str) -> Option<ParsedSkill> {
    let content = fs::read_to_string(path).ok()?;
    if py_strip(&content).is_empty() {
        return None;
    }

    // Python `content.split("---", 2)`: the first two literal fences split the
    // document into pre-frontmatter, frontmatter and body.
    let parts: Vec<&str> = content.splitn(3, "---").collect();
    if parts.len() < 3 {
        return None;
    }
    let raw_yaml = py_strip(parts[1]);
    let body = py_strip(parts[2]);
    if raw_yaml.is_empty() {
        return None;
    }

    let frontmatter = match serde_yaml::from_str::<YamlValue>(raw_yaml) {
        Ok(value) => Some(value),
        Err(_) => serde_yaml::from_str::<YamlValue>(&try_fix_yaml(raw_yaml)).ok(),
    }?;

    let YamlValue::Mapping(frontmatter) = frontmatter else {
        return None;
    };

    let description_value = mapping_get(&frontmatter, "description");
    let description_text = description_value.map(py_str_yaml).unwrap_or_default();
    if description_value.is_none_or(|value| !yaml_truthy(value))
        || py_strip(&description_text).is_empty()
    {
        return None;
    }

    let parent_dir_name = path
        .parent()
        .and_then(Path::file_name)
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();

    let name = match mapping_get(&frontmatter, "name") {
        Some(value) if yaml_truthy(value) => {
            let text = py_str_yaml(value);
            if py_strip(&text).is_empty() {
                parent_dir_name.clone()
            } else {
                py_strip(&text).to_string()
            }
        }
        _ => parent_dir_name.clone(),
    };
    // Upstream warns when the name is longer than 64 chars or does not match
    // the directory; neither warning rejects the skill.
    let _ = py_len(&name) > MAX_NAME_LENGTH;

    let compatibility = coerce_string_list(mapping_get(&frontmatter, "compatibility"));
    let allowed_tools = coerce_string_list(mapping_get(&frontmatter, "allowed-tools"));
    let metadata = mapping_get(&frontmatter, "metadata").and_then(|value| match value {
        YamlValue::Mapping(map) => Some(yaml_mapping_to_json(map)),
        _ => None,
    });
    let visibility = mapping_get(&frontmatter, "metadata")
        .and_then(|value| match value {
            YamlValue::Mapping(map) => mapping_get(map, "visibility"),
            _ => None,
        })
        .and_then(coerce_visibility);

    Some(ParsedSkill {
        name,
        description: py_strip(&description_text).to_string(),
        location: resolve_path(path).to_string_lossy().into_owned(),
        base_dir: path
            .parent()
            .map(|parent| resolve_path(parent).to_string_lossy().into_owned())
            .unwrap_or_default(),
        source_scope: source_scope.to_string(),
        body: body.to_string(),
        license: mapping_get(&frontmatter, "license")
            .filter(|value| !matches!(value, YamlValue::Null))
            .map(py_str_yaml),
        compatibility,
        metadata,
        allowed_tools,
        visibility,
    })
}

fn mapping_get<'a>(map: &'a serde_yaml::Mapping, key: &str) -> Option<&'a YamlValue> {
    map.get(YamlValue::String(key.to_string()))
}

fn coerce_string_list(value: Option<&YamlValue>) -> Option<Vec<String>> {
    match value? {
        YamlValue::String(text) => Some(vec![text.clone()]),
        YamlValue::Sequence(items) => Some(items.iter().map(py_str_yaml).collect()),
        _ => None,
    }
}

fn coerce_visibility(value: &YamlValue) -> Option<Vec<String>> {
    let raw = match value {
        YamlValue::String(text) => vec![text.clone()],
        YamlValue::Sequence(items) => items.iter().map(py_str_yaml).collect(),
        _ => return None,
    };
    let cleaned: Vec<String> = raw
        .into_iter()
        .map(|item| py_strip(&item).to_string())
        .filter(|item| !item.is_empty())
        .collect();
    if cleaned.is_empty() {
        None
    } else {
        Some(cleaned)
    }
}

/// Convert a YAML mapping to the JSON map shape `metadata` carries.
pub(crate) fn yaml_mapping_to_json(map: &serde_yaml::Mapping) -> Map<String, Value> {
    let mut out = Map::new();
    for (key, value) in map {
        let key = match key {
            YamlValue::String(text) => text.clone(),
            other => py_str_yaml(other),
        };
        out.insert(key, yaml_to_json(value));
    }
    out
}

fn yaml_to_json(value: &YamlValue) -> Value {
    match value {
        YamlValue::Null => Value::Null,
        YamlValue::Bool(flag) => Value::Bool(*flag),
        YamlValue::Number(number) => {
            if let Some(int) = number.as_i64() {
                Value::from(int)
            } else if let Some(uint) = number.as_u64() {
                Value::from(uint)
            } else {
                number
                    .as_f64()
                    .and_then(serde_json::Number::from_f64)
                    .map(Value::Number)
                    .unwrap_or(Value::Null)
            }
        }
        YamlValue::String(text) => Value::String(text.clone()),
        YamlValue::Sequence(items) => Value::Array(items.iter().map(yaml_to_json).collect()),
        YamlValue::Mapping(map) => Value::Object(yaml_mapping_to_json(map)),
        YamlValue::Tagged(tagged) => yaml_to_json(&tagged.value),
    }
}

/// Python `Path.resolve()`: canonicalize when possible, else make absolute.
fn resolve_path(path: &Path) -> PathBuf {
    let resolved = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    if resolved.is_absolute() {
        resolved
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(&resolved))
            .unwrap_or(resolved)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_skill(root: &Path, dir_name: &str, content: &str) -> PathBuf {
        let skill_dir = root.join(dir_name);
        fs::create_dir_all(&skill_dir).unwrap();
        let path = skill_dir.join("SKILL.md");
        fs::write(&path, content).unwrap();
        path
    }

    fn temp_root() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    // Parity: tests/test_skill_parser.py::TestParseSkillMd::test_happy_path
    #[test]
    fn happy_path() {
        let dir = temp_root();
        let content = "---\nname: my-skill\ndescription: A test skill for unit testing.\nlicense: MIT\n---\n\n## Instructions\n\nDo the thing.\n";
        let parsed =
            parse_skill_md(&write_skill(dir.path(), "my-skill", content), "project").unwrap();
        assert_eq!(parsed.name, "my-skill");
        assert_eq!(parsed.description, "A test skill for unit testing.");
        assert_eq!(parsed.license.as_deref(), Some("MIT"));
        assert_eq!(parsed.source_scope, "project");
        assert!(parsed.body.contains("Do the thing."));
    }

    // Parity: tests/test_skill_parser.py::TestParseSkillMd::test_missing_description_returns_none
    #[test]
    fn missing_description_returns_none() {
        let dir = temp_root();
        let content = "---\nname: no-desc\n---\n\nBody here.\n";
        assert!(parse_skill_md(&write_skill(dir.path(), "no-desc", content), "project").is_none());
    }

    // Parity: tests/test_skill_parser.py::TestParseSkillMd::test_missing_name_uses_directory
    #[test]
    fn missing_name_falls_back_to_directory() {
        let dir = temp_root();
        let content = "---\ndescription: Skill without a name field.\n---\n\nBody.\n";
        let parsed =
            parse_skill_md(&write_skill(dir.path(), "fallback-dir", content), "project").unwrap();
        assert_eq!(parsed.name, "fallback-dir");
    }

    // Parity: tests/test_skill_parser.py::TestParseSkillMd::test_empty_file_returns_none
    #[test]
    fn empty_file_returns_none() {
        let dir = temp_root();
        assert!(parse_skill_md(&write_skill(dir.path(), "empty", ""), "project").is_none());
        assert!(parse_skill_md(&write_skill(dir.path(), "blank", " \n\t\n"), "project").is_none());
    }

    // Parity: tests/test_skill_parser.py::TestParseSkillMd::test_no_frontmatter_delimiters_returns_none
    #[test]
    fn missing_delimiters_returns_none() {
        let dir = temp_root();
        assert!(
            parse_skill_md(
                &write_skill(
                    dir.path(),
                    "no-yaml",
                    "Just plain text without YAML frontmatter."
                ),
                "project"
            )
            .is_none()
        );
    }

    #[test]
    fn empty_yaml_block_returns_none() {
        let dir = temp_root();
        assert!(
            parse_skill_md(
                &write_skill(dir.path(), "empty-yaml", "---\n---\nBody.\n"),
                "project"
            )
            .is_none()
        );
    }

    // Parity: tests/test_skill_parser.py::TestParseSkillMd::test_unparseable_yaml_returns_none
    #[test]
    fn unparseable_yaml_returns_none() {
        let dir = temp_root();
        let content = "---\nname: [invalid yaml\n  - broken: {{\n---\n\nBody.\n";
        assert!(parse_skill_md(&write_skill(dir.path(), "bad-yaml", content), "project").is_none());
    }

    #[test]
    fn non_mapping_frontmatter_returns_none() {
        let dir = temp_root();
        for (name, content) in [
            ("scalar", "---\njust a string\n---\n\nBody.\n"),
            ("list", "---\n- a\n- b\n---\n\nBody.\n"),
        ] {
            assert!(
                parse_skill_md(&write_skill(dir.path(), name, content), "project").is_none(),
                "{name}"
            );
        }
    }

    // Parity: tests/test_skill_parser.py::TestParseSkillMd::test_unquoted_colon_fixup
    #[test]
    fn unquoted_colon_values_are_fixed_up() {
        let dir = temp_root();
        let content = "---\nname: colon-test\ndescription: Use for: research tasks\n---\n\nBody.\n";
        let parsed =
            parse_skill_md(&write_skill(dir.path(), "colon-test", content), "project").unwrap();
        assert!(
            parsed.description.contains("research tasks"),
            "{}",
            parsed.description
        );
    }

    #[test]
    fn quoted_colon_value_parses_without_fixup() {
        let dir = temp_root();
        let content = "---\nname: quoted\ndescription: \"Use for: research tasks\"\n---\n\nBody.\n";
        let parsed =
            parse_skill_md(&write_skill(dir.path(), "quoted", content), "project").unwrap();
        assert_eq!(parsed.description, "Use for: research tasks");
    }

    // Parity: tests/test_skill_parser.py::TestParseSkillMd::test_long_name_warns_but_loads
    #[test]
    fn long_and_mismatched_names_still_load() {
        let dir = temp_root();
        let long_name = "a".repeat(100);
        let content = format!("---\nname: {long_name}\ndescription: Long name.\n---\n\nBody.\n");
        let parsed =
            parse_skill_md(&write_skill(dir.path(), "long-name", &content), "project").unwrap();
        assert_eq!(parsed.name, long_name);

        let content = "---\nname: different-name\ndescription: Mismatch.\n---\n\nBody.\n";
        let parsed =
            parse_skill_md(&write_skill(dir.path(), "actual-dir", content), "project").unwrap();
        assert_eq!(parsed.name, "different-name");
    }

    // Parity: tests/test_skill_parser.py::TestParseSkillMd::test_optional_fields
    #[test]
    fn optional_fields() {
        let dir = temp_root();
        let content = "---\nname: full-skill\ndescription: Skill with all optional fields.\nlicense: Apache-2.0\ncompatibility:\n  - claude-code\n  - cursor\nmetadata:\n  author: tester\n  version: \"1.0\"\nallowed-tools:\n  - web_search\n  - read_file\n---\n\nInstructions here.\n";
        let parsed =
            parse_skill_md(&write_skill(dir.path(), "full-skill", content), "project").unwrap();
        assert_eq!(parsed.license.as_deref(), Some("Apache-2.0"));
        assert_eq!(
            parsed.compatibility.as_deref(),
            Some(&["claude-code".to_string(), "cursor".to_string()][..])
        );
        let metadata = parsed.metadata.as_ref().unwrap();
        assert_eq!(metadata["author"], "tester");
        assert_eq!(metadata["version"], "1.0");
        assert_eq!(
            parsed.allowed_tools.as_deref(),
            Some(&["web_search".to_string(), "read_file".to_string()][..])
        );
    }

    #[test]
    fn scalar_compatibility_and_allowed_tools_become_lists() {
        let dir = temp_root();
        let content = "---\nname: scalar-list\ndescription: Scalars.\ncompatibility: claude-code\nallowed-tools: terminal_exec\n---\n\nBody.\n";
        let parsed =
            parse_skill_md(&write_skill(dir.path(), "scalar-list", content), "project").unwrap();
        assert_eq!(parsed.compatibility, Some(vec!["claude-code".to_string()]));
        assert_eq!(
            parsed.allowed_tools,
            Some(vec!["terminal_exec".to_string()])
        );
    }

    // Parity: tests/test_skill_parser.py::TestParseSkillMd::test_body_extraction
    #[test]
    fn body_extraction() {
        let dir = temp_root();
        let content = "---\nname: body-test\ndescription: Test body extraction.\n---\n\n## Step 1\n\nDo this first.\n\n## Step 2\n\nThen do this.\n";
        let parsed =
            parse_skill_md(&write_skill(dir.path(), "body-test", content), "project").unwrap();
        for want in ["## Step 1", "## Step 2", "Do this first."] {
            assert!(parsed.body.contains(want), "body missing {want}");
        }
    }

    // Parity: tests/test_skill_parser.py::TestParseSkillMd::test_location_is_absolute
    #[test]
    fn location_and_base_dir_are_absolute() {
        let dir = temp_root();
        let content = "---\nname: abs-path\ndescription: Check absolute path.\n---\n\nBody.\n";
        let parsed =
            parse_skill_md(&write_skill(dir.path(), "abs-path", content), "project").unwrap();
        assert!(Path::new(&parsed.location).is_absolute());
        assert!(Path::new(&parsed.base_dir).is_absolute());
    }

    // Parity: tests/test_skill_parser.py::TestParseSkillMd::test_nonexistent_file_returns_none
    #[test]
    fn nonexistent_file_returns_none() {
        let dir = temp_root();
        assert!(parse_skill_md(&dir.path().join("missing/SKILL.md"), "project").is_none());
    }

    // Parity-exempt: test_skill_parser.py never parses metadata.visibility.
    #[test]
    fn visibility_lives_under_metadata() {
        let dir = temp_root();
        let content = "---\nname: vis\ndescription: visibility test\nmetadata:\n  visibility:\n    - planning\n    - building\n---\n\nBody.\n";
        let parsed = parse_skill_md(&write_skill(dir.path(), "vis", content), "framework").unwrap();
        assert_eq!(
            parsed.visibility.as_deref(),
            Some(&["planning".to_string(), "building".to_string()][..])
        );
    }

    #[test]
    fn visibility_scalar_and_empty_list() {
        let dir = temp_root();
        let content = "---\nname: vis-scalar\ndescription: d\nmetadata:\n  visibility: building\n---\n\nBody.\n";
        let parsed =
            parse_skill_md(&write_skill(dir.path(), "vis-scalar", content), "framework").unwrap();
        assert_eq!(parsed.visibility, Some(vec!["building".to_string()]));

        let content = "---\nname: vis-empty\ndescription: d\nmetadata:\n  visibility:\n    - \"  \"\n---\n\nBody.\n";
        let parsed =
            parse_skill_md(&write_skill(dir.path(), "vis-empty", content), "framework").unwrap();
        assert_eq!(parsed.visibility, None);
    }

    // Upstream tests do not cover BOM/CRLF; Python's split-then-strip handles
    // both, so the port pins the same behaviour.
    // Parity-exempt: BOM before the opening fence must not break parsing.
    #[test]
    fn bom_before_frontmatter_is_tolerated() {
        let dir = temp_root();
        let content = "\u{feff}---\nname: bom-skill\ndescription: BOM file.\n---\n\nBody.\n";
        let parsed =
            parse_skill_md(&write_skill(dir.path(), "bom-skill", content), "project").unwrap();
        assert_eq!(parsed.name, "bom-skill");
    }

    // Parity-exempt: CRLF line endings must parse and trim cleanly.
    #[test]
    fn crlf_line_endings() {
        let dir = temp_root();
        let content =
            "---\r\nname: crlf-skill\r\ndescription: CRLF file.\r\n---\r\n\r\nBody line.\r\n";
        let parsed =
            parse_skill_md(&write_skill(dir.path(), "crlf-skill", content), "project").unwrap();
        assert_eq!(parsed.name, "crlf-skill");
        assert_eq!(parsed.body, "Body line.");
    }

    // Parity-exempt (R-013): non-ASCII directory names must parse and fall back.
    #[test]
    fn non_ascii_directory_name() {
        let dir = temp_root();
        let content = "---\ndescription: Non-ASCII directory.\n---\n\nBody.\n";
        let parsed = parse_skill_md(&write_skill(dir.path(), "技能-ü", content), "user").unwrap();
        assert_eq!(parsed.name, "技能-ü");
        assert_eq!(parsed.source_scope, "user");
    }

    #[test]
    fn empty_and_falsy_descriptions_are_missing() {
        let dir = temp_root();
        for (name, content) in [
            ("empty", "---\nname: a\ndescription: \"\"\n---\nBody.\n"),
            ("space", "---\nname: a\ndescription: \"   \"\n---\nBody.\n"),
            ("zero", "---\nname: a\ndescription: 0\n---\nBody.\n"),
            ("false", "---\nname: a\ndescription: false\n---\nBody.\n"),
            ("list", "---\nname: a\ndescription: []\n---\nBody.\n"),
        ] {
            assert!(
                parse_skill_md(&write_skill(dir.path(), name, content), "project").is_none(),
                "{name}"
            );
        }
    }

    #[test]
    fn fixup_wraps_only_unquoted_colon_values() {
        let fixed = try_fix_yaml(
            "name: x\ndescription: Use for: research\nlicense: 'a: b'\n  - list: item",
        );
        assert_eq!(
            fixed,
            "name: x\ndescription: \"Use for: research\"\nlicense: 'a: b'\n  - list: item"
        );
    }
}
