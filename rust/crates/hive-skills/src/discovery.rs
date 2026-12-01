//! Skill discovery across the standard scopes.
//!
//! Trace: DATA-07. Parity: `framework/skills/discovery.py::SkillDiscovery`.
//!
//! Scan order (lowest to highest precedence):
//! framework → preset → user cross-client → user external roots → user
//! HIVE_HOME → extra scopes (queen_ui / colony_ui) → project cross-client →
//! project HIVE_HOME. Later skills override earlier ones on a name collision,
//! while the first-seen position is kept.

use std::fs;
use std::path::{Component, Path, PathBuf};

use crate::bundled::{self, BundledDirs};
use crate::external::expand_external_path;
use crate::models::ParsedSkill;
use crate::parser::parse_skill_md;

/// Directories skipped while scanning (upstream `_SKIP_DIRS`).
pub const SKIP_DIRS: &[&str] = &[
    ".git",
    "node_modules",
    "__pycache__",
    ".venv",
    "venv",
    ".mypy_cache",
    ".pytest_cache",
    ".ruff_cache",
];

/// Scope precedence table (higher wins; discovery itself relies on scan order).
pub fn scope_priority(scope: &str) -> Option<i32> {
    match scope {
        "framework" => Some(0),
        "preset" => Some(1),
        "user" => Some(2),
        "queen_ui" => Some(3),
        "colony_ui" => Some(4),
        "project" => Some(5),
        _ => None,
    }
}

/// An additional scope directory scanned between user and project scopes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExtraScope {
    pub directory: PathBuf,
    pub label: String,
    /// Kept for parity with the upstream priority table; discovery uses scan
    /// order for last-wins resolution.
    pub priority: i32,
}

impl ExtraScope {
    pub fn new(directory: impl Into<PathBuf>, label: impl Into<String>) -> Self {
        let label = label.into();
        Self {
            priority: scope_priority(&label).unwrap_or(0),
            directory: directory.into(),
            label,
        }
    }
}

/// Configuration for skill discovery.
#[derive(Clone, Debug)]
pub struct DiscoveryConfig {
    pub project_root: Option<PathBuf>,
    pub skip_user_scope: bool,
    pub skip_framework_scope: bool,
    pub max_depth: usize,
    pub max_dirs: usize,
    pub extra_scopes: Vec<ExtraScope>,
    /// Test/host override for `Path.home()`.
    pub home_dir: Option<PathBuf>,
    /// Test/host override for `HIVE_HOME`.
    pub hive_home: Option<PathBuf>,
    /// Test/host override for the `external_skills` configuration list.
    pub external_skills: Option<Vec<String>>,
    /// Test/host override for the extracted bundled trees.
    pub bundled_dirs: Option<BundledDirs>,
}

impl Default for DiscoveryConfig {
    fn default() -> Self {
        Self {
            project_root: None,
            skip_user_scope: false,
            skip_framework_scope: false,
            max_depth: 4,
            max_dirs: 2000,
            extra_scopes: Vec::new(),
            home_dir: None,
            hive_home: None,
            external_skills: None,
            bundled_dirs: None,
        }
    }
}

impl DiscoveryConfig {
    pub fn new() -> Self {
        Self::default()
    }
}

/// Scans standard directories for SKILL.md files and resolves collisions.
pub struct SkillDiscovery {
    config: DiscoveryConfig,
    scanned_dirs: Vec<PathBuf>,
}

impl SkillDiscovery {
    pub fn new(config: DiscoveryConfig) -> Self {
        Self {
            config,
            scanned_dirs: Vec::new(),
        }
    }

    /// Skill directories visited during the last [`discover`](Self::discover).
    ///
    /// Only directories that still exist are returned (upstream property).
    pub fn scanned_directories(&self) -> Vec<String> {
        self.scanned_dirs
            .iter()
            .filter(|dir| dir.is_dir())
            .map(|dir| dir.to_string_lossy().into_owned())
            .collect()
    }

