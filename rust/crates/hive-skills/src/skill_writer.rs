//! Shared skill authoring primitives (upstream `skill_writer.py`).
//!
//! Trace: DATA-07. Validates and materializes a skill folder. All three
//! callers (queen `create_colony`, HTTP create/update routes, runtime learning)
//! share this authority, so the name regex and frontmatter layout live here.
//!
//! R-016: skill names are single path segments and `skill_files` paths must be
//! relative and free of `..`; both are re-checked when writing.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use regex::Regex;
use serde_json::Value;

use crate::pyutil::{json_truthy, py_len, py_rstrip, py_strip};

pub const MAX_NAME_LEN: usize = 64;
pub const MAX_DESC_LEN: usize = 1024;

fn name_regex() -> &'static Regex {
    static REGEX: OnceLock<Regex> = OnceLock::new();
    // INFALLIBLE: this constant regex is valid; the match is checked in tests.
    REGEX.get_or_init(|| Regex::new(r"^[a-z0-9.-]+$").expect("static skill-name regex"))
}

/// Supporting file bundled with a skill (relative path + content).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SkillFile {
    pub rel_path: String,
    pub content: String,
}

/// Validated skill content ready to be written to disk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SkillDraft {
    pub name: String,
    pub description: String,
    pub body: String,
    pub files: Vec<SkillFile>,
}

impl SkillDraft {
    /// Assemble the final SKILL.md text (frontmatter + body).
    pub fn skill_md_text(&self) -> String {
        let body_norm = format!("{}\n", py_rstrip(&self.body));
        format!(
            "---\nname: {}\ndescription: {}\n---\n\n{}",
            self.name, self.description, body_norm
        )
    }
}

/// Validate and normalize a skill name. Returns `(name, error)` upstream.
pub fn validate_skill_name(raw: &str) -> Result<String, String> {
    let name = py_strip(raw);
    if name.is_empty() {
        return Err("skill_name is required".to_string());
    }
    if !name_regex().is_match(name) {
        return Err(format!("skill_name '{name}' must match [a-z0-9-] pattern"));
    }
    if name.starts_with('-') || name.ends_with('-') || name.contains("--") {
        return Err(format!(
            "skill_name '{name}' has leading/trailing/consecutive hyphens"
        ));
    }
    if py_len(name) > MAX_NAME_LEN {
        return Err(format!("skill_name '{name}' exceeds {MAX_NAME_LEN} chars"));
    }
    Ok(name.to_string())
}

/// Validate a one-line skill description.
pub fn validate_description(raw: &str) -> Result<String, String> {
    let description = py_strip(raw);
    if description.is_empty() {
        return Err("skill_description is required".to_string());
    }
    if py_len(description) > MAX_DESC_LEN {
        return Err(format!("skill_description must be 1–{MAX_DESC_LEN} chars"));
    }
    if description.contains('\n') || description.contains('\r') {
        return Err("skill_description must be a single line (no newlines)".to_string());
    }
    Ok(description.to_string())
}

