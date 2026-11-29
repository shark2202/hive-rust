//! Unified skill lifecycle manager (upstream `manager.py`).
//!
//! Trace: DATA-07. Owns discovery, trust gating, override filtering, catalog
//! rendering and the hot-reload watch targets. Downstream layers read cached
//! prompt strings; a reload swaps the whole snapshot at once so a concurrent
//! reader never observes a half-reloaded manager.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock};

use crate::bundled::{self, BundledDirs};
use crate::catalog::SkillCatalog;
use crate::config::SkillsConfig;
use crate::defaults::DefaultSkillManager;
use crate::discovery::{DiscoveryConfig, ExtraScope, SkillDiscovery};
use crate::models::ParsedSkill;
use crate::overrides::SkillOverrideStore;
use crate::trust::{TrustGate, TrustedRepoStore};
use crate::watcher::{WatchTargets, Watcher, WatcherOptions, start_watcher};

/// Everything the runtime needs to configure skills.
#[derive(Clone, Debug)]
pub struct SkillsManagerConfig {
    pub skills_config: SkillsConfig,
    /// Agent directory for community skill discovery.
    pub project_root: Option<PathBuf>,
    pub skip_community_discovery: bool,
    /// Whether trust gating may prompt the user.
    pub interactive: bool,
    pub queen_id: Option<String>,
    /// `~/.hive/agents/queens/{queen_id}/skills_overrides.json`.
    pub queen_overrides_path: Option<PathBuf>,
    /// Extra scopes scanned between user and project scopes.
    pub extra_scope_dirs: Vec<ExtraScope>,
    /// Preset skills this scope treats as enabled by default.
    pub default_preset_skills: BTreeSet<String>,
    pub home_dir: Option<PathBuf>,
    pub hive_home: Option<PathBuf>,
    /// Test/host override for the extracted bundled trees.
    pub bundled_dirs: Option<BundledDirs>,
}

impl Default for SkillsManagerConfig {
    fn default() -> Self {
        Self {
            skills_config: SkillsConfig::new(),
            project_root: None,
            skip_community_discovery: false,
            interactive: true,
            queen_id: None,
            queen_overrides_path: None,
            extra_scope_dirs: Vec::new(),
            default_preset_skills: BTreeSet::new(),
            home_dir: None,
            hive_home: None,
            bundled_dirs: None,
        }
    }
}

#[derive(Default)]
struct ManagerState {
    loaded: bool,
    catalog: Option<Arc<SkillCatalog>>,
    all_skills: Vec<ParsedSkill>,
    catalog_prompt: String,
    protocols_prompt: String,
    allowlisted_dirs: Vec<String>,
    default_mgr: Option<Arc<DefaultSkillManager>>,
    queen_overrides: Option<Arc<Mutex<SkillOverrideStore>>>,
    watched_dirs: Vec<String>,
    watched_files: Vec<String>,
    last_error: Option<String>,
}

/// Unified skill lifecycle: discovery → loading → prompt rendering.
pub struct SkillsManager {
    config: SkillsManagerConfig,
    state: RwLock<ManagerState>,
    mutation_lock: Mutex<()>,
}

impl SkillsManager {
    pub fn new(config: Option<SkillsManagerConfig>) -> Self {
        Self {
            config: config.unwrap_or_default(),
            state: RwLock::new(ManagerState::default()),
            mutation_lock: Mutex::new(()),
        }
    }

    /// Wrap pre-rendered prompt strings; discovery is skipped.
    pub fn from_precomputed(catalog_prompt: &str, protocols_prompt: &str) -> Self {
        let manager = Self::new(None);
        {
            let mut state = manager.write_state();
            state.loaded = true;
            state.catalog_prompt = catalog_prompt.to_string();
            state.protocols_prompt = protocols_prompt.to_string();
        }
        manager
    }

    /// Discover, load and cache prompts. Idempotent; failures are non-fatal.
    pub fn load(&self) {
        {
            let mut state = self.write_state();
            if state.loaded {
                return;
            }
            state.loaded = true;
        }
        if let Err(error) = self.do_load() {
            let mut state = self.write_state();
            state.last_error = Some(error);
        }
    }

