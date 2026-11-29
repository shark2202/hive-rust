//! Strict SKILL.md validation for contributor tooling (upstream `validator.py`).
//!
//! Trace: DATA-07. Unlike the lenient runtime parser, these checks are hard
//! errors: explicit name, no YAML fixup, name/directory match, non-empty body,
//! executable scripts.

use std::fs;
use std::path::Path;

use serde_yaml::Value as YamlValue;

use crate::parser::MAX_NAME_LENGTH;
use crate::pyutil::{py_len, py_repr_yaml, py_str_yaml, py_strip, yaml_truthy};

/// Result of a strict SKILL.md validation run.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ValidationResult {
    pub passed: bool,
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
}

impl ValidationResult {
    fn fail(error: impl Into<String>) -> Self {
        Self {
            passed: false,
            errors: vec![error.into()],
            warnings: Vec::new(),
        }
    }
}

/// Run all strict checks against a SKILL.md file.
pub fn validate_strict(path: &Path) -> ValidationResult {
    let content = match fs::read_to_string(path) {
        Ok(content) => content,
        Err(error) => {
            return match error.kind() {
                std::io::ErrorKind::NotFound => {
                    ValidationResult::fail(format!("File not found: {}", path.display()))
                }
                std::io::ErrorKind::PermissionDenied => {
                    ValidationResult::fail(format!("Permission denied reading: {}", path.display()))
                }
                _ => ValidationResult::fail(format!("Cannot read file: {error}")),
            };
        }
    };

    if py_strip(&content).is_empty() {
        return ValidationResult::fail("File is empty.");
    }

    let parts: Vec<&str> = content.splitn(3, "---").collect();
    if parts.len() < 3 {
        return ValidationResult::fail(
            "Missing YAML frontmatter — wrap frontmatter with --- delimiters.",
        );
    }
    let raw_yaml = py_strip(parts[1]);
    let body = py_strip(parts[2]);
    if raw_yaml.is_empty() {
        return ValidationResult::fail("Frontmatter delimiters present but YAML block is empty.");
    }

    let frontmatter = match serde_yaml::from_str::<YamlValue>(raw_yaml) {
        Ok(value) => value,
        Err(error) => {
            return ValidationResult {
                passed: false,
                errors: vec![format!(
                    "YAML parse error: {error}. Wrap values containing colons in quotes, e.g. description: \"Use for: research\"."
                )],
                warnings: Vec::new(),
            };
        }
    };
    let YamlValue::Mapping(frontmatter) = frontmatter else {
        return ValidationResult::fail("Frontmatter is not a YAML key-value mapping.");
    };

    let mut errors = Vec::new();
    let mut warnings = Vec::new();

    let get = |key: &str| frontmatter.get(YamlValue::String(key.to_string()));

    match get("description") {
        Some(value) if yaml_truthy(value) && !py_strip(&py_str_yaml(value)).is_empty() => {}
        _ => errors.push(
            "Missing required field: 'description' must be present and non-empty.".to_string(),
        ),
    }

    match get("name") {
        Some(value) if yaml_truthy(value) && !py_strip(&py_str_yaml(value)).is_empty() => {
            let name = py_strip(&py_str_yaml(value)).to_string();
            let parent_dir = path
                .parent()
                .and_then(Path::file_name)
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            if py_len(&name) > MAX_NAME_LENGTH {
                errors.push(format!(
                    "Skill name '{name}' is {} characters — maximum is {MAX_NAME_LENGTH}. Shorten the name.",
                    py_len(&name)
                ));
            }
            if name != parent_dir && !name.ends_with(&format!(".{parent_dir}")) {
                errors.push(format!(
                    "Name '{name}' does not match directory '{parent_dir}'. Rename the directory to '{name}' or set name to '{parent_dir}'."
                ));
            }
        }
        _ => errors.push(
            "Missing required field: 'name' must be present. Add 'name: your-skill-name' to the frontmatter."
                .to_string(),
        ),
    }

    if body.is_empty() {
        errors.push(
            "Skill body (instructions) is empty. Add markdown instructions after the closing --- delimiter."
                .to_string(),
        );
    }

    if !get("license").is_some_and(yaml_truthy) {
        warnings.push(
            "No 'license' field — consider adding a license (e.g. MIT, Apache-2.0).".to_string(),
        );
    }

    #[cfg(unix)]
    {
        let scripts_dir = path.parent().map(|parent| parent.join("scripts"));
        if let Some(scripts_dir) = scripts_dir
            && scripts_dir.is_dir()
            && let Ok(read_dir) = fs::read_dir(&scripts_dir)
        {
            use std::os::unix::fs::PermissionsExt;
            let mut scripts: Vec<_> = read_dir
                .filter_map(Result::ok)
                .map(|entry| entry.path())
                .collect();
            scripts.sort();
            for script_path in scripts {
                let Ok(metadata) = fs::metadata(&script_path) else {
                    continue;
                };
                if metadata.is_dir() {
                    continue;
                }
                if metadata.permissions().mode() & 0o111 == 0 {
                    errors.push(format!(
                        "Script not executable: {}. Run: chmod +x {}",
                        script_path
                            .file_name()
                            .unwrap_or_default()
                            .to_string_lossy(),
                        script_path.display()
                    ));
                }
            }
        }
    }

    if let Some(allowed_tools) =
        get("allowed-tools").filter(|value| !matches!(value, YamlValue::Null))
    {
        match allowed_tools {
            YamlValue::Sequence(items) => {
                for tool in items {
                    let is_text =
                        matches!(tool, YamlValue::String(text) if !py_strip(text).is_empty());
                    if !is_text {
                        warnings.push(format!(
                            "'allowed-tools' entry {} is not a non-empty string.",
                            py_repr_yaml(tool)
                        ));
                    }
                }
            }
            _ => warnings.push("'allowed-tools' should be a list of strings.".to_string()),
        }
    }

    if let Some(compatibility) =
        get("compatibility").filter(|value| !matches!(value, YamlValue::Null))
    {
        match compatibility {
            YamlValue::Sequence(items) => {
                for item in items {
                    if !matches!(item, YamlValue::String(_)) {
                        errors.push(format!(
                            "'compatibility' entry {} is not a string.",
                            py_repr_yaml(item)
                        ));
                    }
                }
            }
            _ => errors.push("'compatibility' must be a list of strings.".to_string()),
        }
    }

    if let Some(metadata) = get("metadata").filter(|value| !matches!(value, YamlValue::Null))
        && !matches!(metadata, YamlValue::Mapping(_))
    {
        errors.push("'metadata' must be a YAML mapping (dict), not a scalar or list.".to_string());
    }

    ValidationResult {
        passed: errors.is_empty(),
        errors,
        warnings,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    const VALID: &str = "---\nname: my-skill\ndescription: A test skill for validation.\nversion: 0.1.0\nlicense: MIT\ncompatibility:\n  - claude-code\n  - hive\nmetadata:\n  tags: []\n---\n\n## Instructions\n\nDo the thing properly.\n";

    fn write(dir_name: &str, content: &str) -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let skill_dir = dir.path().join(dir_name);
        fs::create_dir_all(&skill_dir).unwrap();
        let path = skill_dir.join("SKILL.md");
        fs::write(&path, content).unwrap();
        (dir, path)
    }

    fn has(items: &[String], needle: &str) -> bool {
        items
            .iter()
            .any(|item| item.to_lowercase().contains(&needle.to_lowercase()))
    }

    // Parity: tests/test_skill_validator.py::TestHappyPath::test_valid_skill_passes
    #[test]
    fn valid_skill_passes() {
        let (_dir, path) = write("my-skill", VALID);
        let result = validate_strict(&path);
        assert!(result.passed, "{result:?}");
        assert!(result.errors.is_empty());
    }

    // Parity: tests/test_skill_validator.py::TestHappyPath::test_namespace_prefix_name_allowed
    #[test]
    fn namespace_prefix_allowed() {
        let (_dir, path) = write(
            "my-skill",
            "---\nname: hive.my-skill\ndescription: A namespaced skill.\nlicense: MIT\n---\n\n## Body\n",
        );
        assert!(validate_strict(&path).passed);
    }

    // Parity: tests/test_skill_validator.py::TestHappyPath::test_warning_on_missing_license
    #[test]
    fn missing_license_warns() {
        let (_dir, path) = write(
            "my-skill",
            "---\nname: my-skill\ndescription: No license field.\n---\n\n## Body\n",
        );
        let result = validate_strict(&path);
        assert!(result.passed);
        assert!(has(&result.warnings, "license"));
    }

    // Parity: tests/test_skill_validator.py::TestCheck1FileExists::test_error_on_missing_file
    #[test]
    fn missing_file_errors() {
        let dir = tempfile::tempdir().unwrap();
        let result = validate_strict(&dir.path().join("nonexistent/SKILL.md"));
        assert!(!result.passed);
        assert!(has(&result.errors, "not found"));
    }

    // Parity: tests/test_skill_validator.py::TestCheck2FileNotEmpty::test_error_on_empty_file
    #[test]
    fn empty_file_errors() {
        let (_dir, path) = write("my-skill", "   \n");
        let result = validate_strict(&path);
        assert!(!result.passed);
        assert!(has(&result.errors, "empty"));
    }

    // Parity: tests/test_skill_validator.py::TestCheck3FrontmatterPresent::test_error_on_missing_delimiters
    #[test]
    fn missing_delimiters_errors() {
        let (_dir, path) = write("my-skill", "name: my-skill\ndescription: no delimiters\n");
        let result = validate_strict(&path);
        assert!(!result.passed);
        assert!(has(&result.errors, "frontmatter") || has(&result.errors, "---"));
    }

    // Parity: tests/test_skill_validator.py::TestCheck4YamlNoFixup::test_error_on_yaml_requiring_fixup
    #[test]
    fn yaml_needing_fixup_errors() {
        let (_dir, path) = write(
            "my-skill",
            "---\nname: my-skill\ndescription: Use for: research tasks\n---\n\n## Body\n",
        );
        let result = validate_strict(&path);
        assert!(!result.passed);
        assert!(has(&result.errors, "yaml") || has(&result.errors, "parse"));
    }

    // Parity: tests/test_skill_validator.py::TestCheck4YamlNoFixup::test_quoted_colon_passes
    #[test]
    fn quoted_colon_passes() {
        let (_dir, path) = write(
            "my-skill",
            "---\nname: my-skill\ndescription: \"Use for: research tasks\"\nlicense: MIT\n---\n\n## Body\n",
        );
        assert!(validate_strict(&path).passed);
    }

    // Parity: tests/test_skill_validator.py::TestCheck5Description
    #[test]
    fn missing_or_empty_description_errors() {
        let (_dir, path) = write(
            "my-skill",
            "---\nname: my-skill\nlicense: MIT\n---\n\n## Body\n",
        );
        assert!(!validate_strict(&path).passed);
        let (_dir, path) = write(
            "my-skill",
            "---\nname: my-skill\ndescription: \"\"\nlicense: MIT\n---\n\n## Body\n",
        );
        assert!(!validate_strict(&path).passed);
    }

    // Parity: tests/test_skill_validator.py::TestCheck6NamePresent::test_error_on_missing_name
    #[test]
    fn missing_name_errors() {
        let (_dir, path) = write(
            "my-skill",
            "---\ndescription: A skill without a name.\nlicense: MIT\n---\n\n## Body\n",
        );
        let result = validate_strict(&path);
        assert!(!result.passed);
        assert!(has(&result.errors, "name"));
    }

    // Parity: tests/test_skill_validator.py::TestCheck7NameLength
    #[test]
    fn name_length_boundary() {
        let long = "a".repeat(65);
        let content =
            format!("---\nname: {long}\ndescription: Too long.\nlicense: MIT\n---\n\n## Body\n");
        let (_dir, path) = write(&long, &content);
        let result = validate_strict(&path);
        assert!(!result.passed);
        assert!(has(&result.errors, "64") || has(&result.errors, "characters"));

        let exact = "a".repeat(64);
        let content =
            format!("---\nname: {exact}\ndescription: Exactly 64.\nlicense: MIT\n---\n\n## Body\n");
        let (_dir, path) = write(&exact, &content);
        let result = validate_strict(&path);
        assert!(
            !has(&result.errors, "64") && !has(&result.errors, "characters"),
            "{result:?}"
        );
    }

    // Parity: tests/test_skill_validator.py::TestCheck8NameDirectoryMatch
    #[test]
    fn name_directory_match() {
        let (_dir, path) = write(
            "my-skill",
            "---\nname: other-skill\ndescription: Wrong name.\nlicense: MIT\n---\n\n## Body\n",
        );
        let result = validate_strict(&path);
        assert!(!result.passed);
        assert!(has(&result.errors, "other-skill") || has(&result.errors, "my-skill"));

        let (_dir, path) = write(
            "my-skill",
            "---\nname: my-skill\ndescription: Exact match.\nlicense: MIT\n---\n\n## Body\n",
        );
        assert!(validate_strict(&path).passed);

        let (_dir, path) = write(
            "my-skill",
            "---\nname: org.my-skill\ndescription: Namespaced.\nlicense: MIT\n---\n\n## Body\n",
        );
        let result = validate_strict(&path);
        assert!(
            !result
                .errors
                .iter()
                .any(|error| error.contains("my-skill") && error.contains("org.my-skill")),
            "{:?}",
            result.errors
        );
    }

    // Parity: tests/test_skill_validator.py::TestCheck9BodyNotEmpty::test_error_on_empty_body
    #[test]
    fn empty_body_errors() {
        let (_dir, path) = write(
            "my-skill",
            "---\nname: my-skill\ndescription: No body.\nlicense: MIT\n---\n",
        );
        let result = validate_strict(&path);
        assert!(!result.passed);
        assert!(has(&result.errors, "body") || has(&result.errors, "instructions"));
    }

    // Parity: tests/test_skill_validator.py::TestCheck11Scripts
    #[cfg(unix)]
    #[test]
    fn script_executable_bit() {
        use std::os::unix::fs::PermissionsExt;
        let (_dir, path) = write("my-skill", VALID);
        let scripts_dir = path.parent().unwrap().join("scripts");
        fs::create_dir_all(&scripts_dir).unwrap();
        let script = scripts_dir.join("run.sh");
        fs::write(&script, "#!/bin/sh\necho hi").unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o644)).unwrap();
        let result = validate_strict(&path);
        assert!(!result.passed);
        assert!(has(&result.errors, "executable"));

        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(validate_strict(&path).passed);
    }

    // Parity: tests/test_skill_validator.py::TestCheck12AllowedTools
    #[test]
    fn allowed_tools_warnings() {
        let (_dir, path) = write(
            "my-skill",
            "---\nname: my-skill\ndescription: Skill with bad tools.\nlicense: MIT\nallowed-tools: \"not a list\"\n---\n\n## Body\n",
        );
        let result = validate_strict(&path);
        assert!(has(&result.warnings, "allowed-tools"));

        let (_dir, path) = write(
            "my-skill",
            "---\nname: my-skill\ndescription: Valid tools list.\nlicense: MIT\nallowed-tools:\n  - web_search\n  - file_read\n---\n\n## Body\n",
        );
        assert!(!has(&validate_strict(&path).warnings, "allowed-tools"));
    }

    // Parity: tests/test_skill_validator.py::TestCheck13Compatibility
    #[test]
    fn compatibility_errors() {
        let (_dir, path) = write(
            "my-skill",
            "---\nname: my-skill\ndescription: Bad compat.\nlicense: MIT\ncompatibility: \"claude-code\"\n---\n\n## Body\n",
        );
        let result = validate_strict(&path);
        assert!(!result.passed);
        assert!(has(&result.errors, "compatibility"));

        let (_dir, path) = write(
            "my-skill",
            "---\nname: my-skill\ndescription: Good compat.\nlicense: MIT\ncompatibility:\n  - claude-code\n  - hive\n---\n\n## Body\n",
        );
        assert!(validate_strict(&path).passed);
    }

    // Parity: tests/test_skill_validator.py::TestCheck14Metadata
    #[test]
    fn metadata_errors() {
        let (_dir, path) = write(
            "my-skill",
            "---\nname: my-skill\ndescription: Bad metadata.\nlicense: MIT\nmetadata: \"not a dict\"\n---\n\n## Body\n",
        );
        let result = validate_strict(&path);
        assert!(!result.passed);
        assert!(has(&result.errors, "metadata"));

        let (_dir, path) = write(
            "my-skill",
            "---\nname: my-skill\ndescription: Good metadata.\nlicense: MIT\nmetadata:\n  tags:\n    - research\n---\n\n## Body\n",
        );
        assert!(validate_strict(&path).passed);
    }

    #[test]
    fn non_mapping_frontmatter_errors() {
        let (_dir, path) = write("my-skill", "---\n- a\n- b\n---\n\nBody\n");
        let result = validate_strict(&path);
        assert!(!result.passed);
        assert!(has(&result.errors, "mapping"));
    }

    #[test]
    fn empty_yaml_block_errors() {
        let (_dir, path) = write("my-skill", "---\n---\nBody\n");
        let result = validate_strict(&path);
        assert!(!result.passed);
        assert!(has(&result.errors, "empty"));
    }
}