    /// Scan all scopes and return the deduplicated skill list.
    pub fn discover(&mut self) -> Vec<ParsedSkill> {
        let mut all_skills: Vec<ParsedSkill> = Vec::new();
        self.scanned_dirs.clear();

        if !self.config.skip_framework_scope
            && let Some(dirs) = self.bundled_dirs()
        {
            let bundled_root = dirs
                .default_skills
                .parent()
                .map(|parent| parent.to_path_buf())
                .unwrap_or_else(|| dirs.default_skills.clone());
            let mut bundled: Vec<ParsedSkill> = Vec::new();
            if dirs.default_skills.is_dir() {
                self.scanned_dirs.push(dirs.default_skills.clone());
                bundled.extend(self.scan_scope(&dirs.default_skills, "framework"));
            }
            if dirs.preset_skills.is_dir() {
                self.scanned_dirs.push(dirs.preset_skills.clone());
                bundled.extend(self.scan_scope(&dirs.preset_skills, "preset"));
            }
            // MIG-05: report checkout paths when the source tree is present.
            for skill in &mut bundled {
                if let Some(path) =
                    bundled::checkout_location(&bundled_root, Path::new(&skill.location))
                {
                    skill.location = path.to_string_lossy().into_owned();
                }
            }
            all_skills.extend(bundled);
        }

        if !self.config.skip_user_scope {
            if let Some(home) = self.home_dir() {
                let user_agents = home.join(".agents").join("skills");
                if user_agents.is_dir() {
                    self.scanned_dirs.push(user_agents.clone());
                    all_skills.extend(self.scan_scope(&user_agents, "user"));
                }
            }

            let hive_home = self.hive_home();
            for raw in self.external_skills(hive_home.as_deref()) {
                match expand_external_path(&raw) {
                    Ok(ext) if ext.is_dir() => {
                        self.scanned_dirs.push(ext.clone());
                        all_skills.extend(self.scan_scope(&ext, "user"));
                    }
                    Ok(_) => {}
                    Err(_) => {}
                }
            }

            if let Some(hive_home) = &hive_home {
                let user_hive = hive_home.join("skills");
                if user_hive.is_dir() {
                    self.scanned_dirs.push(user_hive.clone());
                    all_skills.extend(self.scan_scope(&user_hive, "user"));
                }
            }
        }

        for extra in &self.config.extra_scopes {
            if extra.directory.is_dir() {
                self.scanned_dirs.push(extra.directory.clone());
                all_skills.extend(self.scan_scope(&extra.directory, &extra.label));
            }
        }

        if let Some(root) = &self.config.project_root {
            let project_agents = root.join(".agents").join("skills");
            if project_agents.is_dir() {
                self.scanned_dirs.push(project_agents.clone());
                all_skills.extend(self.scan_scope(&project_agents, "project"));
            }
            let project_hive = root.join(".hive").join("skills");
            if project_hive.is_dir() {
                self.scanned_dirs.push(project_hive.clone());
                all_skills.extend(self.scan_scope(&project_hive, "project"));
            }
        }

        resolve_collisions(all_skills)
    }

    /// Scan one scope root. Public so external-root helpers can reuse it.
    pub fn scan_scope(&self, root: &Path, scope: &str) -> Vec<ParsedSkill> {
        let mut skills = Vec::new();
        for (scanned, skill_md) in self.find_skill_files(root, 0).into_iter().enumerate() {
            if scanned >= self.config.max_dirs {
                break;
            }
            if let Some(parsed) = parse_skill_md(&skill_md, scope) {
                skills.push(parsed);
            }
        }
        skills
    }

