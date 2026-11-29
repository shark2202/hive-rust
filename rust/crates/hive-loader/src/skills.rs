//! Skill discovery and hot-reload wiring.
//!
//! Trace: RT-23 consuming DATA-07 (`hive-skills`). Parity:
//! `framework/loader/agent_loader.py::AgentLoader._setup`'s `SkillRegistryStage`
//! inputs (project root = agent dir, `colony_ui` extra scope at
//! `<agent>/skills` with priority 3) and `framework/skills/manager.py`.
//!
//! Two layers are exposed:
//! * [`SkillLoadout`] — a pure discovery snapshot with a diffing `reload`, for
//!   callers that only need the parsed skills and a change report.
//! * [`SkillRuntime`] — the shared [`SkillsManager`] (trust gating, overrides,
//!   catalog/protocol prompts, watched paths) plus reload and watcher wiring.

use std::collections::BTreeMap;
use std::path::PathBuf;

#[cfg(test)]
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use hive_skills::discovery::ExtraScope;
use hive_skills::{
    DiscoveryConfig, ParsedSkill, SkillCatalog, SkillDiscovery, SkillsConfig, SkillsManager,
    SkillsManagerConfig, WatchTargets, Watcher,
};
use serde::Serialize;

use crate::error::{LoaderError, LoaderResult};

/// Change report returned by [`SkillLoadout::reload`].
///
/// Parity: the hot-reload summary `live_reload.reload_*_report` exposes; names
/// are sorted (R-012).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct SkillReloadReport {
    pub added: Vec<String>,
    pub removed: Vec<String>,
    pub changed: Vec<String>,
    pub total: usize,
}

impl SkillReloadReport {
    /// Whether discovery observed no additions/removals/edits.
    pub fn is_empty(&self) -> bool {
        self.added.is_empty() && self.removed.is_empty() && self.changed.is_empty()
    }
}

fn scan(config: &DiscoveryConfig) -> (Vec<ParsedSkill>, Vec<String>) {
    let mut discovery = SkillDiscovery::new(config.clone());
    let skills = discovery.discover();
    (skills, discovery.scanned_directories())
}

fn diff_skills(previous: &[ParsedSkill], next: &[ParsedSkill]) -> SkillReloadReport {
    let previous_by: BTreeMap<&str, &ParsedSkill> = previous
        .iter()
        .map(|skill| (skill.name.as_str(), skill))
        .collect();
    let next_by: BTreeMap<&str, &ParsedSkill> = next
        .iter()
        .map(|skill| (skill.name.as_str(), skill))
        .collect();

    let mut added: Vec<String> = next_by
        .keys()
        .filter(|name| !previous_by.contains_key(*name))
        .map(|name| (*name).to_string())
        .collect();
    let mut removed: Vec<String> = previous_by
        .keys()
        .filter(|name| !next_by.contains_key(*name))
        .map(|name| (*name).to_string())
        .collect();
    let mut changed: Vec<String> = next_by
        .iter()
        .filter(|(name, skill)| {
            previous_by.get(*name).is_some_and(|old| {
                old.location != skill.location
                    || old.description != skill.description
                    || old.body != skill.body
            })
        })
        .map(|(name, _)| (*name).to_string())
        .collect();
    added.sort();
    removed.sort();
    changed.sort();

    SkillReloadReport {
        added,
        removed,
        changed,
        total: next.len(),
    }
}

/// A discovery snapshot that can be re-scanned to report hot-reload changes.
#[derive(Clone, Debug)]
pub struct SkillLoadout {
    config: DiscoveryConfig,
    scanned_directories: Vec<String>,
    pub skills: Vec<ParsedSkill>,
}

impl SkillLoadout {
    /// Discover skills for an agent directory with the standard scopes.
    ///
    /// The agent directory is the project root and `<agent>/skills` is the
    /// `colony_ui` extra scope (priority 3, matching upstream).
    pub fn for_agent(agent_path: impl Into<PathBuf>) -> Self {
        Self::for_agent_with(agent_path, None, None, false)
    }

    /// [`Self::for_agent`] with host/test environment overrides.
    pub fn for_agent_with(
        agent_path: impl Into<PathBuf>,
        home_dir: Option<PathBuf>,
        hive_home: Option<PathBuf>,
        skip_framework_scope: bool,
    ) -> Self {
        let agent_path = agent_path.into();
        let config = DiscoveryConfig {
            project_root: Some(agent_path.clone()),
            extra_scopes: vec![ExtraScope {
                directory: agent_path.join("skills"),
                label: "colony_ui".into(),
                priority: 3,
            }],
            home_dir,
            hive_home,
            skip_framework_scope,
            ..DiscoveryConfig::default()
        };
        Self::from_config(config)
    }

