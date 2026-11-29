//! Trust gating for project-scope skills (upstream `trust.py`, PRD AS-13).
//!
//! Trace: DATA-07. Framework, preset, user and UI scopes are always trusted.
//! Project-scope skills from an untrusted git remote require explicit consent
//! before their instructions enter the system prompt.
//!
//! `HIVE_TRUST_PROJECT_SKILLS=1` bypasses consent (CI/headless opt-in);
//! `HIVE_OWN_REMOTES` and `<HIVE_HOME>/own_remotes` mark the user's own remote
//! globs as trusted.

use std::cell::RefCell;
use std::fs;
use std::io::{IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::time::{Duration, Instant};

use chrono::DateTime;
use globset::GlobBuilder;
use serde::Serialize;

use crate::models::ParsedSkill;
use crate::pyutil::{parse_python_iso, python_isoformat, utc_now};

pub const ENV_TRUST_ALL: &str = "HIVE_TRUST_PROJECT_SKILLS";
pub const ENV_OWN_REMOTES: &str = "HIVE_OWN_REMOTES";
const NO_OWN_REMOTE_FILE: &str = "own_remotes";

/// One remembered trust decision (`~/.hive/trusted_repos.json`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrustedRepoEntry {
    pub repo_key: String,
    pub added_at: DateTime<chrono::FixedOffset>,
    pub project_path: String,
}

#[derive(Default)]
struct StoreState {
    entries: Vec<TrustedRepoEntry>,
    loaded: bool,
}

/// Persists permanently-trusted repo keys to `~/.hive/trusted_repos.json`.
///
/// Loads lazily; a missing or corrupt file behaves like an empty store.
pub struct TrustedRepoStore {
    path: PathBuf,
    state: RefCell<StoreState>,
}

impl TrustedRepoStore {
    /// Open (lazily) a store at `path`.
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            state: RefCell::new(StoreState::default()),
        }
    }

    /// Open the default store (`<HIVE_HOME>/trusted_repos.json`).
    pub fn default_store() -> Self {
        Self::new(default_trusted_repos_path())
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn is_trusted(&self, repo_key: &str) -> bool {
        self.ensure_loaded();
        self.state
            .borrow()
            .entries
            .iter()
            .any(|entry| entry.repo_key == repo_key)
    }

    /// Remember `repo_key` permanently and persist the store.
    pub fn trust(&self, repo_key: &str, project_path: &str) -> std::io::Result<()> {
        self.ensure_loaded();
        {
            let mut state = self.state.borrow_mut();
            let entry = TrustedRepoEntry {
                repo_key: repo_key.to_string(),
                added_at: utc_now(),
                project_path: project_path.to_string(),
            };
            match state
                .entries
                .iter_mut()
                .find(|item| item.repo_key == entry.repo_key)
            {
                Some(existing) => *existing = entry,
                None => state.entries.push(entry),
            }
        }
        // Upstream `_save` raises OSError; propagate it (REG-013).
        self.save()
    }

    /// Forget `repo_key`; returns whether it was present.
    pub fn revoke(&self, repo_key: &str) -> std::io::Result<bool> {
        self.ensure_loaded();
        let removed = {
            let mut state = self.state.borrow_mut();
            match state
                .entries
                .iter()
                .position(|entry| entry.repo_key == repo_key)
            {
                Some(index) => {
                    state.entries.remove(index);
                    true
                }
                None => false,
            }
        };
        if removed {
            self.save()?;
        }
        Ok(removed)
    }

    pub fn list_entries(&self) -> Vec<TrustedRepoEntry> {
        self.ensure_loaded();
        self.state.borrow().entries.clone()
    }

    /// Persist the store atomically, creating the parent directory.
    pub fn save(&self) -> std::io::Result<()> {
        #[derive(Serialize)]
        struct FileOut<'a> {
            version: u32,
            entries: Vec<EntryOut<'a>>,
        }
        #[derive(Serialize)]
        struct EntryOut<'a> {
            repo_key: &'a str,
            added_at: String,
            project_path: &'a str,
        }
        let state = self.state.borrow();
        let file = FileOut {
            version: 1,
            entries: state
                .entries
                .iter()
                .map(|entry| EntryOut {
                    repo_key: &entry.repo_key,
                    added_at: python_isoformat(entry.added_at),
                    project_path: &entry.project_path,
                })
                .collect(),
        };
        let data = serde_json::to_vec_pretty(&file).map_err(std::io::Error::other)?;
        hive_foundation::atomicfs::write_file(&self.path, &data, Some(0o644))
    }

    fn ensure_loaded(&self) {
        let load = {
            let state = self.state.borrow();
            !state.loaded
        };
        if load {
            self.state.borrow_mut().loaded = true;
            self.load();
        }
    }

    fn load(&self) {
        let Ok(text) = fs::read_to_string(&self.path) else {
            return;
        };
        let Ok(serde_json::Value::Object(raw)) = serde_json::from_str::<serde_json::Value>(&text)
        else {
            return;
        };
        let Some(serde_json::Value::Array(entries)) = raw.get("entries").cloned() else {
            return;
        };
        let now = utc_now();
        let mut state = self.state.borrow_mut();
        for item in entries {
            let serde_json::Value::Object(map) = item else {
                continue;
            };
            let repo_key = map
                .get("repo_key")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_string();
            if repo_key.is_empty() {
                continue;
            }
            let added_at = map
                .get("added_at")
                .and_then(serde_json::Value::as_str)
                .and_then(parse_python_iso)
                .unwrap_or(now);
            let project_path = map
                .get("project_path")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_string();
            let entry = TrustedRepoEntry {
                repo_key: repo_key.clone(),
                added_at,
                project_path,
            };
            match state
                .entries
                .iter_mut()
                .find(|item| item.repo_key == repo_key)
            {
                Some(existing) => *existing = entry,
                None => state.entries.push(entry),
            }
        }
    }
}

