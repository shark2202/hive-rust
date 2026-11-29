//! Skill install, remove and fork operations (upstream `installer.py`).
//!
//! Trace: DATA-07. `install_from_git` clones with `--depth=1` into a temp
//! directory and copies the skill folder; `remove_skill` deletes an installed
//! skill; `fork_skill` copies a skill under a new name and rewrites its
//! frontmatter.
//!
//! R-016: caller-controlled skill names, clone subdirectories and git URLs are
//! confined/validated before reaching the filesystem or a subprocess.
//! `git clone` receives `--` so a URL or ref beginning with `-` cannot be
//! parsed as an option.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use serde_json::{Map, Value};
use serde_yaml::Value as YamlValue;

use crate::discovery::is_inside;
use crate::errors::{SkillError, SkillErrorCode};
use crate::models::ParsedSkill;
use crate::pyutil::py_str_json;

pub const CLONE_TIMEOUT: Duration = Duration::from_secs(60);

pub const INSTALL_NOTICE: &str = "─────────────────────────────────────────────────────────────
  Security Notice: Installing Third-Party Skills
─────────────────────────────────────────────────────────────
  Skills are instructions executed by AI agents. A malicious
  skill can manipulate agent behavior, exfiltrate data, or
  cause unintended actions.

  Only install skills from sources you trust. Review the
  SKILL.md before running it in a production environment.

  This notice is shown once. Use 'hive skill doctor' to audit
  installed skills at any time.
─────────────────────────────────────────────────────────────
";

/// Injection points for tests and hosts without a real `git`.
pub type LookPathFn = Box<dyn Fn() -> bool>;
pub type CloneShallowFn = Box<dyn Fn(&str, &Path, &str) -> Result<(), SkillError>>;
pub type MakeTempDirFn = Box<dyn Fn() -> io::Result<PathBuf>>;
pub type RemoveAllFn = Box<dyn Fn(&Path) -> io::Result<()>>;

/// Injection points for tests and hosts without a real `git`.
#[derive(Default)]
pub struct InstallHooks {
    pub look_path: Option<LookPathFn>,
    pub clone_shallow: Option<CloneShallowFn>,
    pub make_temp_dir: Option<MakeTempDirFn>,
    pub remove_all: Option<RemoveAllFn>,
}

/// The default user-scope skills directory (`<HIVE_HOME>/skills`).
pub fn user_skills_dir() -> PathBuf {
    hive_home::resolve()
        .map(|home| home.root.join("skills"))
        .unwrap_or_else(|_| std::env::temp_dir().join("hive-skills"))
}

/// Whether `name` can be one directory segment under a skills root.
pub fn valid_skill_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name != "."
        && name != ".."
        && !name.contains(['/', '\\', '\0'])
}

/// Print the one-time install security notice (NFR-5).
pub fn maybe_show_install_notice() {
    let sentinel = hive_home::resolve()
        .map(|home| home.root.join(".install_notice_shown"))
        .unwrap_or_else(|_| std::env::temp_dir().join(".install_notice_shown"));
    let _ = maybe_show_install_notice_with(Some(&sentinel), &mut io::stdout());
}

/// Notice variant with an injectable sentinel and writer (tests).
pub fn maybe_show_install_notice_with(
    sentinel: Option<&Path>,
    out: &mut dyn Write,
) -> io::Result<()> {
    if let Some(sentinel) = sentinel
        && sentinel.exists()
    {
        return Ok(());
    }
    out.write_all(INSTALL_NOTICE.as_bytes())?;
    out.write_all(b"\n")?;
    if let Some(sentinel) = sentinel {
        if let Some(parent) = sentinel.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(sentinel, [])?;
    }
    Ok(())
}

/// Install a skill from a git repository.
pub fn install_from_git(
    git_url: &str,
    skill_name: &str,
    subdirectory: Option<&str>,
    version: Option<&str>,
    target_dir: Option<&Path>,
) -> Result<PathBuf, SkillError> {
    install_from_git_with(
        &mut InstallHooks::default(),
        git_url,
        skill_name,
        subdirectory,
        version,
        target_dir,
    )
}