    /// Discover skills with an explicit configuration.
    pub fn from_config(config: DiscoveryConfig) -> Self {
        let (skills, scanned_directories) = scan(&config);
        Self {
            config,
            scanned_directories,
            skills,
        }
    }

    /// The configuration used for re-scans.
    pub fn config(&self) -> &DiscoveryConfig {
        &self.config
    }

    /// Directories visited by the last scan (existing directories only).
    pub fn scanned_directories(&self) -> &[String] {
        &self.scanned_directories
    }

    /// Re-scan and report the difference from the previous snapshot.
    pub fn reload(&mut self) -> SkillReloadReport {
        let (skills, scanned_directories) = scan(&self.config);
        let report = diff_skills(&self.skills, &skills);
        self.skills = skills;
        self.scanned_directories = scanned_directories;
        report
    }

    /// Render the skill catalog prompt for this snapshot.
    pub fn catalog_prompt(&self) -> String {
        SkillCatalog::new(Some(self.skills.clone())).to_prompt(None)
    }

    /// Append tool-gated skill bodies for the given tool names.
    pub fn augment_catalog_for_tools(&self, base_catalog: &str, tool_names: &[String]) -> String {
        hive_skills::augment_catalog_for_tools(base_catalog, tool_names)
    }
}

/// Shared skill lifecycle for one agent/session.
#[derive(Clone)]
pub struct SkillRuntime {
    manager: Arc<SkillsManager>,
}

impl SkillRuntime {
    /// Build the runtime for an agent directory.
    ///
    /// `home_dir`/`hive_home` are host/test seams; `None` uses the process
    /// environment (`Path.home()` / `HIVE_HOME`).
    pub fn for_agent(
        agent_path: impl Into<PathBuf>,
        skills_config: SkillsConfig,
        interactive: bool,
        home_dir: Option<PathBuf>,
        hive_home: Option<PathBuf>,
    ) -> Self {
        let agent_path = agent_path.into();
        let config = SkillsManagerConfig {
            skills_config,
            project_root: Some(agent_path.clone()),
            skip_community_discovery: false,
            interactive,
            queen_id: None,
            queen_overrides_path: None,
            extra_scope_dirs: vec![ExtraScope {
                directory: agent_path.join("skills"),
                label: "colony_ui".into(),
                priority: 3,
            }],
            default_preset_skills: Default::default(),
            home_dir,
            hive_home,
            bundled_dirs: None,
        };
        Self {
            manager: Arc::new(SkillsManager::new(Some(config))),
        }
    }

    /// The underlying manager (for callers that need trust/override state).
    pub fn manager(&self) -> &Arc<SkillsManager> {
        &self.manager
    }

    /// Discover once; idempotent (upstream `load`).
    pub fn load(&self) {
        self.manager.load();
    }

    /// Re-scan and swap the snapshot; surfaces discovery/trust failures.
    pub fn reload(&self) -> LoaderResult<()> {
        self.manager.reload().map_err(LoaderError::Skill)
    }

    /// Parsed skills in discovery order.
    pub fn skills(&self) -> Vec<ParsedSkill> {
        self.manager.enumerate_skills_with_source()
    }

    /// The cached catalog prompt.
    pub fn catalog_prompt(&self) -> String {
        self.manager.skills_catalog_prompt()
    }

    /// The cached operational-protocols prompt.
    pub fn protocols_prompt(&self) -> String {
        self.manager.protocols_prompt()
    }

    /// Last non-fatal reload error, if any.
    pub fn last_error(&self) -> Option<String> {
        self.manager.last_error()
    }

    /// Paths the hot-reload watcher polls.
    pub fn watch_targets(&self) -> WatchTargets {
        self.manager.watch_targets()
    }

    /// Start the polling watcher; the returned handle stops it on drop.
    pub fn start_watching(&self, interval: Duration, debounce: Duration) -> Option<Watcher> {
        self.manager.start_watching(interval, debounce)
    }
}

