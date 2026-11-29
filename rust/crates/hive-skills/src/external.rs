//! External-agent skill roots (`configuration.json` → `external_skills`).
//!
//! Trace: DATA-07. Parity: `discovery.py`'s `external_skills` loop and the Go
//! port's `external.go`. Python expands `$VARS` then `~` before checking the
//! directory.

use std::path::{Path, PathBuf};

use crate::discovery::{DiscoveryConfig, SkillDiscovery};

/// Python `os.path.expandvars()` for `$NAME` and `${NAME}`.
///
/// Unknown variables are left untouched, as upstream does.
pub fn expand_vars(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let chars: Vec<char> = raw.chars().collect();
    let mut index = 0;
    while index < chars.len() {
        if chars[index] != '$' {
            out.push(chars[index]);
            index += 1;
            continue;
        }
        if chars.get(index + 1) == Some(&'{') {
            let rest = &chars[index + 2..];
            if let Some(end) = rest.iter().position(|ch| *ch == '}') {
                let name: String = rest[..end].iter().collect();
                match std::env::var(&name) {
                    Ok(value) => out.push_str(&value),
                    Err(_) => {
                        out.push('$');
                        out.push('{');
                        out.push_str(&name);
                        out.push('}');
                    }
                }
                index += 2 + end + 1;
                continue;
            }
            out.push('$');
            index += 1;
            continue;
        }
        let mut end = index + 1;
        while end < chars.len() && (chars[end].is_ascii_alphanumeric() || chars[end] == '_') {
            end += 1;
        }
        if end == index + 1 {
            out.push('$');
            index += 1;
            continue;
        }
        let name: String = chars[index + 1..end].iter().collect();
        match std::env::var(&name) {
            Ok(value) => out.push_str(&value),
            Err(_) => out.push_str(&chars[index..end].iter().collect::<String>()),
        }
        index = end;
    }
    out
}

/// Expand `$VARS` and `~`, then return the path (upstream `Path.expanduser`).
pub fn expand_external_path(raw: &str) -> Result<PathBuf, String> {
    let expanded = expand_vars(raw);
    hive_home::expand_user(&expanded).map_err(|_| "Could not determine home directory.".to_string())
}

/// Normalized absolute path used by the UI to compare external roots.
pub fn normalize_external_path(raw: &str) -> String {
    let Ok(expanded) = expand_external_path(raw) else {
        return raw.to_string();
    };
    let absolute = if expanded.is_absolute() {
        expanded
    } else {
        match std::env::current_dir() {
            Ok(cwd) => cwd.join(expanded),
            Err(_) => return raw.to_string(),
        }
    };
    let resolved = std::fs::canonicalize(&absolute).unwrap_or(absolute);
    resolved.to_string_lossy().into_owned()
}

/// Number of skills an external root contributes (Go `CountExternalSkills`).
pub fn count_external_skills(dir: &Path) -> usize {
    let discovery = SkillDiscovery::new(DiscoveryConfig::default());
    discovery.scan_scope(dir, "user").len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn expand_vars_forms() {
        let path = std::env::var("PATH").expect("PATH is set in the test environment");
        assert_eq!(expand_vars("a/$PATH/b"), format!("a/{path}/b"));
        assert_eq!(expand_vars("a/${PATH}/b"), format!("a/{path}/b"));
        assert_eq!(
            expand_vars("$HIVE_SKILLS_DEFINITELY_UNSET_VARIABLE"),
            "$HIVE_SKILLS_DEFINITELY_UNSET_VARIABLE"
        );
        assert_eq!(expand_vars("plain"), "plain");
        assert_eq!(expand_vars("$"), "$");
    }

    #[test]
    fn normalize_makes_absolute() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("skill-root");
        fs::create_dir_all(&path).unwrap();
        assert_eq!(
            normalize_external_path(path.to_str().unwrap()),
            path.canonicalize().unwrap().to_string_lossy()
        );
    }

    #[test]
    fn count_counts_parseable_skills() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["one", "two"] {
            let skill_dir = dir.path().join(name);
            fs::create_dir_all(&skill_dir).unwrap();
            fs::write(
                skill_dir.join("SKILL.md"),
                format!("---\nname: {name}\ndescription: d\n---\n\nBody.\n"),
            )
            .unwrap();
        }
        assert_eq!(count_external_skills(dir.path()), 2);
    }
}