/// [`install_from_git`] with injected git/temp/remove behaviour.
pub fn install_from_git_with(
    hooks: &mut InstallHooks,
    git_url: &str,
    skill_name: &str,
    subdirectory: Option<&str>,
    version: Option<&str>,
    target_dir: Option<&Path>,
) -> Result<PathBuf, SkillError> {
    if !valid_skill_name(skill_name) {
        return Err(SkillError::new(
            SkillErrorCode::SkillActivationFailed,
            format!("Cannot install '{skill_name}'"),
            "The skill name must be a single path segment (no '/', '\\', NUL, '.' or '..').",
            "Choose a safe --name and retry.",
        ));
    }
    let git_present = match &hooks.look_path {
        Some(look) => look(),
        None => git_available(),
    };
    if !git_present {
        return Err(SkillError::new(
            SkillErrorCode::SkillActivationFailed,
            format!("Cannot install '{skill_name}' from {git_url}"),
            "git is not installed or not on PATH.",
            "Install git (https://git-scm.com/) and retry.",
        ));
    }

    let base_dir = target_dir
        .map(Path::to_path_buf)
        .unwrap_or_else(user_skills_dir);
    let dest = base_dir.join(skill_name);
    if dest.exists() {
        return Err(SkillError::new(
            SkillErrorCode::SkillActivationFailed,
            format!("Cannot install '{skill_name}'"),
            format!("Directory already exists: {}", dest.display()),
            format!("Run 'hive skill remove {skill_name}' first, or use a different --name."),
        ));
    }

    let tmp_dir = match &hooks.make_temp_dir {
        Some(make) => make(),
        None => default_temp_dir(),
    }
    .map_err(|error| {
        SkillError::new(
            SkillErrorCode::SkillActivationFailed,
            format!("Failed to install '{skill_name}' from {git_url}"),
            error.to_string(),
            "Check the URL, your network connection, and git configuration.",
        )
    })?;

    let result = install_into(
        &mut *hooks,
        git_url,
        skill_name,
        subdirectory,
        version,
        &tmp_dir,
        &dest,
    );
    // Always clean the temp clone; upstream's `finally`.
    let removed = match &hooks.remove_all {
        Some(remove) => remove(&tmp_dir),
        None => fs::remove_dir_all(&tmp_dir),
    };
    let _ = removed;
    result
}

#[allow(clippy::too_many_arguments)]
fn install_into(
    hooks: &mut InstallHooks,
    git_url: &str,
    skill_name: &str,
    subdirectory: Option<&str>,
    version: Option<&str>,
    tmp_dir: &Path,
    dest: &Path,
) -> Result<PathBuf, SkillError> {
    let clone = match &hooks.clone_shallow {
        Some(clone) => clone(git_url, tmp_dir, version.unwrap_or_default()),
        None => git_clone_shallow(git_url, tmp_dir, version.unwrap_or_default()),
    };
    clone?;

    let source_dir =
        resolve_install_source(tmp_dir, subdirectory.unwrap_or_default()).map_err(|why| {
            SkillError::new(
                SkillErrorCode::SkillActivationFailed,
                format!("Failed to install '{skill_name}' from {git_url}"),
                why,
                "Check the URL, your network connection, and git configuration.",
            )
        })?;
    if !source_dir.join("SKILL.md").exists() {
        let label = if subdirectory.unwrap_or_default().is_empty() {
            "/"
        } else {
            subdirectory.unwrap_or_default()
        };
        return Err(SkillError::new(
            SkillErrorCode::SkillNotFound,
            format!("No SKILL.md found in '{label}' of {git_url}"),
            "The expected SKILL.md file is not present at the given path.",
            "Check the repository structure and use 'hive skill install --from <url>' with the correct subdirectory.",
        ));
    }

    if let Some(parent) = dest.parent()
        && let Err(error) = fs::create_dir_all(parent)
    {
        return Err(install_failure(skill_name, git_url, &error.to_string()));
    }
    copy_skill_dir(&source_dir, dest)
        .map_err(|error| install_failure(skill_name, git_url, &error.to_string()))?;
    Ok(dest.to_path_buf())
}