    /// Recursively find SKILL.md files up to `max_depth`.
    pub fn find_skill_files(&self, directory: &Path, depth: usize) -> Vec<PathBuf> {
        if depth > self.config.max_depth {
            return Vec::new();
        }
        let Ok(read_dir) = fs::read_dir(directory) else {
            return Vec::new();
        };
        let mut entries: Vec<PathBuf> = read_dir
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .collect();
        entries.sort_by(|left, right| left.file_name().cmp(&right.file_name()));

        let mut results = Vec::new();
        for entry in entries {
            // `is_dir` follows symlinks, matching Python's `Path.is_dir()`;
            // a symlinked skill directory must be discovered.
            if !entry.is_dir() {
                continue;
            }
            let name = entry
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            if SKIP_DIRS.contains(&name.as_str()) {
                continue;
            }
            let skill_md = entry.join("SKILL.md");
            if skill_md.is_file() {
                results.push(skill_md);
            } else {
                results.extend(self.find_skill_files(&entry, depth + 1));
            }
        }
        results
    }

    fn bundled_dirs(&self) -> Option<BundledDirs> {
        if let Some(dirs) = &self.config.bundled_dirs {
            return Some(dirs.clone());
        }
        let root = match &self.config.hive_home {
            Some(home) => home.join("cache").join("skills").join("bundled"),
            None => bundled::cache_root()?,
        };
        bundled::ensure_bundled(&root).ok()
    }

    fn hive_home(&self) -> Option<PathBuf> {
        if let Some(home) = &self.config.hive_home {
            return Some(home.clone());
        }
        hive_home::resolve().ok().map(|home| home.root)
    }

    fn home_dir(&self) -> Option<PathBuf> {
        if let Some(home) = &self.config.home_dir {
            return Some(home.clone());
        }
        for key in ["HOME", "USERPROFILE"] {
            if let Some(value) = std::env::var_os(key).filter(|value| !value.is_empty()) {
                return Some(PathBuf::from(value));
            }
        }
        None
    }

    fn external_skills(&self, hive_home: Option<&Path>) -> Vec<String> {
        if let Some(list) = &self.config.external_skills {
            return list.clone();
        }
        let Some(root) = hive_home else {
            return Vec::new();
        };
        let home = hive_home::Home::new(root);
        let config = hive_conf::load(&home);
        config
            .get("external_skills")
            .and_then(serde_json::Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(serde_json::Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default()
    }
}

fn resolve_collisions(skills: Vec<ParsedSkill>) -> Vec<ParsedSkill> {
    let mut order: Vec<String> = Vec::new();
    let mut by_name: std::collections::HashMap<String, ParsedSkill> =
        std::collections::HashMap::new();
    for skill in skills {
        if by_name.contains_key(&skill.name) {
            // Upstream logs a SKILL_COLLISION warning and keeps the later one.
        } else {
            order.push(skill.name.clone());
        }
        by_name.insert(skill.name.clone(), skill);
    }
    order
        .into_iter()
        .filter_map(|name| by_name.remove(&name))
        .collect()
}

/// Whether `candidate` normalizes to a path inside `base`.
pub(crate) fn is_inside(base: &Path, candidate: &Path) -> bool {
    let base = normalize_lexical(base);
    let candidate = normalize_lexical(candidate);
    candidate == base || candidate.starts_with(&base)
}

/// Collapse `.`/`..` lexically (no filesystem access).
pub(crate) fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push("..");
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_skill(base: &Path, name: &str, description: &str) -> PathBuf {
        let dir = base.join(name);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: {description}\n---\n\nInstructions.\n"),
        )
        .unwrap();
        dir
    }

    fn isolated(project: Option<PathBuf>) -> DiscoveryConfig {
        DiscoveryConfig {
            project_root: project,
            skip_user_scope: true,
            skip_framework_scope: true,
            ..DiscoveryConfig::new()
        }
    }

    // Parity: tests/test_skill_discovery.py::TestSkillDiscovery::test_discover_project_skills
    #[test]
    fn discovers_project_skills() {
        let root = tempfile::tempdir().unwrap();
        let agents = root.path().join(".agents/skills");
        write_skill(&agents, "skill-a", "A test skill.");
        write_skill(&agents, "skill-b", "A test skill.");
        let mut discovery = SkillDiscovery::new(isolated(Some(root.path().to_path_buf())));
        let skills = discovery.discover();
        assert_eq!(skills.len(), 2);
        assert!(skills.iter().all(|skill| skill.source_scope == "project"));
    }