/// Validate the optional `skill_files` array.
///
/// Python treats every falsy value as "no files" before its list check, so an
/// empty string (the shape a model sends for an omitted list) is accepted.
pub fn validate_files(raw: Option<&Value>) -> Result<Vec<SkillFile>, String> {
    let Some(raw) = raw else {
        return Ok(Vec::new());
    };
    if !json_truthy(raw) {
        return Ok(Vec::new());
    }
    let Some(entries) = raw.as_array() else {
        return Err("skill_files must be an array".to_string());
    };
    let mut files = Vec::with_capacity(entries.len());
    for entry in entries {
        let Some(map) = entry.as_object() else {
            return Err(
                "each skill_files entry must be an object with 'path' and 'content'".to_string(),
            );
        };
        let rel_raw = map
            .get("path")
            .and_then(Value::as_str)
            .filter(|path| !py_strip(path).is_empty());
        let Some(rel_raw) = rel_raw else {
            return Err("skill_files entry missing non-empty 'path'".to_string());
        };
        let Some(content) = map.get("content").and_then(Value::as_str) else {
            return Err(format!(
                "skill_files entry '{rel_raw}' missing string 'content'"
            ));
        };
        let mut rel_stripped = py_strip(rel_raw).to_string();
        if let Some(rest) = rel_stripped.strip_prefix("./") {
            rel_stripped = rest.to_string();
        }
        if is_unsafe_relative_path(&rel_stripped) {
            return Err(format!(
                "skill_files path '{rel_raw}' must be relative and inside the skill folder"
            ));
        }
        if normalize_rel_path(&rel_stripped) == "SKILL.md" {
            return Err(
                "skill_files must not contain SKILL.md — pass skill_body instead".to_string(),
            );
        }
        files.push(SkillFile {
            rel_path: rel_stripped,
            content: content.to_string(),
        });
    }
    Ok(files)
}

/// Validate all inputs and return a draft ready for writing.
pub fn build_draft(
    skill_name: &str,
    skill_description: &str,
    skill_body: &str,
    skill_files: Option<&Value>,
) -> Result<SkillDraft, String> {
    let name = validate_skill_name(skill_name)?;
    let description = validate_description(skill_description)?;
    if py_strip(skill_body).is_empty() {
        return Err(
            "skill_body is required — the operational procedure the colony worker needs to run this job unattended"
                .to_string(),
        );
    }
    let files = validate_files(skill_files)?;
    Ok(SkillDraft {
        name,
        description,
        body: skill_body.to_string(),
        files,
    })
}

/// Write the draft under `target_root/{draft.name}/`.
///
/// Returns `(installed_path, error, replaced)`. On failure the target is left
/// as it was before the call (best effort).
pub fn write_skill(
    draft: &SkillDraft,
    target_root: &Path,
    replace_existing: bool,
) -> (Option<PathBuf>, Option<String>, bool) {
    if let Err(error) = fs::create_dir_all(target_root) {
        return (
            None,
            Some(format!("failed to create skills root: {error}")),
            false,
        );
    }

    let target = target_root.join(&draft.name);
    if let Err(error) = validate_skill_name(&draft.name) {
        return (
            None,
            Some(format!(
                "failed to write skill folder {}: {error}",
                target.display()
            )),
            false,
        );
    }
    let mut replaced = false;
    if target.exists() {
        if !replace_existing {
            return (
                None,
                Some(format!("skill '{}' already exists", draft.name)),
                false,
            );
        }
        replaced = true;
        if let Err(error) = fs::remove_dir_all(&target) {
            return (
                None,
                Some(format!(
                    "failed to write skill folder {}: {error}",
                    target.display()
                )),
                replaced,
            );
        }
    }
    if let Err(error) = fs::create_dir_all(&target) {
        return (
            None,
            Some(format!(
                "failed to write skill folder {}: {error}",
                target.display()
            )),
            replaced,
        );
    }
    if let Err(error) = fs::write(target.join("SKILL.md"), draft.skill_md_text()) {
        return (
            None,
            Some(format!(
                "failed to write skill folder {}: {error}",
                target.display()
            )),
            replaced,
        );
    }
    for file in &draft.files {
        if is_unsafe_relative_path(&file.rel_path) {
            return (
                None,
                Some(format!(
                    "failed to write skill folder {}: unsafe skill file path '{}'",
                    target.display(),
                    file.rel_path
                )),
                replaced,
            );
        }
        let full_path = target.join(&file.rel_path);
        if let Some(parent) = full_path.parent()
            && let Err(error) = fs::create_dir_all(parent)
        {
            return (
                None,
                Some(format!(
                    "failed to write skill folder {}: {error}",
                    target.display()
                )),
                replaced,
            );
        }
        if let Err(error) = fs::write(&full_path, &file.content) {
            return (
                None,
                Some(format!(
                    "failed to write skill folder {}: {error}",
                    target.display()
                )),
                replaced,
            );
        }
    }
    (Some(target), None, replaced)
}