fn default_trusted_repos_path() -> PathBuf {
    match hive_home::resolve() {
        Ok(home) => home.trusted_repos_file(),
        Err(_) => std::env::temp_dir().join("hive-trusted_repos.json"),
    }
}

/// Trust classification for a project directory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProjectTrustClassification {
    AlwaysTrusted,
    TrustedByUser,
    Untrusted,
}

impl ProjectTrustClassification {
    pub fn as_str(self) -> &'static str {
        match self {
            ProjectTrustClassification::AlwaysTrusted => "always_trusted",
            ProjectTrustClassification::TrustedByUser => "trusted_by_user",
            ProjectTrustClassification::Untrusted => "untrusted",
        }
    }
}

/// Shared handle to a trust store.
pub type SharedTrustStore = Rc<TrustedRepoStore>;

/// Injectable git lookup (tests, or a host with its own repo metadata).
pub type RemoteOriginFn = Box<dyn Fn(&Path) -> String>;

/// Classifies a project directory as trusted or untrusted.
pub struct ProjectTrustDetector {
    pub store: SharedTrustStore,
    pub remote_origin: Option<RemoteOriginFn>,
    /// Override for `<HIVE_HOME>/own_remotes`.
    pub hive_home: Option<PathBuf>,
}

impl ProjectTrustDetector {
    pub fn new(store: SharedTrustStore) -> Self {
        Self {
            store,
            remote_origin: None,
            hive_home: None,
        }
    }

    /// Return `(classification, repo_key)`; `repo_key` is empty when there is
    /// no remote.
    pub fn classify(&self, project_dir: Option<&Path>) -> (ProjectTrustClassification, String) {
        let Some(project_dir) = project_dir else {
            return (ProjectTrustClassification::AlwaysTrusted, String::new());
        };
        if !project_dir.exists() {
            return (ProjectTrustClassification::AlwaysTrusted, String::new());
        }
        if !project_dir.join(".git").exists() {
            return (ProjectTrustClassification::AlwaysTrusted, String::new());
        }
        let remote_url = self.remote_origin(project_dir);
        if remote_url.trim().is_empty() {
            return (ProjectTrustClassification::AlwaysTrusted, String::new());
        }
        let remote_url = remote_url.trim();
        let repo_key = normalize_remote_url(remote_url);
        if self.store.is_trusted(&repo_key) {
            return (ProjectTrustClassification::TrustedByUser, repo_key);
        }
        if is_localhost_remote(remote_url) {
            return (ProjectTrustClassification::AlwaysTrusted, repo_key);
        }
        if self.matches_own_remotes(&repo_key) {
            return (ProjectTrustClassification::AlwaysTrusted, repo_key);
        }
        (ProjectTrustClassification::Untrusted, repo_key)
    }

    fn remote_origin(&self, project_dir: &Path) -> String {
        if let Some(lookup) = &self.remote_origin {
            return lookup(project_dir);
        }
        git_remote_origin(project_dir)
    }