    /// Re-run discovery and rebuild cached prompts.
    pub fn reload(&self) -> Result<(), String> {
        {
            let mut state = self.write_state();
            state.loaded = false;
        }
        let result = self.do_load();
        {
            let mut state = self.write_state();
            state.loaded = true;
            if let Err(error) = &result {
                state.last_error = Some(error.clone());
            }
        }
        result
    }

    fn do_load(&self) -> Result<(), String> {
        let config = self.config.clone();
        let discovery_config = DiscoveryConfig {
            project_root: config.project_root.clone(),
            extra_scopes: config.extra_scope_dirs.clone(),
            home_dir: config.home_dir.clone(),
            hive_home: config.hive_home.clone(),
            bundled_dirs: config.bundled_dirs.clone(),
            ..DiscoveryConfig::new()
        };
        let mut discovery = SkillDiscovery::new(discovery_config);
        let mut discovered = discovery.discover();
        let watched_dirs = discovery.scanned_directories();

        if config.project_root.is_some() && !config.skip_community_discovery {
            let store = config.hive_home.as_ref().map(|home| {
                std::rc::Rc::new(TrustedRepoStore::new(home.join("trusted_repos.json")))
            });
            let mut gate = TrustGate::new(store, config.interactive);
            if let Some(home) = &config.hive_home {
                gate = gate.with_hive_home(home.clone());
            }
            discovered = gate
                .filter_and_gate(discovered, config.project_root.as_deref())
                .map_err(|error| format!("skill trust store: {error}"))?;
        }

        let queen_store = config.queen_overrides_path.as_ref().map(|path| {
            let label = format!("queen:{}", config.queen_id.as_deref().unwrap_or_default());
            Arc::new(Mutex::new(SkillOverrideStore::load(path, &label)))
        });
        let watched_files: Vec<String> = config
            .queen_overrides_path
            .as_ref()
            .map(|path| vec![path.to_string_lossy().into_owned()])
            .unwrap_or_default();

        let all_skills = discovered.clone();
        let filtered = {
            let guard = queen_store.as_ref().map(|store| {
                store
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
            });
            let store_ref = guard.as_deref();
            apply_manager_overrides(
                discovered,
                &config.skills_config,
                store_ref,
                &config.default_preset_skills,
            )
        };

        let catalog = SkillCatalog::new(Some(filtered));
        let catalog_prompt = catalog.to_prompt(None);
        let allowlisted_dirs = catalog.allowlisted_dirs();

        let mut default_mgr = DefaultSkillManager::new(Some(config.skills_config.clone()));
        default_mgr.skills_dir = default_skills_dir(&config);
        default_mgr.load();
        let default_mgr = Arc::new(default_mgr);

        {
            let mut state = self.write_state();
            state.queen_overrides = queen_store;
            state.watched_dirs = watched_dirs;
            state.watched_files = watched_files;
            state.all_skills = all_skills;
            state.catalog = Some(Arc::new(catalog));
            state.allowlisted_dirs = allowlisted_dirs;
            state.default_mgr = Some(default_mgr);
            state.catalog_prompt = catalog_prompt;
            state.protocols_prompt = String::new();
            state.last_error = None;
        }
        Ok(())
    }

    /// Every discovered skill, including ones disabled by overrides.
    pub fn enumerate_skills_with_source(&self) -> Vec<ParsedSkill> {
        self.read_state().all_skills.clone()
    }

    pub fn skills_catalog_prompt(&self) -> String {
        self.read_state().catalog_prompt.clone()
    }

    /// Catalog filtered for a queen phase.
    pub fn skills_catalog_prompt_for_phase(&self, phase: Option<&str>) -> String {
        let state = self.read_state();
        match (&state.catalog, phase) {
            (Some(catalog), Some(phase)) => catalog.to_prompt(Some(phase)),
            _ => state.catalog_prompt.clone(),
        }
    }

    pub fn protocols_prompt(&self) -> String {
        self.read_state().protocols_prompt.clone()
    }

    pub fn allowlisted_dirs(&self) -> Vec<String> {
        self.read_state().allowlisted_dirs.clone()
    }