impl std::fmt::Debug for SkillRuntime {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SkillRuntime")
            .field("loaded", &self.manager.is_loaded())
            .field("skills", &self.manager.enumerate_skills_with_source().len())
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
fn write_skill(root: &Path, dir: &str, name: &str, description: &str, body: &str) {
    let path = root.join(dir).join("SKILL.md");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(
        path,
        format!("---\nname: {name}\ndescription: {description}\n---\n{body}\n"),
    )
    .unwrap();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loadout_discovers_project_and_colony_ui_scopes() {
        let temp = tempfile::tempdir().unwrap();
        let agent = temp.path().join("colony");
        write_skill(
            &agent.join(".agents").join("skills"),
            "alpha",
            "alpha",
            "Alpha skill",
            "body A",
        );
        write_skill(
            &agent.join("skills"),
            "beta",
            "beta",
            "Beta skill",
            "body B",
        );
        let loadout = SkillLoadout::for_agent_with(
            &agent,
            Some(temp.path().join("home")),
            Some(temp.path().join("hive")),
            true,
        );
        let mut names: Vec<&str> = loadout
            .skills
            .iter()
            .map(|skill| skill.name.as_str())
            .collect();
        names.sort_unstable();
        assert_eq!(names, vec!["alpha", "beta"]);
        let mut scopes: Vec<&str> = loadout
            .skills
            .iter()
            .map(|skill| skill.source_scope.as_str())
            .collect();
        scopes.sort_unstable();
        assert_eq!(scopes, vec!["colony_ui", "project"]);
        assert!(loadout.catalog_prompt().contains("alpha"));
    }

    #[test]
    fn loadout_reload_reports_added_changed_and_removed() {
        let temp = tempfile::tempdir().unwrap();
        let agent = temp.path().join("colony");
        let skills = agent.join(".agents").join("skills");
        write_skill(&skills, "alpha", "alpha", "Alpha skill", "body A");
        write_skill(&skills, "gone", "gone", "Gone skill", "bye");
        let mut loadout = SkillLoadout::for_agent_with(
            &agent,
            Some(temp.path().join("home")),
            Some(temp.path().join("hive")),
            true,
        );
        assert_eq!(loadout.skills.len(), 2);

        std::fs::remove_dir_all(skills.join("gone")).unwrap();
        write_skill(&skills, "alpha", "alpha", "Alpha skill", "body A changed");
        write_skill(&skills, "beta", "beta", "Beta skill", "body B");

        let report = loadout.reload();
        assert_eq!(report.added, vec!["beta"]);
        assert_eq!(report.removed, vec!["gone"]);
        assert_eq!(report.changed, vec!["alpha"]);
        assert_eq!(report.total, 2);
        assert!(!report.is_empty());
        assert!(
            loadout
                .skills
                .iter()
                .any(|skill| skill.body.contains("changed"))
        );

        let again = loadout.reload();
        assert!(again.is_empty());
    }

    #[test]
    fn loadout_ignores_invalid_skill_files() {
        let temp = tempfile::tempdir().unwrap();
        let skills = temp.path().join("colony").join(".agents").join("skills");
        std::fs::create_dir_all(skills.join("broken")).unwrap();
        std::fs::write(skills.join("broken").join("SKILL.md"), "no frontmatter").unwrap();
        let loadout = SkillLoadout::from_config(DiscoveryConfig {
            project_root: Some(temp.path().join("colony")),
            home_dir: Some(temp.path().join("home")),
            hive_home: Some(temp.path().join("hive")),
            skip_framework_scope: true,
            ..DiscoveryConfig::default()
        });
        assert!(loadout.skills.is_empty());
    }

    #[test]
    fn runtime_load_reload_and_prompt_round_trip() {
        let temp = tempfile::tempdir().unwrap();
        let agent = temp.path().join("colony");
        let skills = agent.join("skills");
        write_skill(&skills, "alpha", "alpha", "Alpha skill", "body A");
        let runtime = SkillRuntime::for_agent(
            &agent,
            SkillsConfig::new(),
            false,
            Some(temp.path().join("home")),
            Some(temp.path().join("hive")),
        );
        runtime.load();
        assert!(runtime.manager().is_loaded());
        assert!(runtime.skills().iter().any(|skill| skill.name == "alpha"));
        assert!(runtime.catalog_prompt().contains("alpha"));

        write_skill(&skills, "beta", "beta", "Beta skill", "body B");
        runtime.reload().unwrap();
        assert!(runtime.skills().iter().any(|skill| skill.name == "beta"));
        assert!(
            runtime
                .watch_targets()
                .dirs
                .iter()
                .any(|dir| dir.ends_with("skills"))
        );
    }

    #[test]
    fn runtime_reports_non_ascii_skills() {
        let temp = tempfile::tempdir().unwrap();
        let agent = temp.path().join("殖民地");
        write_skill(&agent.join("skills"), "写作", "写作", "写作技能", "正文");
        let runtime = SkillRuntime::for_agent(
            &agent,
            SkillsConfig::new(),
            false,
            Some(temp.path().join("home")),
            Some(temp.path().join("hive")),
        );
        runtime.load();
        let skills = runtime.skills();
        assert!(skills.iter().any(|skill| skill.name == "写作"));
        assert!(runtime.catalog_prompt().contains("写作"));
    }
}
