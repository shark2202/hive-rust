//! On-disk queen profile store: catalog union, lazy materialization, CRUD.
//!
//! Trace: RT-10. Parity: `framework/agents/queen/queen_profiles.py`
//! (`DEFAULT_QUEENS`, `_load_default_queens`, `list_queens`,
//! `load_queen_profile`, `update_queen_profile`,
//! `_materialize_default_queen`, `create_queen_profile`, `removed_queen_ids`,
//! `set_queen_removed`, `_current_title`).
//! Reference: `go_hive/go-hive/internal/queen` (`profile_store.go`).
//!
//! R-016: every queen id reaching the filesystem is validated with
//! [`hive_types::QueenId`] / [`crate::profile::is_valid_queen_id`] first.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::QueenResult;
use crate::error::QueenError;
use crate::profile::{
    DEFAULT_QUEEN_IDS, ProfileKind, QueenProfile, is_valid_queen_id, slugify_queen_id,
};

/// The shipped catalog, keyed by queen id.
///
/// Parity: `queen_profiles.py::DEFAULT_QUEENS` (a mapping loaded from
/// `queen_defaults/*.yaml`). Callers load the directory once and reuse it;
/// the crate does not embed the persona text.
#[derive(Clone, Debug, Default)]
pub struct DefaultQueens {
    profiles: BTreeMap<String, QueenProfile>,
}

impl DefaultQueens {
    /// An empty catalog (tests, or a build without bundled personas).
    pub fn empty() -> Self {
        Self::default()
    }

    /// Load every `*.yaml` in `dir`, validating each as a default profile.
    ///
    /// Upstream logs and skips unreadable entries; this strict constructor
    /// surfaces the first bad file so a broken catalog cannot ship silently.
    pub fn from_dir(dir: &Path) -> QueenResult<Self> {
        let mut profiles = BTreeMap::new();
        let mut paths: Vec<PathBuf> = fs::read_dir(dir)?
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("yaml"))
            .collect();
        paths.sort();
        for path in paths {
            let Some(id) = path.file_stem().and_then(|stem| stem.to_str()) else {
                continue;
            };
            let profile = QueenProfile::from_yaml_file(&path, ProfileKind::Default)?;
            profiles.insert(id.to_string(), profile);
        }
        Ok(Self { profiles })
    }

    /// The shipped personas, embedded at compile time.
    ///
    /// The same `queen_defaults/*.yaml` files the Python package ships; both
    /// the CLI and the server must see the same 13 built-in queens.
    pub fn bundled() -> QueenResult<Self> {
        const BUNDLED: &[(&str, &str)] = &[
            (
                "queen_brand_design",
                include_str!("../defaults/queen_brand_design.yaml"),
            ),
            (
                "queen_content_creation",
                include_str!("../defaults/queen_content_creation.yaml"),
            ),
            (
                "queen_finance_fundraising",
                include_str!("../defaults/queen_finance_fundraising.yaml"),
            ),
            (
                "queen_growth",
                include_str!("../defaults/queen_growth.yaml"),
            ),
            (
                "queen_lead_gen",
                include_str!("../defaults/queen_lead_gen.yaml"),
            ),
            ("queen_legal", include_str!("../defaults/queen_legal.yaml")),
            (
                "queen_market_research",
                include_str!("../defaults/queen_market_research.yaml"),
            ),
            (
                "queen_operations",
                include_str!("../defaults/queen_operations.yaml"),
            ),
            (
                "queen_outbound",
                include_str!("../defaults/queen_outbound.yaml"),
            ),
            (
                "queen_product_strategy",
                include_str!("../defaults/queen_product_strategy.yaml"),
            ),
            ("queen_sales", include_str!("../defaults/queen_sales.yaml")),
            (
                "queen_talent",
                include_str!("../defaults/queen_talent.yaml"),
            ),
            (
                "queen_technology",
                include_str!("../defaults/queen_technology.yaml"),
            ),
        ];
        let mut profiles = BTreeMap::new();
        for (id, yaml) in BUNDLED {
            profiles.insert(
                (*id).to_string(),
                QueenProfile::from_yaml_str(yaml, ProfileKind::Default)?,
            );
        }
        Ok(Self { profiles })
    }

    /// Build from already-parsed profiles (tests, embedded resources).
    pub fn from_profiles<I>(entries: I) -> Self
    where
        I: IntoIterator<Item = (String, QueenProfile)>,
    {
        Self {
            profiles: entries.into_iter().collect(),
        }
    }

    pub fn get(&self, id: &str) -> Option<&QueenProfile> {
        self.profiles.get(id)
    }

    pub fn contains(&self, id: &str) -> bool {
        self.profiles.contains_key(id)
    }

    pub fn len(&self) -> usize {
        self.profiles.len()
    }

    pub fn is_empty(&self) -> bool {
        self.profiles.is_empty()
    }

    /// Ids in catalog order (sorted).
    pub fn ids(&self) -> Vec<String> {
        self.profiles.keys().cloned().collect()
    }

    /// Persona-only form of a default entry.
    ///
    /// Parity: `queen_profiles.py::default_profile_persona`.
    pub fn default_profile_persona(&self, id: &str) -> Option<QueenProfile> {
        self.profiles.get(id).map(QueenProfile::persona_only)
    }

    /// Role-default MCP tool categories for a default queen.
    pub fn default_tools_for(&self, id: &str) -> Option<Vec<String>> {
        self.profiles.get(id).and_then(QueenProfile::default_tools)
    }

    /// Preset skills on by default for a default queen.
    pub fn default_skills_for(&self, id: &str) -> BTreeSet<String> {
        self.profiles
            .get(id)
            .map(QueenProfile::default_preset_skills)
            .unwrap_or_default()
    }
}