    pub fn is_loaded(&self) -> bool {
        self.read_state().loaded
    }

    pub fn queen_overrides(&self) -> Option<Arc<Mutex<SkillOverrideStore>>> {
        self.read_state().queen_overrides.clone()
    }

    pub fn mutation_lock(&self) -> &Mutex<()> {
        &self.mutation_lock
    }

    pub fn catalog(&self) -> Option<Arc<SkillCatalog>> {
        self.read_state().catalog.clone()
    }

    pub fn default_manager(&self) -> Option<Arc<DefaultSkillManager>> {
        self.read_state().default_mgr.clone()
    }

    pub fn watched_dirs(&self) -> Vec<String> {
        self.read_state().watched_dirs.clone()
    }

    pub fn watched_files(&self) -> Vec<String> {
        self.read_state().watched_files.clone()
    }

    pub fn last_error(&self) -> Option<String> {
        self.read_state().last_error.clone()
    }

    /// Paths the hot-reload watcher should poll.
    pub fn watch_targets(&self) -> WatchTargets {
        let state = self.read_state();
        WatchTargets {
            dirs: state.watched_dirs.iter().map(PathBuf::from).collect(),
            files: state.watched_files.iter().map(PathBuf::from).collect(),
            names: vec!["SKILL.md".to_string()],
        }
    }

    /// Start the polling watcher for this manager's paths.
    pub fn start_watching(
        self: &Arc<Self>,
        interval: std::time::Duration,
        debounce: std::time::Duration,
    ) -> Option<Watcher> {
        let manager = Arc::clone(self);
        start_watcher(WatcherOptions {
            interval,
            debounce,
            targets: Box::new(move || manager.watch_targets()),
            reload: {
                let manager = Arc::clone(self);
                Box::new(move || manager.reload())
            },
        })
    }

    fn read_state(&self) -> std::sync::RwLockReadGuard<'_, ManagerState> {
        self.state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn write_state(&self) -> std::sync::RwLockWriteGuard<'_, ManagerState> {
        self.state
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

fn default_skills_dir(config: &SkillsManagerConfig) -> Option<PathBuf> {
    if let Some(dirs) = &config.bundled_dirs {
        return Some(dirs.default_skills.clone());
    }
    if let Some(home) = &config.hive_home {
        return bundled::ensure_bundled(&home.join("cache").join("skills").join("bundled"))
            .ok()
            .map(|dirs| dirs.default_skills);
    }
    None
}

/// Filter discovered skills per the queen override store.
///
/// 1. Tombstoned names drop out.
/// 2. `enabled=False` drops the skill.
/// 3. `enabled=True` keeps it (wins over the master switch and preset-off).
/// 4. Preset skills are off unless named in `default_preset_skills`.
/// 5. Otherwise `SkillsConfig::is_default_enabled` decides.
pub fn apply_manager_overrides(
    discovered: Vec<ParsedSkill>,
    skills_config: &SkillsConfig,
    queen_store: Option<&SkillOverrideStore>,
    default_preset_skills: &BTreeSet<String>,
) -> Vec<ParsedSkill> {
    let empty_tombstones = BTreeSet::new();
    let tombstones = queen_store
        .map(|store| &store.deleted_ui_skills)
        .unwrap_or(&empty_tombstones);

    let mut out = Vec::with_capacity(discovered.len());
    for skill in discovered {
        if tombstones.contains(&skill.name) {
            continue;
        }
        let mut explicit: Option<bool> = None;
        let mut master_disabled = false;
        if let Some(store) = queen_store {
            match store.get(&skill.name) {
                Some(entry) if entry.enabled.is_some() => explicit = entry.enabled,
                _ if store.all_defaults_disabled => master_disabled = true,
                _ => {}
            }
        }
        if explicit == Some(false) {
            continue;
        }
        if explicit == Some(true) {
            out.push(skill);
            continue;
        }
        if skill.source_scope == "preset" {
            if default_preset_skills.contains(&skill.name) {
                out.push(skill);
            }
            continue;
        }
        let default_enabled = skills_config.is_default_enabled(&skill.name);
        if master_disabled && default_enabled && skill.source_scope == "framework" {
            continue;
        }
        if default_enabled {
            out.push(skill);
        }
    }
    out
}

impl crate::live_reload::ReloadableSkillsManager for SkillsManager {
    fn reload(&self) -> Result<(), String> {
        SkillsManager::reload(self)
    }