    fn matches_own_remotes(&self, repo_key: &str) -> bool {
        let mut patterns = Vec::new();
        if let Ok(raw) = std::env::var(ENV_OWN_REMOTES) {
            patterns.extend(
                raw.split(',')
                    .map(str::trim)
                    .filter(|pattern| !pattern.is_empty())
                    .map(str::to_string),
            );
        }
        if let Some(hive_home) = self.hive_home()
            && let Ok(text) = fs::read_to_string(hive_home.join(NO_OWN_REMOTE_FILE))
        {
            for line in text.lines() {
                let line = line.trim();
                if !line.is_empty() && !line.starts_with('#') {
                    patterns.push(line.to_string());
                }
            }
        }
        patterns.iter().any(|pattern| glob_match(pattern, repo_key))
    }

    fn hive_home(&self) -> Option<PathBuf> {
        if let Some(home) = &self.hive_home {
            return Some(home.clone());
        }
        hive_home::resolve().ok().map(|home| home.root)
    }
}

fn git_remote_origin(project_dir: &Path) -> String {
    let Ok(mut child) = Command::new("git")
        .arg("-C")
        .arg(project_dir)
        .args(["remote", "get-url", "origin"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        return String::new();
    };
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let mut output = String::new();
                if let Some(mut stdout) = child.stdout.take() {
                    let _ = stdout.read_to_string(&mut output);
                }
                return if status.success() {
                    output.trim().to_string()
                } else {
                    String::new()
                };
            }
            Ok(None) => {
                if started.elapsed() >= Duration::from_secs(3) {
                    let _ = child.kill();
                    let _ = child.wait();
                    return String::new();
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(_) => return String::new(),
        }
    }
}

fn glob_match(pattern: &str, name: &str) -> bool {
    let mut builder = GlobBuilder::new(pattern);
    builder.literal_separator(false);
    builder.case_insensitive(cfg!(windows));
    match builder.build() {
        Ok(glob) => glob.compile_matcher().is_match(name),
        Err(_) => false,
    }
}

/// Normalize a git remote URL to a canonical `host/org/repo` key.
pub fn normalize_remote_url(raw: &str) -> String {
    let mut url = raw.trim().to_string();
    if url.starts_with("git@") && url.contains(':') && !url.contains("://") {
        url = url[4..].to_string();
        if let Some(index) = url.find(':') {
            url.replace_range(index..=index, "/");
        }
    } else if let Some(scheme) = url.find("://") {
        let rest = &url[scheme + 3..];
        let authority_end = rest.find('/').unwrap_or(rest.len());
        let authority = &rest[..authority_end];
        let path = if authority_end < rest.len() {
            &rest[authority_end + 1..]
        } else {
            ""
        };
        let host = authority.rsplit('@').next().unwrap_or(authority);
        let host = url_hostname(host);
        url = if path.is_empty() {
            host
        } else {
            format!("{host}/{path}")
        };
    }
    if url.ends_with(".git") {
        url.truncate(url.len() - 4);
    }
    url.trim_matches('/').to_lowercase()
}

fn url_hostname(authority: &str) -> String {
    let host = if authority.starts_with('[')
        && let Some(end) = authority.find(']')
    {
        &authority[1..end]
    } else {
        match authority.rfind(':') {
            Some(index)
                if !authority[index + 1..].is_empty()
                    && authority[index + 1..].chars().all(|ch| ch.is_ascii_digit()) =>
            {
                &authority[..index]
            }
            _ => authority,
        }
    };
    host.to_lowercase()
}

/// Whether the remote points at a local host.
pub fn is_localhost_remote(remote_url: &str) -> bool {
    let is_local = |host: &str| {
        matches!(
            host.to_lowercase().as_str(),
            "localhost" | "127.0.0.1" | "::1"
        )
    };
    if let Some(scheme) = remote_url.find("://") {
        let rest = &remote_url[scheme + 3..];
        let authority_end = rest.find('/').unwrap_or(rest.len());
        let authority = &rest[..authority_end];
        let host = authority.rsplit('@').next().unwrap_or(authority);
        return is_local(&url_hostname(host));
    }
    if let Some(at) = remote_url.find('@') {
        let host_part = remote_url[at + 1..].split(':').next().unwrap_or_default();
        return is_local(host_part);
    }
    false
}

type InputFn = Box<dyn Fn(&str) -> Result<String, String>>;

/// Filters skills, running the consent flow for untrusted project skills.
pub struct TrustGate {
    pub store: SharedTrustStore,
    pub detector: ProjectTrustDetector,
    pub interactive: bool,
    pub print_fn: Box<dyn Fn(&str)>,
    pub input_fn: InputFn,
    pub stdin_is_tty: Box<dyn Fn() -> bool>,
    pub stdout_is_tty: Box<dyn Fn() -> bool>,
    pub notice_sentinel_path: Option<PathBuf>,
}