/// One row of the queen catalog (`list_queens`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct QueenCatalogEntry {
    pub id: String,
    pub name: String,
    pub title: String,
    pub has_avatar: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub custom: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub portrait: Option<serde_json::Value>,
}

/// `queens/catalog.json`: the queens the user removed from the catalog.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct QueenCatalog {
    #[serde(default)]
    pub removed: Vec<String>,
}

pub const CATALOG_FILE: &str = "catalog.json";

/// The queens directory (`HIVE_HOME/queens`).
pub fn queens_dir(home: &hive_home::Home) -> PathBuf {
    home.queens_dir()
}

/// `queens/<id>/profile.yaml`.
pub fn profile_path(home: &hive_home::Home, queen_id: &str) -> PathBuf {
    home.queen_profile_path(queen_id)
}

fn read_catalog(home: &hive_home::Home) -> QueenCatalog {
    let Ok(bytes) = fs::read(home.queens_dir().join(CATALOG_FILE)) else {
        return QueenCatalog::default();
    };
    serde_json::from_slice::<QueenCatalog>(&bytes).unwrap_or_default()
}

/// The ids the user removed from the catalog.
///
/// Parity: `queen_profiles.py::removed_queen_ids`.
pub fn removed_queen_ids(home: &hive_home::Home) -> BTreeSet<String> {
    read_catalog(home)
        .removed
        .into_iter()
        .filter(|id| !id.is_empty())
        .collect()
}

/// Take a queen out of the catalog, or put her back.
///
/// Parity: `queen_profiles.py::set_queen_removed`. Raises `NotFound` for an id
/// Hive does not know (neither a default nor an on-disk profile).
pub fn set_queen_removed(
    home: &hive_home::Home,
    defaults: &DefaultQueens,
    queen_id: &str,
    removed: bool,
) -> QueenResult<()> {
    if !is_valid_queen_id(queen_id) {
        return Err(QueenError::invalid_profile(format!(
            "invalid queen_id {queen_id:?}"
        )));
    }
    if !defaults.contains(queen_id) && !profile_path(home, queen_id).exists() {
        return Err(QueenError::not_found(queen_id));
    }
    let mut ids = removed_queen_ids(home);
    if removed {
        ids.insert(queen_id.to_string());
    } else {
        ids.remove(queen_id);
    }
    let catalog = QueenCatalog {
        removed: ids.into_iter().collect(),
    };
    let mut data = serde_json::to_vec_pretty(&catalog)?;
    data.push(b'\n');
    hive_foundation::atomicfs::write_file(&home.queens_dir().join(CATALOG_FILE), &data, None)?;
    Ok(())
}