    fn skills_catalog_prompt(&self) -> String {
        SkillsManager::skills_catalog_prompt(self)
    }

    fn mutation_lock(&self) -> &Mutex<()> {
        &self.mutation_lock
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::overrides::OverrideEntry;
    use std::fs;

    fn write_skill(base: &std::path::Path, name: &str, description: &str) -> PathBuf {
        let dir = base.join(name);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: {description}\n---\n\nInstructions.\n"),
        )
        .unwrap();
        dir
    }

    struct Isolated {
        _home: tempfile::TempDir,
        manager: Arc<SkillsManager>,
    }

    fn isolated(config: SkillsManagerConfig) -> Isolated {
        let home = tempfile::tempdir().unwrap();
        let bundled = bundled::ensure_bundled(&home.path().join("bundled")).unwrap();
        let mut config = config;
        config.home_dir = Some(home.path().join("user-home"));
        config.hive_home = Some(home.path().join(".hive"));
        config.project_root = None;
        config.skip_community_discovery = true;
        config.interactive = false;
        config.bundled_dirs = Some(bundled);
        let manager = Arc::new(SkillsManager::new(Some(config)));
        manager.load();
        Isolated {
            _home: home,
            manager,
        }
    }

    fn catalog_has(manager: &SkillsManager, name: &str) -> bool {
        manager
            .catalog()
            .is_some_and(|catalog| catalog.get(name).is_some())
    }

    fn enumerated_names(manager: &SkillsManager) -> Vec<String> {
        manager
            .enumerate_skills_with_source()
            .into_iter()
            .map(|skill| skill.name)
            .collect()
    }

    // Parity: tests/test_skill_overrides.py::TestSkillsManagerOverrides::test_override_disables_framework_default
    #[test]
    fn override_disables_framework_default() {
        let tmp = tempfile::tempdir().unwrap();
        let fake_fw = tmp.path().join("fake_framework");
        write_skill(&fake_fw, "hive.fake-protocol", "Fake default");

        let overrides_path = tmp.path().join("queen_overrides.json");
        let mut store = SkillOverrideStore::load(&overrides_path, "queen:q");
        store.upsert(
            "hive.fake-protocol",
            OverrideEntry {
                enabled: Some(false),
                ..OverrideEntry::default()
            },
        );
        store.save().unwrap();

        let isolated = isolated(SkillsManagerConfig {
            queen_id: Some("q".to_string()),
            queen_overrides_path: Some(overrides_path),
            extra_scope_dirs: vec![ExtraScope::new(fake_fw, "framework")],
            ..SkillsManagerConfig::default()
        });
        assert!(!catalog_has(&isolated.manager, "hive.fake-protocol"));
        assert!(enumerated_names(&isolated.manager).contains(&"hive.fake-protocol".to_string()));
    }

    // Parity: tests/test_skill_overrides.py::TestSkillsManagerOverrides::test_queen_disable_applies_to_colony_ui_skills
    #[test]
    fn queen_disable_applies_to_colony_ui_skills() {
        let tmp = tempfile::tempdir().unwrap();
        let colony_skills = tmp.path().join("colony_home/skills");
        write_skill(&colony_skills, "shared-skill", "desc");

        let overrides_path = tmp.path().join("queen_overrides.json");
        let mut store = SkillOverrideStore::load(&overrides_path, "queen:q");
        store.upsert(
            "shared-skill",
            OverrideEntry {
                enabled: Some(false),
                provenance: crate::overrides::Provenance::UserUiCreated,
                ..OverrideEntry::default()
            },
        );
        store.save().unwrap();

        let isolated = isolated(SkillsManagerConfig {
            queen_id: Some("q".to_string()),
            queen_overrides_path: Some(overrides_path),
            extra_scope_dirs: vec![ExtraScope::new(colony_skills, "colony_ui")],
            ..SkillsManagerConfig::default()
        });
        assert!(!catalog_has(&isolated.manager, "shared-skill"));
    }

