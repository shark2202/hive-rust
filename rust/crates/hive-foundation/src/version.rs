//! Version constants.
//!
//! Trace: FND-02, REL-01. Upstream: `core/hive/__init__.py` (`__version__`
//! from package metadata), `core/pyproject.toml` (1.0.15).

/// This port's version, `<upstream>-rs.<n>`.
pub const VERSION: &str = "1.0.15-rs.1";
/// The upstream package and version.
pub const UPSTREAM: &str = "aden-hive 1.0.15";
/// The pinned upstream commit.
pub const UPSTREAM_COMMIT: &str = "530c47564a624af8c4731dc978a65b9820cbc6e5";

/// `hive --version` text: `<program> <version>`.
pub fn version_line(program: &str) -> String {
    format!("{program} {VERSION}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_line_matches_cli_shape() {
        assert_eq!(version_line("hive"), "hive 1.0.15-rs.1");
        assert_eq!(version_line("hive-cred"), "hive-cred 1.0.15-rs.1");
    }

    #[test]
    fn upstream_pin_is_documented() {
        assert_eq!(UPSTREAM, "aden-hive 1.0.15");
        assert_eq!(UPSTREAM_COMMIT.len(), 40);
    }
}