/// Apply the narrow retired-title cache invalidation.
///
/// Parity: `queen_profiles.py::_current_title`. Only an exact retired default
/// is replaced; a title the user chose survives untouched.
pub fn current_title(queen_id: &str, on_disk_title: &str, defaults: &DefaultQueens) -> String {
    let retired: &[&str] = match queen_id {
        "queen_sales" => &["Head of Sales"],
        _ => &[],
    };
    if !retired.contains(&on_disk_title) {
        return on_disk_title.to_string();
    }
    defaults
        .get(queen_id)
        .map(|profile| profile.title.clone())
        .filter(|title| !title.is_empty())
        .unwrap_or_else(|| on_disk_title.to_string())
}

fn has_avatar(home: &hive_home::Home, queen_id: &str) -> bool {
    let dir = home.queen_dir(queen_id);
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    entries.flatten().any(|entry| {
        entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.starts_with("avatar."))
    })
}

/// Materialize a default queen's persona at `queens/<id>/profile.yaml`.
///
/// Parity: `queen_profiles.py::_materialize_default_queen`. Returns `None`
/// when `queen_id` is not a known default.
pub fn materialize_default_queen(
    home: &hive_home::Home,
    defaults: &DefaultQueens,
    queen_id: &str,
) -> QueenResult<Option<PathBuf>> {
    if !is_valid_queen_id(queen_id) {
        return Err(QueenError::invalid_profile(format!(
            "invalid queen_id {queen_id:?}"
        )));
    }
    let Some(persona) = defaults.default_profile_persona(queen_id) else {
        return Ok(None);
    };
    let path = profile_path(home, queen_id);
    let text = persona.to_yaml_string()?;
    hive_foundation::atomicfs::write_file(&path, text.as_bytes(), None)?;
    Ok(Some(path))
}

/// Load a queen's profile, materializing the default lazily.
///
/// Parity: `queen_profiles.py::load_queen_profile`.
pub fn load_queen_profile(
    home: &hive_home::Home,
    defaults: &DefaultQueens,
    queen_id: &str,
) -> QueenResult<QueenProfile> {
    if !is_valid_queen_id(queen_id) {
        return Err(QueenError::invalid_profile(format!(
            "invalid queen_id {queen_id:?}"
        )));
    }
    let mut path = profile_path(home, queen_id);
    if !path.exists() {
        match materialize_default_queen(home, defaults, queen_id)? {
            Some(materialized) => path = materialized,
            None => {
                return Err(QueenError::not_found(format!(
                    "Queen profile not found: {queen_id}"
                )));
            }
        }
    }
    let mut profile = QueenProfile::from_yaml_file(&path, ProfileKind::Persona)?;
    profile.title = current_title(queen_id, &profile.title, defaults);
    Ok(profile)
}

/// Merge partial updates into a queen profile and persist it atomically.
///
/// Parity: `queen_profiles.py::update_queen_profile`: a shallow merge at the
/// top level, except that when both the existing and the new value for a key
/// are objects their fields are merged one level (`data[key].update(value)`;
/// nested objects inside that value are replaced, not recursively merged).
/// A missing profile is materialized from the default first. Returns the full
/// merged document (upstream returns the dict it wrote).
///
/// R-016: the profile is written through the atomic-file helper, so a
/// concurrent reader never sees a torn `profile.yaml`.
pub fn update_queen_profile(
    home: &hive_home::Home,
    defaults: &DefaultQueens,
    queen_id: &str,
    updates: &Map<String, Value>,
) -> QueenResult<Value> {
    if !is_valid_queen_id(queen_id) {
        return Err(QueenError::invalid_profile(format!(
            "invalid queen_id {queen_id:?}"
        )));
    }
    let mut path = profile_path(home, queen_id);
    if !path.exists() {
        match materialize_default_queen(home, defaults, queen_id)? {
            Some(materialized) => path = materialized,
            None => {
                return Err(QueenError::not_found(format!(
                    "Queen profile not found: {queen_id}"
                )));
            }
        }
    }

    let text = fs::read_to_string(&path)?;
    let yaml: serde_yaml::Value = serde_yaml::from_str(&text)?;
    let value = serde_json::to_value(&yaml)?;
    let mut data = match value {
        Value::Object(map) => map,
        _ => {
            return Err(QueenError::message(
                "queen profile is not a mapping; cannot update",
            ));
        }
    };

    for (key, update) in updates {
        if let Value::Object(update_map) = update
            && let Some(Value::Object(existing_map)) = data.get_mut(key)
        {
            // Python's `data[key].update(value)`: one level, keys overwritten.
            for (inner_key, inner_value) in update_map {
                existing_map.insert(inner_key.clone(), inner_value.clone());
            }
            continue;
        }
        data.insert(key.clone(), update.clone());
    }

    let merged = Value::Object(data);
    let text = serde_yaml::to_string(&merged)?;
    hive_foundation::atomicfs::write_file(&path, text.as_bytes(), None)?;
    Ok(merged)
}