/// Install a skill using a registry index entry.
pub fn install_from_registry(
    registry_entry: &Map<String, Value>,
    target_dir: Option<&Path>,
    version: Option<&str>,
) -> Result<PathBuf, SkillError> {
    let name = registry_string(registry_entry, "name");
    let git_url = registry_string(registry_entry, "git_url");
    if name.is_empty() || git_url.is_empty() {
        return Err(SkillError::new(
            SkillErrorCode::SkillNotFound,
            "Incomplete registry entry — missing 'name' or 'git_url'.",
            "The registry index entry does not contain all required fields.",
            "Report this issue to the registry maintainer.",
        ));
    }
    let resolved_version = version
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .or_else(|| {
            registry_entry
                .get("version")
                .filter(|value| !value.is_null())
                .map(py_str_json)
        });
    let subdirectory = registry_entry
        .get("subdirectory")
        .filter(|value| !value.is_null())
        .map(py_str_json);
    install_from_git(
        &git_url,
        &name,
        subdirectory.as_deref(),
        resolved_version.as_deref(),
        target_dir,
    )
}

/// Remove an installed user-scope skill.
pub fn remove_installed_skill(name: &str, skills_dir: Option<&Path>) -> Result<bool, SkillError> {
    remove_installed_skill_with(&mut InstallHooks::default(), name, skills_dir)
}

/// [`remove_installed_skill`] with injected removal behaviour.
pub fn remove_installed_skill_with(
    hooks: &mut InstallHooks,
    name: &str,
    skills_dir: Option<&Path>,
) -> Result<bool, SkillError> {
    if !valid_skill_name(name) {
        return Err(SkillError::new(
            SkillErrorCode::SkillActivationFailed,
            format!("Invalid skill name '{name}'"),
            "The skill name must be a single path segment (no '/', '\\', NUL, '.' or '..').",
            "Pass the installed skill's directory name.",
        ));
    }
    let base_dir = skills_dir
        .map(Path::to_path_buf)
        .unwrap_or_else(user_skills_dir);
    let target = base_dir.join(name);
    if !target.exists() {
        return Ok(false);
    }
    let removed = match &hooks.remove_all {
        Some(remove) => remove(&target),
        None => fs::remove_dir_all(&target),
    };
    match removed {
        Ok(()) => Ok(true),
        Err(error) => Err(SkillError::new(
            SkillErrorCode::SkillActivationFailed,
            format!("Failed to remove skill '{name}' at {}", target.display()),
            error.to_string(),
            "Check file permissions and try again.",
        )),
    }
}

/// Create a local editable copy of a skill with a new name.
pub fn fork_skill(
    source: &ParsedSkill,
    new_name: &str,
    target_dir: &Path,
) -> Result<PathBuf, SkillError> {
    if !valid_skill_name(new_name) {
        return Err(SkillError::new(
            SkillErrorCode::SkillActivationFailed,
            format!("Invalid fork name '{new_name}'"),
            "The skill name must be a single path segment (no '/', '\\', NUL, '.' or '..').",
            "Choose a safe --name and retry.",
        ));
    }
    let dest = target_dir.join(new_name);
    if dest.exists() {
        return Err(SkillError::new(
            SkillErrorCode::SkillActivationFailed,
            format!("Cannot fork to '{}'", dest.display()),
            "Target directory already exists.",
            format!(
                "Choose a different --name or remove '{}' first.",
                dest.display()
            ),
        ));
    }
    if let Some(parent) = dest.parent()
        && let Err(error) = fs::create_dir_all(parent)
    {
        return Err(fork_failure(source, &dest, &error.to_string()));
    }
    copy_skill_dir(Path::new(&source.base_dir), &dest)
        .map_err(|error| fork_failure(source, &dest, &error.to_string()))?;

    let forked_skill_md = dest.join("SKILL.md");
    if forked_skill_md.exists() {
        rewrite_name_in_skill_md(&forked_skill_md, new_name);
    }
    Ok(dest)
}

fn install_failure(skill_name: &str, git_url: &str, why: &str) -> SkillError {
    SkillError::new(
        SkillErrorCode::SkillActivationFailed,
        format!("Failed to install '{skill_name}' from {git_url}"),
        why,
        "Check the URL, your network connection, and git configuration.",
    )
}

fn fork_failure(source: &ParsedSkill, dest: &Path, why: &str) -> SkillError {
    SkillError::new(
        SkillErrorCode::SkillActivationFailed,
        format!(
            "Failed to fork skill '{}' to '{}'",
            source.name,
            dest.display()
        ),
        why,
        "Check file permissions and available disk space.",
    )
}

fn registry_string(entry: &Map<String, Value>, key: &str) -> String {
    entry
        .get(key)
        .filter(|value| !value.is_null())
        .map(py_str_json)
        .unwrap_or_default()
}