    // Parity: tests/test_skill_overrides.py::TestSkillsManagerOverrides::test_preset_scope_is_off_by_default
    #[test]
    fn preset_scope_is_off_by_default() {
        let tmp = tempfile::tempdir().unwrap();
        let presets = tmp.path().join("fake_presets");
        write_skill(&presets, "hive.x-automation", "X capability pack");
        write_skill(&presets, "hive.browser-automation", "Browser pack");

        let isolated = isolated(SkillsManagerConfig {
            extra_scope_dirs: vec![ExtraScope::new(presets, "preset")],
            ..SkillsManagerConfig::default()
        });
        assert!(!catalog_has(&isolated.manager, "hive.x-automation"));
        assert!(!catalog_has(&isolated.manager, "hive.browser-automation"));
        let names = enumerated_names(&isolated.manager);
        assert!(names.contains(&"hive.x-automation".to_string()));
        assert!(names.contains(&"hive.browser-automation".to_string()));
    }

    // Parity: tests/test_skill_overrides.py::TestSkillsManagerOverrides::test_preset_skill_enabled_via_explicit_override
    #[test]
    fn preset_enabled_via_explicit_override() {
        let tmp = tempfile::tempdir().unwrap();
        let presets = tmp.path().join("fake_presets");
        write_skill(&presets, "hive.x-automation", "desc");
        let overrides_path = tmp.path().join("queen_overrides.json");
        let mut store = SkillOverrideStore::load(&overrides_path, "queen:q");
        store.upsert(
            "hive.x-automation",
            OverrideEntry {
                enabled: Some(true),
                provenance: crate::overrides::Provenance::Preset,
                ..OverrideEntry::default()
            },
        );
        store.save().unwrap();

        let isolated = isolated(SkillsManagerConfig {
            queen_id: Some("q".to_string()),
            queen_overrides_path: Some(overrides_path),
            extra_scope_dirs: vec![ExtraScope::new(presets, "preset")],
            ..SkillsManagerConfig::default()
        });
        assert!(catalog_has(&isolated.manager, "hive.x-automation"));
    }

    // Parity: tests/test_skill_overrides.py::TestSkillsManagerOverrides::test_role_default_preset_enabled_in_memory
    #[test]
    fn role_default_preset_enabled() {
        let tmp = tempfile::tempdir().unwrap();
        let presets = tmp.path().join("fake_presets");
        write_skill(&presets, "hive.linkedin-message-campaign", "campaign");
        write_skill(&presets, "hive.x-automation", "x pack");
        let mut defaults = BTreeSet::new();
        defaults.insert("hive.linkedin-message-campaign".to_string());

        let isolated = isolated(SkillsManagerConfig {
            queen_id: Some("queen_outbound".to_string()),
            default_preset_skills: defaults,
            extra_scope_dirs: vec![ExtraScope::new(presets, "preset")],
            ..SkillsManagerConfig::default()
        });
        assert!(catalog_has(
            &isolated.manager,
            "hive.linkedin-message-campaign"
        ));
        assert!(!catalog_has(&isolated.manager, "hive.x-automation"));
    }

    // Parity: tests/test_skill_overrides.py::TestSkillsManagerOverrides::test_role_default_preset_disabled_by_explicit_override
    #[test]
    fn role_default_preset_disabled_by_explicit_override() {
        let tmp = tempfile::tempdir().unwrap();
        let presets = tmp.path().join("fake_presets");
        write_skill(&presets, "hive.linkedin-message-campaign", "campaign");
        let overrides_path = tmp.path().join("queen_overrides.json");
        let mut store = SkillOverrideStore::load(&overrides_path, "queen:queen_outbound");
        store.upsert(
            "hive.linkedin-message-campaign",
            OverrideEntry {
                enabled: Some(false),
                provenance: crate::overrides::Provenance::Preset,
                ..OverrideEntry::default()
            },
        );
        store.save().unwrap();
        let mut defaults = BTreeSet::new();
        defaults.insert("hive.linkedin-message-campaign".to_string());

        let isolated = isolated(SkillsManagerConfig {
            queen_id: Some("queen_outbound".to_string()),
            queen_overrides_path: Some(overrides_path),
            default_preset_skills: defaults,
            extra_scope_dirs: vec![ExtraScope::new(presets, "preset")],
            ..SkillsManagerConfig::default()
        });
        assert!(!catalog_has(
            &isolated.manager,
            "hive.linkedin-message-campaign"
        ));
    }

