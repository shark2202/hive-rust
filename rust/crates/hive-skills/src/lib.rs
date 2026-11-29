//! Hive agent skills: SKILL.md parsing, discovery, trust gating, overrides,
//! catalog rendering, installation, hot reload and tool gating.
//!
//! Trace: DATA-07. Upstream: `framework/skills/` (parser, models, discovery,
//! trust, overrides, config, defaults, catalog, manager, installer,
//! install_requests, live_reload, tool_gating, registry, skill_writer,
//! validator, skill_errors). Reference: `go_hive/go-hive/internal/skills`.
//!
//! Parity: observable boundaries follow the Python implementation (ADR-003).
//! Logging itself is not a contract (ADR-003), so diagnostics are exposed as
//! structured [`errors::SkillError`] values and startup lines instead of
//! emitted log records.
//!
//! R-016: every caller-controlled path that reaches the filesystem is confined
//! to its scope root (skill names are single segments; `skill_files` paths are
//! relative and cannot contain `..`; clone subdirectories are re-checked after
//! resolving symlinks).

#![forbid(unsafe_code)]

pub mod bundled;
pub mod catalog;
pub mod config;
pub mod defaults;
pub mod discovery;
pub mod errors;
pub mod external;
pub mod install_requests;
pub mod installer;
pub mod live_reload;
pub mod manager;
pub mod models;
pub mod overrides;
pub mod parser;
pub mod pyutil;
pub mod registry;
pub mod skill_writer;
pub mod tool_gating;
pub mod trust;
pub mod validator;
pub mod watcher;

pub use bundled::{BundledDirs, ensure_bundled};
pub use catalog::SkillCatalog;
pub use config::{DefaultSkillConfig, SkillsConfig};
pub use defaults::{DATA_BUFFER_KEYS, DEFAULT_SKILL_REGISTRY, DefaultSkillManager};
pub use discovery::{DiscoveryConfig, ExtraScope, SkillDiscovery};
pub use errors::{SkillError, SkillErrorCode};
pub use install_requests::{
    InstallFile, InstallRequest, RequestDecided, RequestError, RequestNotFound, add_request,
    draft_of, mark_decided, pending_request, pending_requests,
};
pub use installer::{
    InstallHooks, fork_skill, install_from_git, install_from_registry, maybe_show_install_notice,
    remove_installed_skill, user_skills_dir,
};
pub use live_reload::{
    LiveQueenSession, LiveSessionManager, ManagerReloadAdapter, ReloadReport, ReloadTarget,
    ReloadableSkillsManager, SkillReloader, live_skill_runtimes, reload_live_skills,
    reload_live_skills_report, reload_runtimes, reload_runtimes_report,
};
pub use manager::{SkillsManager, SkillsManagerConfig};
pub use models::{ParsedSkill, SkillEntry, SkillScope, TrustStatus};
pub use overrides::{OverrideEntry, Provenance, SkillOverrideStore, utc_now};
pub use parser::{parse_skill_md, try_fix_yaml};
pub use registry::{GitSource, RegistryClient};
pub use skill_writer::{SkillDraft, SkillFile, build_draft, remove_skill, write_skill};
pub use tool_gating::{augment_catalog_for_tools, augment_catalog_for_tools_with_root};
pub use trust::{
    ProjectTrustClassification, ProjectTrustDetector, TrustGate, TrustedRepoEntry,
    TrustedRepoStore, is_localhost_remote, normalize_remote_url,
};
pub use validator::{ValidationResult, validate_strict};
pub use watcher::{FileStamp, WatchSnapshot, WatchTargets, Watcher, WatcherOptions};
