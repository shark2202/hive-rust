//! Structured skill errors (upstream `skill_errors.py`, DX-1/DX-2).
//!
//! Trace: DATA-07. The seven codes and the exact `[CODE]\nWhat failed: ...`
//! message layout are observable in CLI errors.

use std::fmt;

use thiserror::Error;

/// Standardized error codes for skill system operations.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SkillErrorCode {
    SkillNotFound,
    SkillParseError,
    SkillActivationFailed,
    SkillMissingDescription,
    SkillYamlFixup,
    SkillNameMismatch,
    SkillCollision,
}

impl SkillErrorCode {
    pub const ALL: [SkillErrorCode; 7] = [
        SkillErrorCode::SkillNotFound,
        SkillErrorCode::SkillParseError,
        SkillErrorCode::SkillActivationFailed,
        SkillErrorCode::SkillMissingDescription,
        SkillErrorCode::SkillYamlFixup,
        SkillErrorCode::SkillNameMismatch,
        SkillErrorCode::SkillCollision,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            SkillErrorCode::SkillNotFound => "SKILL_NOT_FOUND",
            SkillErrorCode::SkillParseError => "SKILL_PARSE_ERROR",
            SkillErrorCode::SkillActivationFailed => "SKILL_ACTIVATION_FAILED",
            SkillErrorCode::SkillMissingDescription => "SKILL_MISSING_DESCRIPTION",
            SkillErrorCode::SkillYamlFixup => "SKILL_YAML_FIXUP",
            SkillErrorCode::SkillNameMismatch => "SKILL_NAME_MISMATCH",
            SkillErrorCode::SkillCollision => "SKILL_COLLISION",
        }
    }
}

impl fmt::Display for SkillErrorCode {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// Structured skill error (upstream `SkillError`).
#[derive(Clone, Debug, Error, PartialEq, Eq)]
#[error("[{code}]\nWhat failed: {what}\nWhy: {why}\nFix: {fix}")]
pub struct SkillError {
    pub code: SkillErrorCode,
    pub what: String,
    pub why: String,
    pub fix: String,
}

impl SkillError {
    pub fn new(
        code: SkillErrorCode,
        what: impl Into<String>,
        why: impl Into<String>,
        fix: impl Into<String>,
    ) -> Self {
        Self {
            code,
            what: what.into(),
            why: why.into(),
            fix: fix.into(),
        }
    }

    /// The DX-2 diagnostic line a host logger emits for this error.
    pub fn log_message(&self) -> String {
        format!(
            "[{}] What failed: {} | Why: {} | Fix: {}",
            self.code, self.what, self.why, self.fix
        )
    }
}

impl From<SkillError> for hive_types::HiveError {
    fn from(error: SkillError) -> Self {
        hive_types::HiveError::message(error.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_codes_defined() {
        let codes: Vec<&str> = SkillErrorCode::ALL
            .iter()
            .map(|code| code.as_str())
            .collect();
        for want in [
            "SKILL_NOT_FOUND",
            "SKILL_PARSE_ERROR",
            "SKILL_ACTIVATION_FAILED",
            "SKILL_MISSING_DESCRIPTION",
            "SKILL_YAML_FIXUP",
            "SKILL_NAME_MISMATCH",
            "SKILL_COLLISION",
        ] {
            assert!(codes.contains(&want), "missing code {want}");
        }
    }

    // Parity: tests/test_skill_errors.py::TestSkillError::test_message_format
    #[test]
    fn message_format_matches_upstream() {
        let error = SkillError::new(
            SkillErrorCode::SkillMissingDescription,
            "Missing description in '/path/SKILL.md'",
            "The description field is absent",
            "Add a description field to the frontmatter",
        );
        assert_eq!(
            error.to_string(),
            "[SKILL_MISSING_DESCRIPTION]\nWhat failed: Missing description in '/path/SKILL.md'\nWhy: The description field is absent\nFix: Add a description field to the frontmatter"
        );
        assert_eq!(
            error.log_message(),
            "[SKILL_MISSING_DESCRIPTION] What failed: Missing description in '/path/SKILL.md' | Why: The description field is absent | Fix: Add a description field to the frontmatter"
        );
    }

    // Parity: tests/test_skill_errors.py::TestSkillError::test_what_why_fix_attributes
    #[test]
    fn attributes_are_public() {
        let error = SkillError::new(
            SkillErrorCode::SkillCollision,
            "Name collision",
            "Two skills share the same name",
            "Rename one skill directory",
        );
        assert_eq!(error.code, SkillErrorCode::SkillCollision);
        assert_eq!(error.what, "Name collision");
        assert_eq!(error.why, "Two skills share the same name");
        assert_eq!(error.fix, "Rename one skill directory");
    }
}
