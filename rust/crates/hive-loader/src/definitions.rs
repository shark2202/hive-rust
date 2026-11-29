//! Queen and worker definition loading.
//!
//! Trace: RT-23 (definition loading) consuming DATA-15's queen model surface.
//! Parity: `framework/agents/queen/queen_profiles.py` (profile YAML load and
//! validation) and the queen directory layout in `framework/config.py`
//! (`$HIVE_HOME/queens/<queen_id>/profile.yaml`). Worker definitions are loaded
//! by [`crate::AgentLoader::load`] / [`crate::load_worker_definition`].
//!
//! The profile schema itself lives in `hive-queen`; this module only wires the
//! on-disk locations the loader knows about.

use std::path::Path;

use hive_home::Home;
use hive_queen::{ProfileKind, QueenProfile};

use crate::error::LoaderResult;

/// Load and validate a materialized queen `profile.yaml`.
///
/// `ProfileKind::Persona` is the shape written to a queen directory (capability
/// defaults removed), which is what the loader reads at runtime.
pub fn load_queen_profile(path: impl AsRef<Path>) -> LoaderResult<QueenProfile> {
    Ok(QueenProfile::from_yaml_file(
        path.as_ref(),
        ProfileKind::Persona,
    )?)
}

/// Load `$HIVE_HOME/queens/<queen_id>/profile.yaml`.
pub fn load_queen_profile_in_home(home: &Home, queen_id: &str) -> LoaderResult<QueenProfile> {
    load_queen_profile(home.queen_profile_path(queen_id))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn loads_a_persona_profile_from_a_queen_directory() {
        let temp = tempfile::tempdir().unwrap();
        let home = Home::new(temp.path());
        let path = home.queen_profile_path("queen_growth");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(
            &path,
            "name: 增长女王\ntitle: Growth\ncore_traits: 果断、好奇\nskills: 数据分析\n",
        )
        .unwrap();
        let profile = load_queen_profile_in_home(&home, "queen_growth").unwrap();
        assert_eq!(profile.name, "增长女王");
        assert_eq!(profile.title, "Growth");
        assert_eq!(profile.core_traits, "果断、好奇");
    }

    #[test]
    fn missing_profile_is_an_io_error() {
        let temp = tempfile::tempdir().unwrap();
        let home = Home::new(temp.path());
        assert!(load_queen_profile_in_home(&home, "queen_missing").is_err());
    }

    #[test]
    fn malformed_profile_is_a_validation_error() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("profile.yaml");
        fs::write(&path, "name: [unterminated").unwrap();
        assert!(load_queen_profile(&path).is_err());
    }
}