/// Remove `target_root/{skill_name}/`; a missing directory is not an error.
pub fn remove_skill(target_root: &Path, skill_name: &str) -> (bool, Option<String>) {
    let name = match validate_skill_name(skill_name) {
        Ok(name) => name,
        Err(error) => return (false, Some(error)),
    };
    let target = target_root.join(name);
    if !target.exists() {
        return (false, None);
    }
    match fs::remove_dir_all(&target) {
        Ok(()) => (true, None),
        Err(error) => (
            false,
            Some(format!(
                "failed to remove skill folder {}: {error}",
                target.display()
            )),
        ),
    }
}

fn is_unsafe_relative_path(path: &str) -> bool {
    if path.starts_with('/') || path.starts_with('\\') {
        return true;
    }
    let bytes = path.as_bytes();
    if bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic() {
        return true;
    }
    path.split(['/', '\\']).any(|part| part == "..")
}

fn normalize_rel_path(path: &str) -> String {
    path.replace('\\', "/")
        .split('/')
        .filter(|part| !part.is_empty() && *part != ".")
        .collect::<Vec<_>>()
        .join("/")
}

#[cfg(test)]
mod tests {
    use super::*;

    // Parity: tests/test_skill_overrides.py::TestAuthoring::test_write_and_remove
    #[test]
    fn write_and_remove() {
        let dir = tempfile::tempdir().unwrap();
        let files = serde_json::json!([{"path": "notes.md", "content": "notes"}]);
        let draft = build_draft(
            "demo",
            "A demo skill",
            "## Steps\n1. Do it.\n",
            Some(&files),
        )
        .unwrap();
        let (installed, error, replaced) = write_skill(&draft, dir.path(), true);
        let installed = installed.unwrap();
        assert!(error.is_none());
        assert!(!replaced);
        assert!(installed.join("SKILL.md").is_file());
        assert_eq!(
            fs::read_to_string(installed.join("notes.md")).unwrap(),
            "notes"
        );

        let (removed, error) = remove_skill(dir.path(), "demo");
        assert!(removed);
        assert!(error.is_none());
        assert!(!installed.exists());
        let (removed, error) = remove_skill(dir.path(), "demo");
        assert!(!removed);
        assert!(error.is_none());
    }

    // Parity: tests/test_skill_overrides.py::TestAuthoring::test_reject_absolute_path
    #[test]
    fn reject_absolute_path() {
        let files = serde_json::json!([{"path": "/etc/passwd", "content": "oops"}]);
        let error = build_draft("demo", "desc", "body", Some(&files)).unwrap_err();
        assert!(error.contains("relative"), "{error}");
    }

    // Parity: tests/test_skill_overrides.py::TestAuthoring::test_reject_traversal
    #[test]
    fn reject_traversal() {
        let files = serde_json::json!([{"path": "../escape.sh", "content": "oops"}]);
        assert!(build_draft("demo", "desc", "body", Some(&files)).is_err());
    }

    // Parity: tests/test_skill_overrides.py::TestAuthoring::test_reject_invalid_name
    #[test]
    fn reject_invalid_name() {
        assert!(build_draft("Demo_Skill", "desc", "body", None).is_err());
    }

    // Parity-exempt: exact per-rule skill-name error strings.
    #[test]
    fn validate_skill_name_messages() {
        let long = "a".repeat(65);
        for (input, want) in [
            ("   ", "skill_name is required"),
            (
                "Demo_Skill",
                "skill_name 'Demo_Skill' must match [a-z0-9-] pattern",
            ),
            (
                "-demo",
                "skill_name '-demo' has leading/trailing/consecutive hyphens",
            ),
            (
                "demo-",
                "skill_name 'demo-' has leading/trailing/consecutive hyphens",
            ),
            (
                "a--b",
                "skill_name 'a--b' has leading/trailing/consecutive hyphens",
            ),
            (
                long.as_str(),
                "skill_name 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa' exceeds 64 chars",
            ),
        ] {
            assert_eq!(
                validate_skill_name(input).unwrap_err(),
                want,
                "input={input}"
            );
        }
        for okay in ["demo", "hive.writing-hive-skills", "a.b-c.d"] {
            assert_eq!(validate_skill_name(okay).unwrap(), okay);
        }
    }