    // Parity: tests/test_skill_overrides.py::TestSkillsManagerOverrides::test_reload_picks_up_store_change
    #[test]
    fn reload_picks_up_store_change() {
        let tmp = tempfile::tempdir().unwrap();
        let framework = tmp.path().join("fw");
        write_skill(&framework, "alpha", "desc");
        let overrides_path = tmp.path().join("queen.json");

        let isolated = isolated(SkillsManagerConfig {
            queen_id: Some("q".to_string()),
            queen_overrides_path: Some(overrides_path.clone()),
            extra_scope_dirs: vec![ExtraScope::new(framework, "framework")],
            ..SkillsManagerConfig::default()
        });
        assert!(catalog_has(&isolated.manager, "alpha"));

        let mut store = SkillOverrideStore::load(&overrides_path, "queen:q");
        store.upsert(
            "alpha",
            OverrideEntry {
                enabled: Some(false),
                ..OverrideEntry::default()
            },
        );
        store.save().unwrap();
        isolated.manager.reload().unwrap();
        assert!(!catalog_has(&isolated.manager, "alpha"));
    }

    // Parity: tests/test_skill_integration.py::TestEndToEndPipeline::test_discovery_to_catalog_to_prompt
    #[test]
    fn discovery_to_catalog_to_prompt() {
        let tmp = tempfile::tempdir().unwrap();
        write_skill(
            &tmp.path().join(".agents/skills"),
            "my-tool",
            "Tool for testing.",
        );
        let mut discovery = SkillDiscovery::new(DiscoveryConfig {
            project_root: Some(tmp.path().to_path_buf()),
            skip_user_scope: true,
            skip_framework_scope: true,
            ..DiscoveryConfig::new()
        });
        let skills = discovery.discover();
        assert_eq!(skills.len(), 1);
        let catalog = SkillCatalog::new(Some(skills));
        let prompt = catalog.to_prompt(None);
        assert!(prompt.contains("<name>my-tool</name>"));
        assert!(prompt.contains("<description>Tool for testing.</description>"));
    }

    // Parity: tests/test_skill_integration.py::TestEndToEndPipeline::test_defaults_plus_community_skills
    #[test]
    fn defaults_plus_community_skills() {
        let tmp = tempfile::tempdir().unwrap();
        write_skill(
            &tmp.path().join(".agents/skills"),
            "community-skill",
            "A community skill.",
        );
        let home = tempfile::tempdir().unwrap();
        let bundled = bundled::ensure_bundled(&home.path().join("bundled")).unwrap();
        let manager = Arc::new(SkillsManager::new(Some(SkillsManagerConfig {
            project_root: Some(tmp.path().to_path_buf()),
            home_dir: Some(home.path().to_path_buf()),
            hive_home: Some(home.path().join(".hive")),
            bundled_dirs: Some(bundled),
            interactive: false,
            ..SkillsManagerConfig::default()
        })));
        manager.load();
        assert!(catalog_has(&manager, "community-skill"));
        assert!(
            manager
                .skills_catalog_prompt()
                .contains("<available_skills>")
        );
        let default_mgr = manager.default_manager().unwrap();
        assert!(!default_mgr.active_skill_names().is_empty());
    }

    // Parity: manager.py::SkillsManager.reload — a changed SKILL.md reaches the
    // rendered prompt only after the reload.
    #[test]
    fn reload_refreshes_catalog_prompt() {
        let scope = tempfile::tempdir().unwrap();
        write_skill(scope.path(), "reload-demo", "first description");
        let isolated = isolated(SkillsManagerConfig {
            extra_scope_dirs: vec![ExtraScope::new(scope.path(), "queen_ui")],
            ..SkillsManagerConfig::default()
        });
        assert!(
            isolated
                .manager
                .skills_catalog_prompt()
                .contains("first description")
        );

        write_skill(scope.path(), "reload-demo", "second description");
        assert!(
            !isolated
                .manager
                .skills_catalog_prompt()
                .contains("second description")
        );
        isolated.manager.reload().unwrap();
        assert!(
            isolated
                .manager
                .skills_catalog_prompt()
                .contains("second description")
        );
    }