    // Parity: tests/test_skill_discovery.py::TestSkillDiscovery::test_hive_skills_path
    #[test]
    fn discovers_project_hive_path() {
        let root = tempfile::tempdir().unwrap();
        write_skill(
            &root.path().join(".hive/skills"),
            "hive-skill",
            "A test skill.",
        );
        let mut discovery = SkillDiscovery::new(isolated(Some(root.path().to_path_buf())));
        let skills = discovery.discover();
        assert_eq!(skills.len(), 1);
        assert_eq!(skills[0].name, "hive-skill");
    }

    // Parity: tests/test_skill_discovery.py::TestSkillDiscovery::test_collision_project_overrides_user
    #[test]
    fn project_overrides_user_cross_client() {
        let root = tempfile::tempdir().unwrap();
        write_skill(
            &root.path().join("home/.agents/skills"),
            "shared-skill",
            "User version",
        );
        write_skill(
            &root.path().join("project/.agents/skills"),
            "shared-skill",
            "Project version",
        );
        let mut discovery = SkillDiscovery::new(DiscoveryConfig {
            project_root: Some(root.path().join("project")),
            home_dir: Some(root.path().join("home")),
            skip_framework_scope: true,
            ..DiscoveryConfig::new()
        });
        let skills = discovery.discover();
        let matching: Vec<_> = skills
            .iter()
            .filter(|skill| skill.name == "shared-skill")
            .collect();
        assert_eq!(matching.len(), 1);
        assert_eq!(matching[0].description, "Project version");
    }

    // Parity: tests/test_skill_discovery.py::TestSkillDiscovery::test_collision_hive_overrides_agents
    #[test]
    fn hive_specific_overrides_cross_client_in_same_scope() {
        let root = tempfile::tempdir().unwrap();
        write_skill(
            &root.path().join(".agents/skills"),
            "override-test",
            "Agents version",
        );
        write_skill(
            &root.path().join(".hive/skills"),
            "override-test",
            "Hive version",
        );
        let mut discovery = SkillDiscovery::new(isolated(Some(root.path().to_path_buf())));
        let skills = discovery.discover();
        let matching: Vec<_> = skills
            .iter()
            .filter(|skill| skill.name == "override-test")
            .collect();
        assert_eq!(matching.len(), 1);
        assert_eq!(matching[0].description, "Hive version");
    }

    // Parity: tests/test_skill_discovery.py::TestSkillDiscovery::test_skips_git_and_node_modules
    #[test]
    fn skips_git_and_node_modules() {
        let root = tempfile::tempdir().unwrap();
        let skills_dir = root.path().join(".agents/skills");
        write_skill(&skills_dir.join(".git"), "git-skill", "A test skill.");
        write_skill(
            &skills_dir.join("node_modules"),
            "npm-skill",
            "A test skill.",
        );
        write_skill(&skills_dir, "real-skill", "A test skill.");
        let mut discovery = SkillDiscovery::new(isolated(Some(root.path().to_path_buf())));
        let names: Vec<String> = discovery
            .discover()
            .into_iter()
            .map(|skill| skill.name)
            .collect();
        assert!(names.contains(&"real-skill".to_string()));
        assert!(!names.contains(&"git-skill".to_string()));
        assert!(!names.contains(&"npm-skill".to_string()));
    }