/// Confine the optional `--subdir` inside the clone, following symlinks.
pub fn resolve_install_source(tmp_dir: &Path, subdirectory: &str) -> Result<PathBuf, String> {
    if subdirectory.is_empty() {
        return Ok(tmp_dir.to_path_buf());
    }
    let trimmed = subdirectory.trim();
    if trimmed.is_empty() || Path::new(trimmed).is_absolute() {
        return Err(format!("invalid skill subdirectory '{subdirectory}'"));
    }
    let source = tmp_dir.join(trimmed);
    if !is_inside(tmp_dir, &source) {
        return Err(format!(
            "skill subdirectory escapes the clone: '{subdirectory}'"
        ));
    }
    match fs::canonicalize(&source) {
        Ok(resolved) => {
            let root = fs::canonicalize(tmp_dir).unwrap_or_else(|_| tmp_dir.to_path_buf());
            if !is_inside(&root, &resolved) {
                return Err(format!(
                    "skill subdirectory escapes the clone: '{subdirectory}'"
                ));
            }
            Ok(resolved)
        }
        // The SKILL.md existence check reports the more useful error.
        Err(_) => Ok(source),
    }
}

fn git_available() -> bool {
    Command::new("git")
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

fn default_temp_dir() -> io::Result<PathBuf> {
    let counter = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let path = std::env::temp_dir().join(format!("hive-skill-install-{nanos:x}-{counter}"));
    fs::create_dir_all(&path)?;
    Ok(path)
}

/// Clone argv with `--` separating options from the URL and destination.
pub fn git_clone_argv(git_url: &str, target: &Path, version: &str) -> Result<Vec<String>, String> {
    if git_url.is_empty() || git_url.trim().starts_with('-') || git_url.contains('\0') {
        return Err(format!("invalid git URL '{git_url}'"));
    }
    if version.trim().starts_with('-') || version.contains('\0') {
        return Err(format!("invalid git ref '{version}'"));
    }
    let mut args = vec!["clone".to_string(), "--depth=1".to_string()];
    if !version.is_empty() {
        args.push("--branch".to_string());
        args.push(version.to_string());
    }
    args.push("--".to_string());
    args.push(git_url.to_string());
    args.push(target.to_string_lossy().into_owned());
    Ok(args)
}

fn git_clone_shallow(git_url: &str, target: &Path, version: &str) -> Result<(), SkillError> {
    let args = git_clone_argv(git_url, target, version).map_err(|why| {
        SkillError::new(
            SkillErrorCode::SkillActivationFailed,
            format!("git clone rejected for {git_url}"),
            why,
            "Use a repository URL or path that does not begin with '-'.",
        )
    })?;

    let mut child = Command::new("git")
        .args(&args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| {
            SkillError::new(
                SkillErrorCode::SkillActivationFailed,
                format!("Cannot run git for {git_url}"),
                error.to_string(),
                "Ensure git is installed and on PATH.",
            )
        })?;

    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let output = child.wait_with_output().map_err(|error| {
                    SkillError::new(
                        SkillErrorCode::SkillActivationFailed,
                        format!("Cannot run git for {git_url}"),
                        error.to_string(),
                        "Ensure git is installed and on PATH.",
                    )
                })?;
                if status.success() {
                    return Ok(());
                }
                let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
                let why = if stderr.is_empty() {
                    format!("git exited with code {}", status.code().unwrap_or(-1))
                } else {
                    stderr
                };
                return Err(SkillError::new(
                    SkillErrorCode::SkillActivationFailed,
                    format!("git clone failed for {git_url}"),
                    why,
                    "Check the URL is correct and the repository is publicly accessible.",
                ));
            }
            Ok(None) => {
                if started.elapsed() >= CLONE_TIMEOUT {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(SkillError::new(
                        SkillErrorCode::SkillActivationFailed,
                        format!("git clone timed out for {git_url}"),
                        "The clone operation took longer than 60 seconds.",
                        "Check your network connection and retry.",
                    ));
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(error) => {
                return Err(SkillError::new(
                    SkillErrorCode::SkillActivationFailed,
                    format!("Cannot run git for {git_url}"),
                    error.to_string(),
                    "Ensure git is installed and on PATH.",
                ));
            }
        }
    }
}

fn ignore_copy_entry(name: &str) -> bool {
    matches!(
        name,
        ".git" | "__pycache__" | ".venv" | "venv" | "node_modules"
    ) || name.ends_with(".pyc")
}