    // Parity-exempt: wiring test for the polling hot-reload loop — a watched
    // SKILL.md edit reaches the cached prompt through start_watching.
    #[test]
    fn manager_watcher_reloads_changed_catalog() {
        use std::time::{Duration, Instant};

        let scope = tempfile::tempdir().unwrap();
        write_skill(scope.path(), "watch-demo", "first description");
        let isolated = isolated(SkillsManagerConfig {
            extra_scope_dirs: vec![ExtraScope::new(scope.path(), "queen_ui")],
            ..SkillsManagerConfig::default()
        });
        let manager = Arc::clone(&isolated.manager);
        let mut watcher = manager
            .start_watching(Duration::from_millis(20), Duration::from_millis(20))
            .expect("watcher");

        write_skill(scope.path(), "watch-demo", "second description");
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut seen = false;
        while Instant::now() < deadline {
            if manager
                .skills_catalog_prompt()
                .contains("second description")
            {
                seen = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        watcher.stop();
        assert!(seen, "watcher did not reload the catalog");
    }

    // Parity: tests/test_skill_integration.py::TestEndToEndPipeline::test_config_disables_defaults_keeps_community
    #[test]
    fn config_disables_defaults_keeps_community() {
        let tmp = tempfile::tempdir().unwrap();
        write_skill(
            &tmp.path().join(".agents/skills"),
            "still-here",
            "Survives config.",
        );
        let mut discovery = SkillDiscovery::new(DiscoveryConfig {
            project_root: Some(tmp.path().to_path_buf()),
            skip_user_scope: true,
            skip_framework_scope: true,
            ..DiscoveryConfig::new()
        });
        let catalog = SkillCatalog::new(Some(discovery.discover()));

        let home = tempfile::tempdir().unwrap();
        let bundled = bundled::ensure_bundled(&home.path().join("bundled")).unwrap();
        let mut config = SkillsConfig::new();
        config.all_defaults_disabled = true;
        let mut default_mgr =
            DefaultSkillManager::with_skills_dir(Some(config), bundled.default_skills);
        default_mgr.load();

        let prompt = catalog.to_prompt(None);
        assert!(prompt.contains("<name>still-here</name>"));
        assert_eq!(default_mgr.build_protocols_prompt(), "");
    }

    // Parity-exempt: the manifest of default framework skills is discoverable
    // through the bundled tree in a bare manager.
    #[test]
    fn bare_manager_loads_framework_catalog() {
        let isolated = isolated(SkillsManagerConfig::default());
        assert!(catalog_has(&isolated.manager, "hive.writing-hive-skills"));
        assert!(catalog_has(&isolated.manager, "hive.pdf"));
        assert!(isolated.manager.is_loaded());
        assert_eq!(isolated.manager.last_error(), None);
    }

    #[test]
    fn from_precomputed_skips_discovery() {
        let manager = SkillsManager::from_precomputed("catalog", "protocols");
        assert_eq!(manager.skills_catalog_prompt(), "catalog");
        assert_eq!(manager.protocols_prompt(), "protocols");
        assert!(manager.is_loaded());
        assert!(manager.catalog().is_none());
    }

    #[test]
    fn watch_targets_include_scanned_and_override_paths() {
        let tmp = tempfile::tempdir().unwrap();
        let scope = tmp.path().join("scope");
        write_skill(&scope, "watched", "desc");
        let overrides_path = tmp.path().join("queen.json");
        let isolated = isolated(SkillsManagerConfig {
            queen_overrides_path: Some(overrides_path.clone()),
            extra_scope_dirs: vec![ExtraScope::new(&scope, "queen_ui")],
            ..SkillsManagerConfig::default()
        });
        let targets = isolated.manager.watch_targets();
        assert!(targets.dirs.iter().any(|dir| dir == &scope));
        assert!(targets.files.contains(&overrides_path));
    }
}