    // Parity-exempt: pins Python Path.is_dir() symlink-following for both a
    // symlinked skill directory and a symlink to a file (which is skipped).
    #[cfg(unix)]
    #[test]
    fn follows_symlinked_skill_directories_only() {
        let root = tempfile::tempdir().unwrap();
        let skills_dir = root.path().join(".agents/skills");
        fs::create_dir_all(&skills_dir).unwrap();
        let installed = write_skill(
            &root.path().join("store"),
            "ego-browser",
            "Symlinked skill.",
        );
        std::os::unix::fs::symlink(&installed, skills_dir.join("ego-browser")).unwrap();
        let target = root.path().join("not-a-skill.md");
        fs::write(&target, "x").unwrap();
        std::os::unix::fs::symlink(&target, skills_dir.join("file-link")).unwrap();

        let mut discovery = SkillDiscovery::new(isolated(Some(root.path().to_path_buf())));
        let names: Vec<String> = discovery
            .discover()
            .into_iter()
            .map(|skill| skill.name)
            .collect();
        assert!(names.contains(&"ego-browser".to_string()));
        assert!(!names.contains(&"file-link".to_string()));
    }

    // Parity: tests/test_skill_discovery.py::TestSkillDiscovery::test_empty_scan
    #[test]
    fn empty_scan() {
        let root = tempfile::tempdir().unwrap();
        let mut discovery = SkillDiscovery::new(isolated(Some(root.path().to_path_buf())));
        assert!(discovery.discover().is_empty());
    }