impl TrustGate {
    /// Build a gate over `store` (or the default store).
    pub fn new(store: Option<SharedTrustStore>, interactive: bool) -> Self {
        let store = store.unwrap_or_else(|| Rc::new(TrustedRepoStore::default_store()));
        let detector = ProjectTrustDetector::new(Rc::clone(&store));
        let sentinel = default_notice_sentinel_path();
        Self {
            store,
            detector,
            interactive,
            print_fn: Box::new(|line| println!("{line}")),
            input_fn: Box::new(|prompt| {
                print!("{prompt}");
                let _ = std::io::stdout().flush();
                let mut line = String::new();
                std::io::stdin()
                    .read_line(&mut line)
                    .map(|_| line.trim().to_string())
                    .map_err(|error| error.to_string())
            }),
            stdin_is_tty: Box::new(|| std::io::stdin().is_terminal()),
            stdout_is_tty: Box::new(|| std::io::stdout().is_terminal()),
            notice_sentinel_path: sentinel,
        }
    }

    /// Point the gate at a specific `HIVE_HOME` (tests, embedded use).
    pub fn with_hive_home(mut self, hive_home: PathBuf) -> Self {
        self.detector.hive_home = Some(hive_home.clone());
        self.notice_sentinel_path = Some(hive_home.join(".skill_trust_notice_shown"));
        self
    }