/// Copy a skill directory, ignoring VCS/cache artifacts and following symlinks
/// (Python `shutil.copytree` default).
pub fn copy_skill_dir(src: &Path, dst: &Path) -> io::Result<()> {
    let metadata = fs::metadata(src)?;
    if !metadata.is_dir() {
        return Err(io::Error::other(format!(
            "not a directory: {}",
            src.display()
        )));
    }
    fs::create_dir(dst)?;
    let mut entries: Vec<PathBuf> = fs::read_dir(src)?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .collect();
    entries.sort();
    for path in entries {
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        if ignore_copy_entry(&name) {
            continue;
        }
        let entry_metadata = fs::metadata(&path)?;
        let destination = dst.join(&name);
        if entry_metadata.is_dir() {
            copy_skill_dir(&path, &destination)?;
            continue;
        }
        if !entry_metadata.is_file() {
            return Err(io::Error::other(format!(
                "unsupported file type: {}",
                path.display()
            )));
        }
        fs::copy(&path, &destination)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(
                &destination,
                fs::Permissions::from_mode(entry_metadata.permissions().mode()),
            )?;
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(
            dst,
            fs::Permissions::from_mode(metadata.permissions().mode()),
        )?;
    }
    Ok(())
}

/// Rewrite the `name` field in a SKILL.md frontmatter (best effort).
fn rewrite_name_in_skill_md(skill_md: &Path, new_name: &str) {
    let Ok(content) = fs::read_to_string(skill_md) else {
        return;
    };
    let parts: Vec<&str> = content.splitn(3, "---").collect();
    if parts.len() < 3 {
        return;
    }
    let Ok(YamlValue::Mapping(mut frontmatter)) =
        serde_yaml::from_str::<YamlValue>(parts[1].trim())
    else {
        return;
    };
    frontmatter.insert(
        YamlValue::String("name".to_string()),
        YamlValue::String(new_name.to_string()),
    );
    let Ok(mut yaml) = serde_yaml::to_string(&YamlValue::Mapping(frontmatter)) else {
        return;
    };
    if !yaml.ends_with('\n') {
        yaml.push('\n');
    }
    let _ = fs::write(skill_md, format!("---\n{yaml}---\n{}", parts[2]));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_skill_dir(parent: &Path, name: &str) -> PathBuf {
        let dir = parent.join(name);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: A test skill.\n---\n\n## Instructions\n\nDo things.\n"),
        )
        .unwrap();
        dir
    }

    fn parsed(base_dir: &Path, name: &str) -> ParsedSkill {
        ParsedSkill {
            name: name.to_string(),
            description: "Test skill.".to_string(),
            location: base_dir.join("SKILL.md").to_string_lossy().into_owned(),
            base_dir: base_dir.to_string_lossy().into_owned(),
            source_scope: "user".to_string(),
            body: "## Instructions".to_string(),
            ..ParsedSkill::default()
        }
    }

    fn assert_code(error: SkillError, code: SkillErrorCode) {
        assert_eq!(error.code, code, "{error}");
    }

    // Parity: tests/test_skill_installer.py::test_copies_skill_dir_to_target
    #[test]
    fn install_copies_skill_dir_to_target() {
        let tmp = tempfile::tempdir().unwrap();
        let source = write_skill_dir(&tmp.path().join("repo"), "my-skill");
        let target = tmp.path().join("skills");
        let source_clone = source.clone();
        let mut hooks = InstallHooks {
            look_path: Some(Box::new(|| true)),
            clone_shallow: Some(Box::new(move |_, target_path, _| {
                let _ = fs::remove_dir_all(target_path);
                copy_skill_dir(&source_clone, target_path).map_err(|error| {
                    SkillError::new(
                        SkillErrorCode::SkillActivationFailed,
                        "clone",
                        error.to_string(),
                        "retry",
                    )
                })
            })),
            ..InstallHooks::default()
        };
        let dest = install_from_git_with(
            &mut hooks,
            "https://example.com/skill.git",
            "my-skill",
            None,
            None,
            Some(&target),
        )
        .unwrap();
        assert!(dest.join("SKILL.md").is_file());
        assert_eq!(dest, target.join("my-skill"));
    }

    // Parity-exempt: caller-controlled names must not escape the skills root.
    #[test]
    fn install_paths_cannot_escape() {
        let base = tempfile::tempdir().unwrap();
        let skills_dir = base.path().join("skills");
        fs::create_dir_all(&skills_dir).unwrap();
        let victim = base.path().join("victim");
        fs::create_dir_all(&victim).unwrap();
        fs::write(victim.join("keep.txt"), "keep").unwrap();

        assert!(remove_installed_skill("../victim", Some(&skills_dir)).is_err());
        assert!(victim.join("keep.txt").exists());
        assert!(
            install_from_git(
                "https://example.com/skill.git",
                "../escape",
                None,
                None,
                Some(&skills_dir)
            )
            .is_err()
        );
        let source = parsed(&skills_dir, "src");
        assert!(fork_skill(&source, "../fork", &skills_dir).is_err());
    }

    // Parity-exempt: --subdir must resolve inside the clone.
    #[test]
    fn install_subdirectory_stays_inside_clone() {
        let base = tempfile::tempdir().unwrap();
        let clone = base.path().join("clone");
        let outside = base.path().join("outside");
        for dir in [&clone, &outside] {
            fs::create_dir_all(dir).unwrap();
        }
        fs::write(outside.join("SKILL.md"), "---\nname: evil\n---\n").unwrap();
        for sub in [
            "../outside",
            "nested/../../outside",
            outside.to_str().unwrap(),
        ] {
            assert!(resolve_install_source(&clone, sub).is_err(), "{sub}");
        }
        #[cfg(unix)]
        if std::os::unix::fs::symlink(&outside, clone.join("link")).is_ok() {
            assert!(resolve_install_source(&clone, "link").is_err());
        }
        assert_eq!(
            resolve_install_source(&clone, "nested/skill").unwrap(),
            clone.join("nested/skill")
        );
    }

    // Parity-exempt: git must not parse a caller-controlled URL/ref as an option.
    #[test]
    fn git_clone_argv_separates_options() {
        let args = git_clone_argv(
            "https://example.com/skill.git",
            Path::new("/tmp/dst"),
            "v1.2.3",
        )
        .unwrap();
        assert!(args.len() >= 6);
        assert_eq!(args[args.len() - 3], "--");
        assert_eq!(args[args.len() - 2], "https://example.com/skill.git");
        assert_eq!(args[args.len() - 1], "/tmp/dst");
        assert!(git_clone_argv("--upload-pack=touch /tmp/pwn", Path::new("/tmp/dst"), "").is_err());
        assert!(
            git_clone_argv(
                "https://example.com/skill.git",
                Path::new("/tmp/dst"),
                "--upload-pack=x"
            )
            .is_err()
        );
    }

    // Parity: tests/test_skill_installer.py::test_raises_when_git_not_found
    #[test]
    fn install_raises_when_git_not_found() {
        let mut hooks = InstallHooks {
            look_path: Some(Box::new(|| false)),
            ..InstallHooks::default()
        };
        let error = install_from_git_with(
            &mut hooks,
            "https://example.com/skill.git",
            "my-skill",
            None,
            None,
            Some(&std::env::temp_dir()),
        )
        .unwrap_err();
        assert_code(error.clone(), SkillErrorCode::SkillActivationFailed);
        assert!(error.why.contains("git is not installed"));
    }

    // Parity: tests/test_skill_installer.py::test_raises_when_skill_md_missing
    #[test]
    fn install_raises_when_skill_md_missing() {
        let tmp = tempfile::tempdir().unwrap();
        let empty_repo = tmp.path().join("empty_repo");
        fs::create_dir_all(&empty_repo).unwrap();
        let source_clone = empty_repo.clone();
        let mut hooks = InstallHooks {
            look_path: Some(Box::new(|| true)),
            clone_shallow: Some(Box::new(move |_, target_path, _| {
                let _ = fs::remove_dir_all(target_path);
                copy_skill_dir(&source_clone, target_path).map_err(|error| {
                    SkillError::new(
                        SkillErrorCode::SkillActivationFailed,
                        "clone",
                        error.to_string(),
                        "retry",
                    )
                })
            })),
            ..InstallHooks::default()
        };
        let error = install_from_git_with(
            &mut hooks,
            "https://example.com/skill.git",
            "my-skill",
            Some("deep-research"),
            None,
            Some(&tmp.path().join("skills")),
        )
        .unwrap_err();
        assert_code(error, SkillErrorCode::SkillNotFound);
    }

    // Parity: tests/test_skill_installer.py::test_raises_when_target_already_exists
    #[test]
    fn install_raises_when_target_exists() {
        let tmp = tempfile::tempdir().unwrap();
        let skills = tmp.path().join("skills");
        fs::create_dir_all(skills.join("existing-skill")).unwrap();
        let mut hooks = InstallHooks {
            look_path: Some(Box::new(|| true)),
            ..InstallHooks::default()
        };
        let error = install_from_git_with(
            &mut hooks,
            "https://example.com/skill.git",
            "existing-skill",
            None,
            None,
            Some(&skills),
        )
        .unwrap_err();
        assert_code(error.clone(), SkillErrorCode::SkillActivationFailed);
        assert!(error.why.contains("already exists"));
    }

    // Parity: tests/test_skill_installer.py::test_cleans_temp_dir_on_clone_failure
    #[test]
    fn install_cleans_temp_dir_on_clone_failure() {
        let tmp = tempfile::tempdir().unwrap();
        let created = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let captured = std::rc::Rc::clone(&created);
        let mut hooks = InstallHooks {
            look_path: Some(Box::new(|| true)),
            make_temp_dir: Some(Box::new(move || {
                let path = std::env::temp_dir().join(format!(
                    "hive-skill-test-{}-{}",
                    std::process::id(),
                    TEMP_COUNTER.fetch_add(1, Ordering::Relaxed)
                ));
                fs::create_dir_all(&path)?;
                captured.borrow_mut().push(path.clone());
                Ok(path)
            })),
            clone_shallow: Some(Box::new(|_, _, _| {
                Err(SkillError::new(
                    SkillErrorCode::SkillActivationFailed,
                    "clone failed",
                    "network error",
                    "check network",
                ))
            })),
            ..InstallHooks::default()
        };
        assert!(
            install_from_git_with(
                &mut hooks,
                "https://example.com/skill.git",
                "my-skill",
                None,
                None,
                Some(&tmp.path().join("skills"))
            )
            .is_err()
        );
        let paths = created.borrow();
        assert!(!paths.is_empty());
        for path in paths.iter() {
            assert!(!path.exists(), "temp dir not cleaned: {}", path.display());
        }
    }

    // Parity: tests/test_skill_installer.py::test_removes_existing_skill
    #[test]
    fn remove_existing_skill() {
        let tmp = tempfile::tempdir().unwrap();
        let skills = tmp.path().join("skills");
        let skill_dir = write_skill_dir(&skills, "my-skill");
        assert!(remove_installed_skill("my-skill", Some(&skills)).unwrap());
        assert!(!skill_dir.exists());
    }

    // Parity: tests/test_skill_installer.py::test_returns_false_when_not_found
    #[test]
    fn remove_missing_returns_false() {
        let tmp = tempfile::tempdir().unwrap();
        let skills = tmp.path().join("skills");
        fs::create_dir_all(&skills).unwrap();
        assert!(!remove_installed_skill("nonexistent", Some(&skills)).unwrap());
    }

    // Parity: tests/test_skill_installer.py::test_raises_on_permission_error
    #[test]
    fn remove_raises_on_permission_error() {
        let tmp = tempfile::tempdir().unwrap();
        let skills = tmp.path().join("skills");
        write_skill_dir(&skills, "locked-skill");
        let mut hooks = InstallHooks {
            remove_all: Some(Box::new(|_| Err(io::Error::other("permission denied")))),
            ..InstallHooks::default()
        };
        let error =
            remove_installed_skill_with(&mut hooks, "locked-skill", Some(&skills)).unwrap_err();
        assert_code(error.clone(), SkillErrorCode::SkillActivationFailed);
        assert!(error.why.to_lowercase().contains("permission"));
    }

    // Parity: tests/test_skill_installer.py::test_copies_skill_to_new_name
    #[test]
    fn fork_copies_skill() {
        let tmp = tempfile::tempdir().unwrap();
        let source_dir = write_skill_dir(&tmp.path().join("sources"), "my-skill");
        let source = parsed(&source_dir, "my-skill");
        let dest = fork_skill(&source, "my-skill-fork", &tmp.path().join("skills")).unwrap();
        assert!(dest.is_dir());
        assert!(dest.join("SKILL.md").is_file());
    }

    // Parity: tests/test_skill_installer.py::test_rewrites_name_in_skill_md
    #[test]
    fn fork_rewrites_name() {
        let tmp = tempfile::tempdir().unwrap();
        let source_dir = write_skill_dir(&tmp.path().join("sources"), "original");
        let source = parsed(&source_dir, "original");
        let dest = fork_skill(&source, "forked", &tmp.path().join("skills")).unwrap();
        let content = fs::read_to_string(dest.join("SKILL.md")).unwrap();
        let parts: Vec<&str> = content.splitn(3, "---").collect();
        assert_eq!(parts.len(), 3);
        let frontmatter: YamlValue = serde_yaml::from_str(parts[1]).unwrap();
        let YamlValue::Mapping(map) = frontmatter else {
            panic!("frontmatter not a mapping");
        };
        assert_eq!(
            map.get(YamlValue::String("name".to_string()))
                .and_then(YamlValue::as_str),
            Some("forked")
        );
        assert!(content.contains("## Instructions"));
    }

    // Parity: tests/test_skill_installer.py::test_raises_when_dest_already_exists
    #[test]
    fn fork_raises_when_dest_exists() {
        let tmp = tempfile::tempdir().unwrap();
        let source_dir = write_skill_dir(&tmp.path().join("sources"), "my-skill");
        let source = parsed(&source_dir, "my-skill");
        let target_parent = tmp.path().join("skills");
        fs::create_dir_all(target_parent.join("my-skill-fork")).unwrap();
        let error = fork_skill(&source, "my-skill-fork", &target_parent).unwrap_err();
        assert_code(error.clone(), SkillErrorCode::SkillActivationFailed);
        assert!(error.why.contains("already exists"));
    }

    // Parity: tests/test_skill_installer.py::test_preserves_scripts_and_references
    #[test]
    fn fork_preserves_scripts_and_references() {
        let tmp = tempfile::tempdir().unwrap();
        let source_dir = write_skill_dir(&tmp.path().join("sources"), "my-skill");
        fs::create_dir_all(source_dir.join("scripts")).unwrap();
        fs::write(source_dir.join("scripts/run.sh"), "#!/bin/sh\necho hi").unwrap();
        fs::create_dir_all(source_dir.join("references")).unwrap();
        fs::write(source_dir.join("references/guide.md"), "# Guide").unwrap();
        let source = parsed(&source_dir, "my-skill");
        let dest = fork_skill(&source, "fork", &tmp.path().join("skills")).unwrap();
        assert!(dest.join("scripts/run.sh").is_file());
        assert!(dest.join("references/guide.md").is_file());
    }

    #[test]
    fn copy_ignores_vcs_and_cache_artifacts() {
        let tmp = tempfile::tempdir().unwrap();
        let source = write_skill_dir(tmp.path(), "src");
        for dir in [".git", "__pycache__", "node_modules"] {
            fs::create_dir_all(source.join(dir)).unwrap();
            fs::write(source.join(dir).join("x"), "x").unwrap();
        }
        fs::write(source.join("stale.pyc"), "x").unwrap();
        let dest = tmp.path().join("dst");
        copy_skill_dir(&source, &dest).unwrap();
        assert!(!dest.join(".git").exists());
        assert!(!dest.join("__pycache__").exists());
        assert!(!dest.join("node_modules").exists());
        assert!(!dest.join("stale.pyc").exists());
        assert!(dest.join("SKILL.md").is_file());
    }

    // Parity: tests/test_skill_installer.py::test_shown_on_first_call
    #[test]
    fn install_notice_shown_on_first_call() {
        let tmp = tempfile::tempdir().unwrap();
        let sentinel = tmp.path().join(".install_notice_shown");
        let mut out = Vec::new();
        maybe_show_install_notice_with(Some(&sentinel), &mut out).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("Security Notice"));
        assert!(sentinel.exists());
    }

    // Parity: tests/test_skill_installer.py::test_not_shown_on_second_call
    #[test]
    fn install_notice_not_shown_on_second_call() {
        let tmp = tempfile::tempdir().unwrap();
        let sentinel = tmp.path().join(".install_notice_shown");
        fs::write(&sentinel, []).unwrap();
        let mut out = Vec::new();
        maybe_show_install_notice_with(Some(&sentinel), &mut out).unwrap();
        assert!(!String::from_utf8(out).unwrap().contains("Security Notice"));
    }

    #[test]
    fn registry_entry_requires_name_and_url() {
        let entry = Map::new();
        let error = install_from_registry(&entry, None, None).unwrap_err();
        assert_code(error, SkillErrorCode::SkillNotFound);
    }
}