    // Parity: tests/test_skill_discovery.py::TestSkillDiscovery::test_framework_scope_loads_defaults
    #[test]
    fn framework_scope_loads_bundled_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let bundled = crate::bundled::ensure_bundled(&dir.path().join("bundled")).unwrap();
        let mut discovery = SkillDiscovery::new(DiscoveryConfig {
            skip_user_scope: true,
            bundled_dirs: Some(bundled),
            ..DiscoveryConfig::new()
        });
        let skills = discovery.discover();
        let names: Vec<&str> = skills
            .iter()
            .filter(|skill| skill.source_scope == "framework")
            .map(|skill| skill.name.as_str())
            .collect();
        assert!(names.contains(&"hive.writing-hive-skills"));
        assert!(names.contains(&"hive.browser-automation"));
        assert!(skills.iter().any(|skill| skill.source_scope == "preset"));
    }

    // Parity: tests/test_skill_discovery.py::TestSkillDiscovery::test_max_depth_limit
    #[test]
    fn max_depth_limit() {
        let root = tempfile::tempdir().unwrap();
        let deep = root.path().join(".agents/skills/a/b/c/d/e");
        write_skill(&deep, "too-deep", "A test skill.");
        let mut discovery = SkillDiscovery::new(DiscoveryConfig {
            project_root: Some(root.path().to_path_buf()),
            skip_user_scope: true,
            skip_framework_scope: true,
            max_depth: 2,
            ..DiscoveryConfig::new()
        });
        assert!(
            !discovery
                .discover()
                .iter()
                .any(|skill| skill.name == "too-deep")
        );
    }

    #[test]
    fn max_dirs_limit_keeps_first_skills() {
        let root = tempfile::tempdir().unwrap();
        let skills_dir = root.path().join(".agents/skills");
        write_skill(&skills_dir, "a-skill", "A.");
        write_skill(&skills_dir, "b-skill", "B.");
        let mut discovery = SkillDiscovery::new(DiscoveryConfig {
            project_root: Some(root.path().to_path_buf()),
            skip_user_scope: true,
            skip_framework_scope: true,
            max_dirs: 1,
            ..DiscoveryConfig::new()
        });
        let skills = discovery.discover();
        assert_eq!(skills.len(), 1);
        assert_eq!(skills[0].name, "a-skill");
    }

    // Parity-exempt: cross-implementation scan-order pin. Mirrors the Go
    // contract test: user cross-client, external, hive-home, queen_ui,
    // colony_ui, project cross-client, project hive.
    #[test]
    fn scan_order_matches_contract() {
        let base = tempfile::tempdir().unwrap();
        let home = base.path().join("home");
        let hive_home = base.path().join("hive");
        let external = base.path().join("external");
        let queen = hive_home.join("queens/queen_growth/skills");
        let colony = hive_home.join("colonies/probe/skills");
        let colony_legacy = hive_home.join("colonies/probe/.hive/skills");
        let project = base.path().join("project");
        let user_agents = home.join(".agents/skills");
        let hive_skills = hive_home.join("skills");
        let project_agents = project.join(".agents/skills");
        let project_hive = project.join(".hive/skills");
        for (index, dir) in [
            &user_agents,
            &external,
            &hive_skills,
            &queen,
            &colony,
            &colony_legacy,
            &project_agents,
            &project_hive,
        ]
        .into_iter()
        .enumerate()
        {
            write_skill(dir, &format!("skill-{index}"), "d");
        }

        let mut discovery = SkillDiscovery::new(DiscoveryConfig {
            project_root: Some(project.clone()),
            skip_framework_scope: true,
            home_dir: Some(home.clone()),
            hive_home: Some(hive_home.clone()),
            external_skills: Some(vec![external.to_string_lossy().into_owned()]),
            extra_scopes: vec![
                ExtraScope::new(&queen, "queen_ui"),
                ExtraScope::new(&colony, "colony_ui"),
                ExtraScope::new(&colony_legacy, "colony_ui"),
            ],
            ..DiscoveryConfig::new()
        });
        let skills = discovery.discover();
        assert_eq!(skills.len(), 8);
        let dirs = discovery.scanned_directories();
        let want: Vec<String> = [
            &user_agents,
            &external,
            &hive_skills,
            &queen,
            &colony,
            &colony_legacy,
            &project_agents,
            &project_hive,
        ]
        .iter()
        .map(|path| path.to_string_lossy().into_owned())
        .collect();
        assert_eq!(dirs, want);
    }

    // Parity: discovery.py::_find_skill_files — sorted entries, skipped dirs, a
    // SKILL.md stops descent, and max_depth 4 counts subdirectory levels.
    #[test]
    fn scan_rules_stop_at_marker_and_skip_dirs() {
        let root = tempfile::tempdir().unwrap();
        write_skill(root.path(), "a", "d");
        write_skill(&root.path().join("a"), "nested", "d");
        write_skill(&root.path().join(".git/hidden"), "hidden", "d");
        write_skill(&root.path().join("b/c/d/e"), "deep", "d");
        write_skill(&root.path().join("x/y/z/w/v/u"), "too-deep", "d");

        let discovery = SkillDiscovery::new(DiscoveryConfig::new());
        let files = discovery.find_skill_files(root.path(), 0);
        let want = vec![
            root.path().join("a/SKILL.md"),
            root.path().join("b/c/d/e/deep/SKILL.md"),
        ];
        assert_eq!(files, want);
    }

    // Parity-exempt (R-013): non-ASCII directory names are scanned.
    #[test]
    fn non_ascii_skill_directory() {
        let root = tempfile::tempdir().unwrap();
        let skills_dir = root.path().join(".agents/skills");
        write_skill(&skills_dir, "技能-ü", "Non-ASCII.");
        let mut discovery = SkillDiscovery::new(isolated(Some(root.path().to_path_buf())));
        let skills = discovery.discover();
        assert_eq!(skills.len(), 1);
        assert_eq!(skills[0].name, "技能-ü");
    }

    #[test]
    fn scope_priority_table() {
        assert_eq!(scope_priority("framework"), Some(0));
        assert_eq!(scope_priority("preset"), Some(1));
        assert_eq!(scope_priority("user"), Some(2));
        assert_eq!(scope_priority("queen_ui"), Some(3));
        assert_eq!(scope_priority("colony_ui"), Some(4));
        assert_eq!(scope_priority("project"), Some(5));
        assert_eq!(scope_priority("other"), None);
    }

    #[test]
    fn lexical_containment() {
        let base = Path::new("/tmp/base");
        assert!(is_inside(base, Path::new("/tmp/base/nested/../skill")));
        assert!(!is_inside(base, Path::new("/tmp/base/../outside")));
        assert!(!is_inside(base, Path::new("/tmp/outside")));
    }
}