    // Parity-exempt: exact description-validation messages.
    #[test]
    fn validate_description_messages() {
        assert_eq!(
            validate_description("  ").unwrap_err(),
            "skill_description is required"
        );
        assert_eq!(
            validate_description(&"x".repeat(1025)).unwrap_err(),
            "skill_description must be 1–1024 chars"
        );
        assert_eq!(
            validate_description("line one\nline two").unwrap_err(),
            "skill_description must be a single line (no newlines)"
        );
        assert_eq!(
            validate_description("line one\rline two").unwrap_err(),
            "skill_description must be a single line (no newlines)"
        );
        assert_eq!(
            validate_description("  A demo skill  ").unwrap(),
            "A demo skill"
        );
    }

    // Parity-exempt: skill_files validation messages and path rules.
    #[test]
    fn validate_skill_files_rejects() {
        let not_array = serde_json::json!({"path": "a"});
        assert_eq!(
            validate_files(Some(&not_array)).unwrap_err(),
            "skill_files must be an array"
        );
        for (value, want) in [
            (
                serde_json::json!(["notes.md"]),
                "each skill_files entry must be an object with 'path' and 'content'",
            ),
            (
                serde_json::json!([{"content": "x"}]),
                "skill_files entry missing non-empty 'path'",
            ),
            (
                serde_json::json!([{"path": "   ", "content": "x"}]),
                "skill_files entry missing non-empty 'path'",
            ),
            (
                serde_json::json!([{"path": 7, "content": "x"}]),
                "skill_files entry missing non-empty 'path'",
            ),
            (
                serde_json::json!([{"path": "notes.md"}]),
                "skill_files entry 'notes.md' missing string 'content'",
            ),
            (
                serde_json::json!([{"path": "notes.md", "content": 7}]),
                "skill_files entry 'notes.md' missing string 'content'",
            ),
            (
                serde_json::json!([{"path": "/etc/passwd", "content": "x"}]),
                "skill_files path '/etc/passwd' must be relative and inside the skill folder",
            ),
            (
                serde_json::json!([{"path": "C:\\evil.exe", "content": "x"}]),
                "skill_files path 'C:\\evil.exe' must be relative and inside the skill folder",
            ),
            (
                serde_json::json!([{"path": "a/../../b", "content": "x"}]),
                "skill_files path 'a/../../b' must be relative and inside the skill folder",
            ),
            (
                serde_json::json!([{"path": "SKILL.md", "content": "x"}]),
                "skill_files must not contain SKILL.md — pass skill_body instead",
            ),
            (
                serde_json::json!([{"path": "./SKILL.md", "content": "x"}]),
                "skill_files must not contain SKILL.md — pass skill_body instead",
            ),
        ] {
            assert_eq!(
                validate_files(Some(&value)).unwrap_err(),
                want,
                "value={value}"
            );
        }
        assert!(validate_files(None).unwrap().is_empty());
    }

    // Parity-exempt: falsy skill-file values mean "no files".
    #[test]
    fn validate_skill_files_treats_falsy_as_empty() {
        for input in [
            serde_json::json!(""),
            serde_json::json!(0),
            serde_json::json!(false),
            serde_json::json!({}),
        ] {
            assert!(
                validate_files(Some(&input)).unwrap().is_empty(),
                "input={input}"
            );
        }
        for input in [
            serde_json::json!("notes.md"),
            serde_json::json!(7),
            serde_json::json!(true),
            serde_json::json!({"path": "a"}),
        ] {
            assert_eq!(
                validate_files(Some(&input)).unwrap_err(),
                "skill_files must be an array",
                "input={input}"
            );
        }
    }