    /// Return the subset of skills trusted for loading.
    pub fn filter_and_gate(
        &self,
        skills: Vec<ParsedSkill>,
        project_dir: Option<&Path>,
    ) -> std::io::Result<Vec<ParsedSkill>> {
        let mut always_trusted = Vec::new();
        let mut project_skills = Vec::new();
        for skill in skills {
            match skill.source_scope.as_str() {
                "framework" | "preset" | "user" | "queen_ui" | "colony_ui" => {
                    always_trusted.push(skill)
                }
                "project" => project_skills.push(skill),
                _ => {}
            }
        }
        if project_skills.is_empty() {
            return Ok(always_trusted);
        }

        if std::env::var(ENV_TRUST_ALL)
            .map(|value| value.trim() == "1")
            .unwrap_or(false)
        {
            always_trusted.extend(project_skills);
            return Ok(always_trusted);
        }

        let (classification, repo_key) = self.detector.classify(project_dir);
        if matches!(
            classification,
            ProjectTrustClassification::AlwaysTrusted | ProjectTrustClassification::TrustedByUser
        ) {
            always_trusted.extend(project_skills);
            return Ok(always_trusted);
        }

        if !self.interactive || !(self.stdin_is_tty)() {
            return Ok(always_trusted);
        }

        match self
            .run_consent_flow(&project_skills, project_dir, &repo_key)
            .as_str()
        {
            "session" => always_trusted.extend(project_skills),
            "permanent" => {
                self.store.trust(
                    &repo_key,
                    &project_dir
                        .map(|dir| dir.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                )?;
                always_trusted.extend(project_skills);
            }
            _ => {}
        }
        Ok(always_trusted)
    }

    fn run_consent_flow(
        &self,
        project_skills: &[ParsedSkill],
        project_dir: Option<&Path>,
        repo_key: &str,
    ) -> String {
        self.maybe_show_security_notice();
        self.print_consent_prompt(project_skills, project_dir, repo_key);
        self.prompt_consent()
    }

    fn maybe_show_security_notice(&self) {
        if let Some(sentinel) = &self.notice_sentinel_path
            && sentinel.exists()
        {
            return;
        }
        (self.print_fn)("");
        (self.print_fn)(
            "Security notice: Skills inject instructions into the agent's system prompt.",
        );
        (self.print_fn)(
            "  Only load skills from sources you trust. Registry skills at tier 'verified' or 'official' have been audited.",
        );
        (self.print_fn)("");
        if let Some(sentinel) = &self.notice_sentinel_path {
            if let Some(parent) = sentinel.parent() {
                let _ = fs::create_dir_all(parent);
            }
            let _ = fs::write(sentinel, []);
        }
    }

    fn print_consent_prompt(
        &self,
        project_skills: &[ParsedSkill],
        project_dir: Option<&Path>,
        repo_key: &str,
    ) {
        let print = &self.print_fn;
        print("");
        print(&"=".repeat(60));
        print("  SKILL TRUST REQUIRED");
        print(&"=".repeat(60));
        print("");
        let project_label = project_dir
            .map(|dir| dir.to_string_lossy().into_owned())
            .unwrap_or_else(|| "this project".to_string());
        print(&format!(
            "  The project at {project_label} wants to load {} skill(s)",
            project_skills.len()
        ));
        print("  that will inject instructions into the agent's system prompt.");
        if !repo_key.is_empty() {
            print(&format!("  Source: {repo_key}"));
        }
        print("");
        print("  Skills requesting access:");
        for skill in project_skills {
            print(&format!("    • {}", skill.name));
            print(&format!("      \"{}\"", skill.description));
            print(&format!("      {}", skill.location));
        }
        print("");
        print("  Options:");
        print("    1) Trust this session only");
        print("    2) Trust permanently  — remember for future runs");
        print("    3) Deny              — skip all project-scope skills from this repo");
        print(&"─".repeat(60));
    }

    fn prompt_consent(&self) -> String {
        loop {
            let Ok(choice) = (self.input_fn)("Select option (1-3): ") else {
                return "denied".to_string();
            };
            match choice.trim() {
                "1" => return "session".to_string(),
                "2" => return "permanent".to_string(),
                "3" => return "denied".to_string(),
                _ => (self.print_fn)("Invalid choice. Enter 1, 2, or 3."),
            }
        }
    }
}

fn default_notice_sentinel_path() -> Option<PathBuf> {
    hive_home::resolve()
        .ok()
        .map(|home| home.root.join(".skill_trust_notice_shown"))
        .or_else(|| Some(std::env::temp_dir().join(".skill_trust_notice_shown")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_store() -> (tempfile::TempDir, TrustedRepoStore) {
        let dir = tempfile::tempdir().unwrap();
        let store = TrustedRepoStore::new(dir.path().join("trusted_repos.json"));
        (dir, store)
    }

    fn make_skill(name: &str, scope: &str) -> ParsedSkill {
        ParsedSkill {
            name: name.to_string(),
            description: "Test skill".to_string(),
            location: format!("/fake/{name}/SKILL.md"),
            base_dir: format!("/fake/{name}"),
            source_scope: scope.to_string(),
            body: "Test skill instructions.".to_string(),
            ..ParsedSkill::default()
        }
    }

    fn git_project() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join(".git")).unwrap();
        dir
    }

    fn detector_for(remote: &str) -> (tempfile::TempDir, SharedTrustStore, ProjectTrustDetector) {
        let (dir, store) = temp_store();
        let store = Rc::new(store);
        let mut detector = ProjectTrustDetector::new(Rc::clone(&store));
        let remote = remote.to_string();
        detector.remote_origin = Some(Box::new(move |_| remote.clone()));
        detector.hive_home = Some(dir.path().join("hive"));
        (dir, store, detector)
    }

    struct GateHarness {
        gate: TrustGate,
        lines: Rc<RefCell<Vec<String>>>,
        sentinel: PathBuf,
    }

    fn interactive_gate(
        store: SharedTrustStore,
        input: &str,
        remote: &str,
    ) -> (tempfile::TempDir, GateHarness) {
        let dir = tempfile::tempdir().unwrap();
        let mut gate = TrustGate::new(Some(Rc::clone(&store)), true);
        let lines = Rc::new(RefCell::new(Vec::new()));
        let captured = Rc::clone(&lines);
        gate.print_fn = Box::new(move |line| captured.borrow_mut().push(line.to_string()));
        let answer = input.to_string();
        gate.input_fn = Box::new(move |_| Ok(answer.clone()));
        gate.stdin_is_tty = Box::new(|| true);
        gate.stdout_is_tty = Box::new(|| true);
        gate.detector.remote_origin = Some(Box::new({
            let remote = remote.to_string();
            move |_| remote.clone()
        }));
        gate.detector.hive_home = Some(dir.path().join("hive"));
        let sentinel = dir.path().join(".skill_trust_notice_shown");
        gate.notice_sentinel_path = Some(sentinel.clone());
        (
            dir,
            GateHarness {
                gate,
                lines,
                sentinel,
            },
        )
    }

    // Parity: tests/test_skill_trust.py::TestNormalizeRemoteUrl::test_ssh_scp_format
    #[test]
    fn normalize_ssh_scp_format() {
        assert_eq!(
            normalize_remote_url("git@github.com:org/repo.git"),
            "github.com/org/repo"
        );
    }

    // Parity: tests/test_skill_trust.py::TestNormalizeRemoteUrl::test_https_format
    #[test]
    fn normalize_https_format() {
        assert_eq!(
            normalize_remote_url("https://github.com/org/repo.git"),
            "github.com/org/repo"
        );
    }

    #[test]
    fn normalize_ssh_url_and_no_dot_git() {
        assert_eq!(
            normalize_remote_url("ssh://git@github.com/org/repo.git"),
            "github.com/org/repo"
        );
        assert_eq!(
            normalize_remote_url("https://github.com/org/repo"),
            "github.com/org/repo"
        );
        assert_eq!(
            normalize_remote_url("https://github.com/org/repo/"),
            "github.com/org/repo"
        );
    }

    // Parity: tests/test_skill_trust.py::TestNormalizeRemoteUrl::test_lowercased
    #[test]
    fn normalize_lowercases() {
        assert_eq!(
            normalize_remote_url("git@GitHub.COM:Org/Repo.git"),
            "github.com/org/repo"
        );
        assert_eq!(
            normalize_remote_url("git@gitlab.com:team/project.git"),
            "gitlab.com/team/project"
        );
    }

    // Parity: tests/test_skill_trust.py::TestIsLocalhostRemote
    #[test]
    fn localhost_detection() {
        assert!(is_localhost_remote("http://localhost/org/repo"));
        assert!(is_localhost_remote("https://127.0.0.1/repo"));
        assert!(is_localhost_remote("git@localhost:org/repo"));
        assert!(!is_localhost_remote("https://github.com/org/repo"));
    }

    // Parity: tests/test_skill_trust.py::TestTrustedRepoStore
    #[test]
    fn trust_store_roundtrip_and_schema() {
        let (dir, store) = temp_store();
        assert!(!store.is_trusted("github.com/org/repo"));
        store.trust("github.com/org/repo", "/some/path").unwrap();
        assert!(store.is_trusted("github.com/org/repo"));
        assert_eq!(store.list_entries().len(), 1);

        let reopened = TrustedRepoStore::new(dir.path().join("trusted_repos.json"));
        assert!(reopened.is_trusted("github.com/org/repo"));

        let text = fs::read_to_string(dir.path().join("trusted_repos.json")).unwrap();
        let raw: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(raw["version"], 1);
        assert_eq!(raw["entries"][0]["repo_key"], "github.com/org/repo");
        assert!(
            raw["entries"][0]["added_at"]
                .as_str()
                .unwrap()
                .ends_with("+00:00")
        );
        assert!(!text.contains("trusted.tmp"));
    }

    // Verifier REG-013: a failed save is an error, not a silent success.
    #[cfg(unix)]
    #[test]
    fn trust_save_failure_is_reported() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let store = TrustedRepoStore::new(dir.path().join("trusted_repos.json"));
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o555)).unwrap();
        let result = store.trust("github.com/org/repo", "/p");
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o755)).unwrap();
        assert!(result.is_err(), "save failure must surface: {result:?}");
    }

    // Parity: tests/test_skill_trust.py::TestTrustedRepoStore::test_revoke
    #[test]
    fn revoke_entry() {
        let (_dir, store) = temp_store();
        store.trust("github.com/org/repo", "").unwrap();
        assert!(store.revoke("github.com/org/repo").unwrap());
        assert!(!store.is_trusted("github.com/org/repo"));
        assert!(!store.revoke("github.com/nobody/nowhere").unwrap());
    }

    // Parity: tests/test_skill_trust.py::TestTrustedRepoStore::test_corrupted_json_recovers_gracefully
    #[test]
    fn corrupt_store_starts_empty() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("trusted.json");
        fs::write(&path, "{not valid json{{").unwrap();
        let store = TrustedRepoStore::new(path);
        assert!(!store.is_trusted("github.com/any/repo"));
    }

    // Parity: tests/test_skill_trust.py::TestTrustedRepoStore::test_list_entries
    #[test]
    fn list_entries_preserves_order() {
        let (_dir, store) = temp_store();
        store.trust("github.com/a/b", "").unwrap();
        store.trust("github.com/c/d", "").unwrap();
        let keys: Vec<String> = store
            .list_entries()
            .into_iter()
            .map(|entry| entry.repo_key)
            .collect();
        assert_eq!(keys, ["github.com/a/b", "github.com/c/d"]);
    }

    // Parity: tests/test_skill_trust.py::TestProjectTrustDetector
    #[test]
    fn detector_always_trusts_absent_or_plain_directories() {
        let (_dir, _store, detector) = detector_for("");
        assert_eq!(
            detector.classify(None).0,
            ProjectTrustClassification::AlwaysTrusted
        );
        let missing = tempfile::tempdir().unwrap().path().join("missing");
        assert_eq!(
            detector.classify(Some(&missing)).0,
            ProjectTrustClassification::AlwaysTrusted
        );
        let plain = tempfile::tempdir().unwrap();
        assert_eq!(
            detector.classify(Some(plain.path())).0,
            ProjectTrustClassification::AlwaysTrusted
        );
    }

    #[test]
    fn detector_trusts_no_remote_and_localhost() {
        let project = git_project();
        let (_dir, _store, detector) = detector_for("");
        assert_eq!(
            detector.classify(Some(project.path())).0,
            ProjectTrustClassification::AlwaysTrusted
        );

        let (_dir, _store, detector) = detector_for("http://localhost/org/repo.git");
        assert_eq!(
            detector.classify(Some(project.path())).0,
            ProjectTrustClassification::AlwaysTrusted
        );
    }

    // Parity: tests/test_skill_trust.py::TestProjectTrustDetector::test_trusted_by_store
    #[test]
    fn detector_trusts_remembered_repo() {
        let project = git_project();
        let (_dir, store, detector) = detector_for("git@github.com:trusted/repo.git");
        store.trust("github.com/trusted/repo", "").unwrap();
        let (classification, key) = detector.classify(Some(project.path()));
        assert_eq!(classification, ProjectTrustClassification::TrustedByUser);
        assert_eq!(key, "github.com/trusted/repo");
    }

    // Parity: tests/test_skill_trust.py::TestProjectTrustDetector::test_unknown_remote_untrusted
    #[test]
    fn detector_unknown_remote_is_untrusted() {
        let project = git_project();
        let (_dir, _store, detector) = detector_for("https://github.com/stranger/repo.git");
        let (classification, key) = detector.classify(Some(project.path()));
        assert_eq!(classification, ProjectTrustClassification::Untrusted);
        assert_eq!(key, "github.com/stranger/repo");
    }

    // Parity: tests/test_skill_trust.py::TestProjectTrustDetector::test_own_remotes_env_var
    #[test]
    fn own_remotes_file_marks_trusted() {
        let project = git_project();
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join("own_remotes"),
            "# mine\ngithub.com/myorg/*\n",
        )
        .unwrap();
        let (trust_dir, store) = temp_store();
        let _ = trust_dir;
        let mut detector = ProjectTrustDetector::new(Rc::new(store));
        detector.remote_origin = Some(Box::new(|_| "git@github.com:myorg/myrepo.git".to_string()));
        detector.hive_home = Some(dir.path().to_path_buf());
        assert_eq!(
            detector.classify(Some(project.path())).0,
            ProjectTrustClassification::AlwaysTrusted
        );
    }

    // Parity: tests/test_skill_trust.py::TestTrustGate
    #[test]
    fn gate_passes_non_project_scopes_without_project_skills() {
        let (_dir, store) = temp_store();
        let gate = TrustGate::new(Some(Rc::new(store)), false);
        let result = gate
            .filter_and_gate(
                vec![
                    make_skill("fw", "framework"),
                    make_skill("usr", "user"),
                    make_skill("preset", "preset"),
                ],
                None,
            )
            .unwrap();
        let names: Vec<&str> = result.iter().map(|skill| skill.name.as_str()).collect();
        assert_eq!(names, ["fw", "usr", "preset"]);
    }

    // Parity: tests/test_skill_trust.py::TestTrustGate::test_untrusted_headless_skips_and_logs
    #[test]
    fn gate_headless_skips_untrusted_project_skills() {
        let project = git_project();
        let (_dir, store) = temp_store();
        let mut gate = TrustGate::new(Some(Rc::new(store)), false);
        gate.detector.remote_origin = Some(Box::new(|_| {
            "https://github.com/stranger/evil.git".to_string()
        }));
        let result = gate
            .filter_and_gate(
                vec![make_skill("evil-skill", "project")],
                Some(project.path()),
            )
            .unwrap();
        assert!(result.is_empty());
    }

    // Parity: tests/test_skill_trust.py::TestTrustGate::test_trusted_project_skills_pass
    #[test]
    fn gate_trusted_project_skills_pass() {
        let project = git_project();
        let (_dir, store) = temp_store();
        let store = Rc::new(store);
        store.trust("github.com/trusted/repo", "").unwrap();
        let mut gate = TrustGate::new(Some(Rc::clone(&store)), false);
        gate.detector.remote_origin =
            Some(Box::new(|_| "git@github.com:trusted/repo.git".to_string()));
        let result = gate
            .filter_and_gate(
                vec![make_skill("proj-skill", "project")],
                Some(project.path()),
            )
            .unwrap();
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].name, "proj-skill");
    }

    // Parity: tests/test_skill_trust.py::TestTrustGate::test_interactive_consent_session_only
    #[test]
    fn gate_session_consent_does_not_persist() {
        let project = git_project();
        let (_dir, store) = temp_store();
        let store = Rc::new(store);
        let (_gate_dir, harness) = interactive_gate(
            Rc::clone(&store),
            "1",
            "https://github.com/stranger/repo.git",
        );
        let result = harness
            .gate
            .filter_and_gate(
                vec![make_skill("session-skill", "project")],
                Some(project.path()),
            )
            .unwrap();
        assert_eq!(result.len(), 1);
        assert!(!store.is_trusted("github.com/stranger/repo"));
    }

    // Parity: tests/test_skill_trust.py::TestTrustGate::test_interactive_consent_permanent
    #[test]
    fn gate_permanent_consent_persists() {
        let project = git_project();
        let (_dir, store) = temp_store();
        let store = Rc::new(store);
        let (_gate_dir, harness) = interactive_gate(
            Rc::clone(&store),
            "2",
            "https://github.com/stranger/repo.git",
        );
        let result = harness
            .gate
            .filter_and_gate(
                vec![make_skill("perm-skill", "project")],
                Some(project.path()),
            )
            .unwrap();
        assert_eq!(result.len(), 1);
        assert!(store.is_trusted("github.com/stranger/repo"));
    }

    // Parity: tests/test_skill_trust.py::TestTrustGate::test_interactive_consent_deny
    #[test]
    fn gate_denied_consent_drops_project_skills() {
        let project = git_project();
        let (_dir, store) = temp_store();
        let (_gate_dir, harness) =
            interactive_gate(Rc::new(store), "3", "https://github.com/stranger/repo.git");
        let result = harness
            .gate
            .filter_and_gate(
                vec![make_skill("bad-skill", "project")],
                Some(project.path()),
            )
            .unwrap();
        assert!(result.is_empty());
    }

    // Parity: tests/test_skill_trust.py::TestTrustGate::test_keyboard_interrupt_treated_as_deny
    #[test]
    fn gate_input_error_denies() {
        let project = git_project();
        let (_dir, store) = temp_store();
        let (_gate_dir, mut harness) =
            interactive_gate(Rc::new(store), "3", "https://github.com/stranger/repo.git");
        harness.gate.input_fn = Box::new(|_| Err("interrupted".to_string()));
        let result = harness
            .gate
            .filter_and_gate(
                vec![make_skill("interrupted-skill", "project")],
                Some(project.path()),
            )
            .unwrap();
        assert!(result.is_empty());
    }

    // Parity: tests/test_skill_trust.py::TestTrustGate::test_security_notice_shown_once
    #[test]
    fn security_notice_is_shown_once() {
        let project = git_project();
        let (_dir, store) = temp_store();
        let (_gate_dir, harness) =
            interactive_gate(Rc::new(store), "3", "https://github.com/stranger/repo.git");
        assert!(!harness.sentinel.exists());
        harness
            .gate
            .filter_and_gate(
                vec![make_skill("notice-skill", "project")],
                Some(project.path()),
            )
            .unwrap();
        assert!(harness.sentinel.exists());
        assert!(
            harness
                .lines
                .borrow()
                .iter()
                .any(|line| line.contains("Security notice"))
        );

        harness.lines.borrow_mut().clear();
        harness
            .gate
            .filter_and_gate(
                vec![make_skill("notice-skill-2", "project")],
                Some(project.path()),
            )
            .unwrap();
        assert!(
            !harness
                .lines
                .borrow()
                .iter()
                .any(|line| line.contains("Security notice"))
        );
    }

    // Parity: tests/test_skill_trust.py::TestTrustGate::test_mixed_scopes_only_project_gated
    #[test]
    fn mixed_scopes_only_project_is_gated() {
        let project = git_project();
        let (_dir, store) = temp_store();
        let (_gate_dir, harness) =
            interactive_gate(Rc::new(store), "3", "https://github.com/stranger/repo.git");
        let result = harness
            .gate
            .filter_and_gate(
                vec![
                    make_skill("fw", "framework"),
                    make_skill("usr", "user"),
                    make_skill("proj", "project"),
                ],
                Some(project.path()),
            )
            .unwrap();
        let names: Vec<&str> = result.iter().map(|skill| skill.name.as_str()).collect();
        assert!(names.contains(&"fw"));
        assert!(names.contains(&"usr"));
        assert!(!names.contains(&"proj"));
    }

    #[test]
    fn gate_no_project_dir_trusts_local_repo() {
        let project = git_project();
        let (_dir, store) = temp_store();
        let gate = TrustGate::new(Some(Rc::new(store)), false);
        let result = gate
            .filter_and_gate(vec![make_skill("local", "project")], Some(project.path()))
            .unwrap();
        assert_eq!(result.len(), 1);
    }
}
