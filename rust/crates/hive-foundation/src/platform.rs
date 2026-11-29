//! Platform launchers and identifiers.
//!
//! Trace: FND-07. Reference: `go_hive/go-hive/internal/platform`; upstream
//! `framework/server/routes_sessions.py` reveal path uses `open`/`explorer`/`xdg-open`.

use std::io;
use std::path::Path;
use std::process::Command;

/// e.g. `darwin/aarch64`.
pub fn platform_tag() -> String {
    format!("{}/{}", std::env::consts::OS, std::env::consts::ARCH)
}

/// The launcher used for "reveal in file manager", matching upstream.
pub fn open_launcher() -> &'static str {
    match std::env::consts::OS {
        "macos" => "open",
        "windows" => "explorer",
        _ => "xdg-open",
    }
}

/// Launch the platform opener for `path` and reap it in the background.
///
/// Upstream uses `Popen` without waiting; success only means the launcher
/// was spawned (R-021).
pub fn open_path(path: &Path) -> io::Result<()> {
    let mut child = Command::new(open_launcher()).arg(path).spawn()?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tag_has_os_and_arch() {
        let tag = platform_tag();
        assert!(tag.contains('/'));
        assert!(tag.starts_with(std::env::consts::OS));
    }

    #[test]
    fn launcher_matches_platform() {
        let expected = match std::env::consts::OS {
            "macos" => "open",
            "windows" => "explorer",
            _ => "xdg-open",
        };
        assert_eq!(open_launcher(), expected);
    }
}