/// The queen catalog: defaults union on-disk profiles, less removed ids.
///
/// Parity: `queen_profiles.py::list_queens` / `_known_queens`.
pub fn list_queens(
    home: &hive_home::Home,
    defaults: &DefaultQueens,
) -> QueenResult<Vec<QueenCatalogEntry>> {
    let removed = removed_queen_ids(home);
    let mut results: BTreeMap<String, QueenCatalogEntry> = BTreeMap::new();

    for id in DEFAULT_QUEEN_IDS {
        let Some(profile) = defaults.get(id) else {
            continue;
        };
        results.insert(
            id.to_string(),
            QueenCatalogEntry {
                id: id.to_string(),
                name: profile.name.clone(),
                title: profile.title.clone(),
                has_avatar: has_avatar(home, id),
                custom: false,
                portrait: portrait_json(profile),
            },
        );
    }

    if let Ok(entries) = fs::read_dir(home.queens_dir()) {
        let mut profile_paths: Vec<PathBuf> = entries
            .flatten()
            .map(|entry| entry.path().join("profile.yaml"))
            .filter(|path| path.is_file())
            .collect();
        profile_paths.sort();
        for path in profile_paths {
            let Some(queen_id) = path
                .parent()
                .and_then(|parent| parent.file_name())
                .and_then(|name| name.to_str())
                .map(str::to_string)
            else {
                continue;
            };
            if !is_valid_queen_id(&queen_id) {
                continue;
            }
            let Ok(mut profile) = QueenProfile::from_yaml_file(&path, ProfileKind::Persona) else {
                continue;
            };
            profile.title = current_title(&queen_id, &profile.title, defaults);
            results.insert(
                queen_id.clone(),
                QueenCatalogEntry {
                    id: queen_id.clone(),
                    name: profile.name.clone(),
                    title: profile.title.clone(),
                    has_avatar: has_avatar(home, &queen_id),
                    custom: !defaults.contains(&queen_id),
                    portrait: portrait_json(&profile),
                },
            );
        }
    }

    Ok(results
        .into_values()
        .filter(|entry| !removed.contains(&entry.id))
        .collect())
}

fn portrait_json(profile: &QueenProfile) -> Option<serde_json::Value> {
    let portrait = profile.portrait.as_ref()?;
    serde_json::to_value(portrait).ok()
}

