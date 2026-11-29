//! Skill data models (upstream `models.py` and `ParsedSkill`).
//!
//! Trace: DATA-07. `ParsedSkill.source_scope` stays a string upstream (extra
//! UI scopes carry arbitrary labels), so it stays a string here too.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// Where a skill was discovered (upstream `SkillScope`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkillScope {
    Project,
    User,
    Framework,
}

impl SkillScope {
    pub fn as_str(self) -> &'static str {
        match self {
            SkillScope::Project => "project",
            SkillScope::User => "user",
            SkillScope::Framework => "framework",
        }
    }
}

/// Trust state of a skill entry (upstream `TrustStatus`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrustStatus {
    #[default]
    Trusted,
    PendingConsent,
    Denied,
}

impl TrustStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            TrustStatus::Trusted => "trusted",
            TrustStatus::PendingConsent => "pending_consent",
            TrustStatus::Denied => "denied",
        }
    }
}

/// In-memory representation of a parsed SKILL.md file.
///
/// Parity: `framework/skills/parser.py::ParsedSkill`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ParsedSkill {
    pub name: String,
    pub description: String,
    /// Absolute path to SKILL.md (symlinks resolved upstream).
    pub location: String,
    /// Parent directory of SKILL.md.
    pub base_dir: String,
    /// `"project"`, `"user"`, `"framework"`, `"preset"`, `"queen_ui"`,
    /// `"colony_ui"`, or a caller-provided extra-scope label.
    pub source_scope: String,
    /// Markdown body after the closing `---`.
    pub body: String,
    pub license: Option<String>,
    pub compatibility: Option<Vec<String>>,
    pub metadata: Option<Map<String, Value>>,
    #[serde(rename = "allowed-tools")]
    pub allowed_tools: Option<Vec<String>>,
    /// Queen phases in which the skill appears. `None` means all phases.
    pub visibility: Option<Vec<String>>,
}

/// In-memory record for a discovered skill (upstream `SkillEntry`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SkillEntry {
    pub name: String,
    pub description: String,
    pub location: String,
    pub base_dir: String,
    pub source_scope: SkillScope,
    pub trust_status: TrustStatus,
    pub license: Option<String>,
    pub compatibility: Vec<String>,
    pub allowed_tools: Vec<String>,
    pub metadata: Map<String, Value>,
}

impl Default for SkillEntry {
    fn default() -> Self {
        Self {
            name: String::new(),
            description: String::new(),
            location: String::new(),
            base_dir: String::new(),
            source_scope: SkillScope::Project,
            trust_status: TrustStatus::Trusted,
            license: None,
            compatibility: Vec::new(),
            allowed_tools: Vec::new(),
            metadata: Map::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scope_and_trust_strings_match_upstream_enums() {
        assert_eq!(SkillScope::Project.as_str(), "project");
        assert_eq!(SkillScope::User.as_str(), "user");
        assert_eq!(SkillScope::Framework.as_str(), "framework");
        assert_eq!(TrustStatus::Trusted.as_str(), "trusted");
        assert_eq!(TrustStatus::PendingConsent.as_str(), "pending_consent");
        assert_eq!(TrustStatus::Denied.as_str(), "denied");
    }
}