    // Parity-exempt: stripping a leading ./ from skill_files paths.
    #[test]
    fn strips_dot_slash() {
        let files = serde_json::json!([{"path": " ./notes.md ", "content": "notes"}]);
        let files = validate_files(Some(&files)).unwrap();
        assert_eq!(files[0].rel_path, "notes.md");
    }

    // Parity-exempt: the empty-skill_body guard.
    #[test]
    fn build_draft_requires_body() {
        let error = build_draft("demo", "desc", " \n\t ", None).unwrap_err();
        assert!(error.contains("skill_body is required"), "{error}");
    }

    // Parity-exempt: the rendered SKILL.md text.
    #[test]
    fn skill_md_text_layout() {
        let draft = build_draft(
            "demo",
            "A demo skill",
            "## Steps\n1. Do it.\n\n\n  \n",
            None,
        )
        .unwrap();
        assert_eq!(
            draft.skill_md_text(),
            "---\nname: demo\ndescription: A demo skill\n---\n\n## Steps\n1. Do it.\n"
        );
    }

    // Parity-exempt: the "already exists" refusal without replace.
    #[test]
    fn write_refuses_without_replace() {
        let dir = tempfile::tempdir().unwrap();
        let draft = build_draft("demo", "desc", "body", None).unwrap();
        assert!(write_skill(&draft, dir.path(), false).1.is_none());
        let (_, error, replaced) = write_skill(&draft, dir.path(), false);
        assert_eq!(error.as_deref(), Some("skill 'demo' already exists"));
        assert!(!replaced);
    }

    // Parity-exempt: replacing removes stale auxiliary files.
    #[test]
    fn replace_removes_stale_files() {
        let dir = tempfile::tempdir().unwrap();
        let files = serde_json::json!([{"path": "notes.md", "content": "notes"}]);
        let first = build_draft("demo", "desc", "body", Some(&files)).unwrap();
        let (installed, _, _) = write_skill(&first, dir.path(), true);
        let installed = installed.unwrap();

        let second = build_draft("demo", "desc", "body", None).unwrap();
        let (again, error, replaced) = write_skill(&second, dir.path(), true);
        assert!(error.is_none());
        assert!(replaced);
        assert_eq!(again.unwrap(), installed);
        assert!(!installed.join("notes.md").exists());
    }

    // Parity-exempt: nested parent dirs for auxiliary files.
    #[test]
    fn creates_aux_parent_dirs() {
        let dir = tempfile::tempdir().unwrap();
        let files = serde_json::json!([{"path": "assets/data/info.txt", "content": "payload"}]);
        let draft = build_draft("demo", "desc", "body", Some(&files)).unwrap();
        let (installed, error, _) = write_skill(&draft, dir.path(), true);
        assert!(error.is_none());
        let content = fs::read_to_string(installed.unwrap().join("assets/data/info.txt")).unwrap();
        assert_eq!(content, "payload");
    }

    // Parity-exempt: RemoveSkill's invalid-name guard.
    #[test]
    fn remove_rejects_invalid_name() {
        let dir = tempfile::tempdir().unwrap();
        let (removed, error) = remove_skill(dir.path(), "../escape");
        assert!(!removed);
        assert!(error.is_some());
    }

    #[test]
    fn write_skill_rechecks_name() {
        let dir = tempfile::tempdir().unwrap();
        let draft = SkillDraft {
            name: "../escape".to_string(),
            description: "d".to_string(),
            body: "b".to_string(),
            files: Vec::new(),
        };
        let (installed, error, _) = write_skill(&draft, dir.path(), true);
        assert!(installed.is_none());
        assert!(error.unwrap().contains("must match"));
    }
}