/// Create a brand-new custom queen from scratch.
///
/// Parity: `queen_profiles.py::create_queen_profile`. Raises `InvalidProfile`
/// for a missing name or malformed id, `AlreadyExists` when the id is taken.
pub fn create_queen_profile(
    home: &hive_home::Home,
    defaults: &DefaultQueens,
    name: &str,
    title: &str,
    persona: &str,
    queen_id: &str,
) -> QueenResult<QueenCatalogEntry> {
    let name = name.trim();
    if name.is_empty() {
        return Err(QueenError::invalid_argument("name is required"));
    }
    let requested = queen_id.trim();
    let id = if requested.is_empty() {
        slugify_queen_id(name)
    } else {
        requested.to_string()
    };
    if !is_valid_queen_id(&id) {
        return Err(QueenError::invalid_profile(
            "queen_id must match [a-z0-9][a-z0-9_-]{0,62} (lowercase slug)",
        ));
    }
    if defaults.contains(&id) || profile_path(home, &id).exists() {
        return Err(QueenError::AlreadyExists(id));
    }
    let title = title.trim();
    let mut profile = QueenProfile {
        name: name.to_string(),
        title: title.to_string(),
        ..QueenProfile::default()
    };
    let persona = persona.trim();
    if !persona.is_empty() {
        profile.core_traits = persona.to_string();
    }
    // A from-scratch queen is the persona shape only.
    profile.validate(ProfileKind::Persona)?;
    let text = profile.to_yaml_string()?;
    hive_foundation::atomicfs::write_file(&profile_path(home, &id), text.as_bytes(), None)?;
    Ok(QueenCatalogEntry {
        id,
        name: name.to_string(),
        title: title.to_string(),
        has_avatar: false,
        custom: true,
        portrait: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn profile_yaml(name: &str, title: &str, core: &str) -> String {
        format!(
            "name: {name}\ntitle: {title}\ncore_traits: {core}\n\
             hidden_background:\n  past_wound: w\n  deep_motive: m\n  behavioral_mapping: b\n\
             behavior_triggers:\n  - trigger: t\n    reaction: r\n\
             world_lore:\n  habitat: h\n  lexicon: l\n\
             examples:\n  - user: u\n    internal: i\n    response: r\n\
             portrait:\n  cut: cut\n  face: face\n  hair: hair\n  skin: skin\n\
             default_tool_categories: [files]\ndefault_preset_skills: []\n"
        )
    }

    fn defaults_with_one() -> DefaultQueens {
        let profile = QueenProfile::from_yaml_str(
            &profile_yaml("Alice", "Head of Growth", "grows"),
            ProfileKind::Default,
        )
        .unwrap();
        DefaultQueens::from_profiles([("queen_growth".to_string(), profile)])
    }

    fn home(dir: &tempfile::TempDir) -> hive_home::Home {
        hive_home::Home::new(dir.path().join("home"))
    }

    #[test]
    fn bundled_defaults_are_the_shipped_thirteen() {
        let defaults = DefaultQueens::bundled().unwrap();
        assert_eq!(defaults.len(), 13);
        assert!(defaults.contains("queen_growth"));
        assert!(defaults.contains("queen_technology"));
    }

    #[test]
    fn from_dir_loads_sorted_profiles() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join("queen_growth.yaml"),
            profile_yaml("Alice", "Head of Growth", "grows"),
        )
        .unwrap();
        fs::write(
            dir.path().join("queen_sales.yaml"),
            profile_yaml("Bob", "Head of RevOps", "sells"),
        )
        .unwrap();
        let defaults = DefaultQueens::from_dir(dir.path()).unwrap();
        assert_eq!(defaults.ids(), vec!["queen_growth", "queen_sales"]);
        assert_eq!(
            defaults.default_tools_for("queen_growth"),
            Some(vec!["files".into()])
        );
        assert!(defaults.default_skills_for("queen_growth").is_empty());
    }

    #[test]
    fn from_dir_rejects_an_invalid_default_file() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("queen_growth.yaml"), "name: Alice\n").unwrap();
        assert!(DefaultQueens::from_dir(dir.path()).is_err());
    }

    #[test]
    fn load_materializes_default_persona_once() {
        let dir = tempfile::tempdir().unwrap();
        let home = home(&dir);
        let defaults = defaults_with_one();
        let profile = load_queen_profile(&home, &defaults, "queen_growth").unwrap();
        assert_eq!(profile.name, "Alice");
        let path = profile_path(&home, "queen_growth");
        assert!(path.exists());
        let written = fs::read_to_string(&path).unwrap();
        assert!(!written.contains("default_tool_categories"));
        let raw: serde_yaml::Value = serde_yaml::from_str(&written).unwrap();
        assert!(
            !raw.as_mapping()
                .unwrap()
                .contains_key("default_preset_skills")
        );
    }

    #[test]
    fn unknown_queen_is_not_found() {
        let dir = tempfile::tempdir().unwrap();
        let error =
            load_queen_profile(&home(&dir), &DefaultQueens::empty(), "queen_nope").unwrap_err();
        assert!(
            error
                .to_string()
                .contains("Queen profile not found: queen_nope")
        );
    }

    #[test]
    fn traversal_ids_are_rejected_before_io() {
        let dir = tempfile::tempdir().unwrap();
        let error = load_queen_profile(&home(&dir), &DefaultQueens::empty(), "../etc").unwrap_err();
        assert!(error.to_string().contains("invalid queen_id"));
    }

    #[test]
    fn catalog_union_and_removed_filter() {
        let dir = tempfile::tempdir().unwrap();
        let home = home(&dir);
        let defaults = defaults_with_one();
        let custom =
            create_queen_profile(&home, &defaults, "Carol", "Advisor", "advises", "").unwrap();
        assert_eq!(custom.id, "queen_carol");
        let entries = list_queens(&home, &defaults).unwrap();
        let ids: Vec<&str> = entries.iter().map(|entry| entry.id.as_str()).collect();
        assert_eq!(ids, vec!["queen_carol", "queen_growth"]);
        assert!(entries[0].custom);
        assert!(!entries[1].custom);

        set_queen_removed(&home, &defaults, "queen_carol", true).unwrap();
        let entries = list_queens(&home, &defaults).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].id, "queen_growth");

        set_queen_removed(&home, &defaults, "queen_carol", false).unwrap();
        assert_eq!(list_queens(&home, &defaults).unwrap().len(), 2);
    }

    #[test]
    fn removing_unknown_queen_fails() {
        let dir = tempfile::tempdir().unwrap();
        let error = set_queen_removed(&home(&dir), &DefaultQueens::empty(), "queen_nope", true)
            .unwrap_err();
        assert!(matches!(error, QueenError::NotFound(_)));
    }

    #[test]
    fn current_title_only_replaces_retired_default() {
        let defaults = DefaultQueens::from_profiles([(
            "queen_sales".to_string(),
            QueenProfile {
                name: "Bob".into(),
                title: "Head of RevOps".into(),
                ..QueenProfile::default()
            },
        )]);
        assert_eq!(
            current_title("queen_sales", "Head of Sales", &defaults),
            "Head of RevOps"
        );
        assert_eq!(
            current_title("queen_sales", "VP Revenue", &defaults),
            "VP Revenue"
        );
        assert_eq!(
            current_title("queen_growth", "anything", &defaults),
            "anything"
        );
    }

    #[test]
    fn create_rejects_duplicate_and_bad_id() {
        let dir = tempfile::tempdir().unwrap();
        let home = home(&dir);
        let defaults = defaults_with_one();
        let error =
            create_queen_profile(&home, &defaults, "Dup", "", "", "queen_growth").unwrap_err();
        assert!(matches!(error, QueenError::AlreadyExists(_)));
        let error =
            create_queen_profile(&home, &defaults, "Bad", "", "", "Queen Growth").unwrap_err();
        assert!(error.to_string().contains("queen_id must match"));
        let error = create_queen_profile(&home, &defaults, "   ", "", "", "").unwrap_err();
        assert!(error.to_string().contains("name is required"));
    }

    #[test]
    fn avatar_detection_uses_avatar_star() {
        let dir = tempfile::tempdir().unwrap();
        let home = home(&dir);
        let queen_dir = home.queen_dir("queen_growth");
        fs::create_dir_all(&queen_dir).unwrap();
        fs::write(queen_dir.join("avatar.png"), b"x").unwrap();
        assert!(has_avatar(&home, "queen_growth"));
        assert!(!has_avatar(&home, "queen_sales"));
    }

    #[test]
    fn list_includes_portrait_when_present() {
        let dir = tempfile::tempdir().unwrap();
        let home = home(&dir);
        let defaults = defaults_with_one();
        let entries = list_queens(&home, &defaults).unwrap();
        assert_eq!(entries[0].portrait.as_ref().unwrap()["cut"], json!("cut"));
    }

    #[test]
    fn update_merges_shallow_and_deep_merges_objects() {
        let dir = tempfile::tempdir().unwrap();
        let home = home(&dir);
        let defaults = defaults_with_one();
        // Materialize the default first, like the runtime does at boot.
        load_queen_profile(&home, &defaults, "queen_growth").unwrap();

        let updates = json!({
            "title": "Head of Platform",
            "world_lore": {"lexicon": "new lexicon"},
            "portrait": {"cut": "long"}
        });
        let merged = update_queen_profile(
            &home,
            &defaults,
            "queen_growth",
            updates.as_object().unwrap(),
        )
        .unwrap();
        assert_eq!(merged["title"], "Head of Platform");
        // Object values merge one level: siblings survive.
        assert_eq!(merged["world_lore"]["habitat"], "h");
        assert_eq!(merged["world_lore"]["lexicon"], "new lexicon");
        assert_eq!(merged["portrait"]["face"], "face");
        assert_eq!(merged["portrait"]["cut"], "long");

        // Persisted through YAML and readable by the normal loader.
        let profile = load_queen_profile(&home, &defaults, "queen_growth").unwrap();
        assert_eq!(profile.title, "Head of Platform");
        assert_eq!(
            profile.world_lore.as_ref().unwrap().habitat.as_deref(),
            Some("h")
        );
        assert_eq!(
            profile.portrait.as_ref().unwrap().cut.as_deref(),
            Some("long")
        );
    }

    #[test]
    fn update_replaces_when_types_differ_and_adds_new_keys() {
        let dir = tempfile::tempdir().unwrap();
        let home = home(&dir);
        let defaults = defaults_with_one();
        load_queen_profile(&home, &defaults, "queen_growth").unwrap();

        // Existing skills is a string; an object update replaces it rather
        // than merging (Python's isinstance(new, dict) and isinstance(old, dict)).
        let updates = json!({
            "skills": {"nested": "value"},
            "world_lore": "flat replacement",
            "brand_new": 7
        });
        let merged = update_queen_profile(
            &home,
            &defaults,
            "queen_growth",
            updates.as_object().unwrap(),
        )
        .unwrap();
        assert_eq!(merged["skills"]["nested"], "value");
        assert_eq!(merged["world_lore"], "flat replacement");
        assert_eq!(merged["brand_new"], 7);

        // Raw YAML on disk carries the same values.
        let raw: serde_yaml::Value =
            serde_yaml::from_str(&fs::read_to_string(profile_path(&home, "queen_growth")).unwrap())
                .unwrap();
        let json = serde_json::to_value(raw).unwrap();
        assert_eq!(json["brand_new"], 7);
    }

    #[test]
    fn update_materializes_default_when_missing() {
        let dir = tempfile::tempdir().unwrap();
        let home = home(&dir);
        let defaults = defaults_with_one();
        let updates = json!({"title": "Fresh title"});
        let merged = update_queen_profile(
            &home,
            &defaults,
            "queen_growth",
            updates.as_object().unwrap(),
        )
        .unwrap();
        assert_eq!(merged["name"], "Alice");
        assert_eq!(merged["title"], "Fresh title");
        assert!(profile_path(&home, "queen_growth").exists());
    }

    #[test]
    fn update_rejects_unknown_traversal_and_non_mapping() {
        let dir = tempfile::tempdir().unwrap();
        let home = home(&dir);
        let defaults = defaults_with_one();
        let empty = Map::new();
        let error =
            update_queen_profile(&home, &DefaultQueens::empty(), "queen_nope", &empty).unwrap_err();
        assert!(matches!(error, QueenError::NotFound(_)));
        let error = update_queen_profile(&home, &defaults, "../etc", &empty).unwrap_err();
        assert!(error.to_string().contains("invalid queen_id"));

        let path = profile_path(&home, "queen_growth");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "- not\n- a mapping\n").unwrap();
        let error = update_queen_profile(&home, &defaults, "queen_growth", &empty).unwrap_err();
        assert!(error.to_string().contains("not a mapping"));
    }
}
