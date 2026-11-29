//! Correlation tokens for Sentinel escalations.
//!
//! An escalation sent to a messaging channel carries a short, opaque
//! `(ref: …)` footer. When the user replies, the token routes the reply back to
//! the exact escalation (and thus the colony/session it belongs to).
//!
//! The token is an HMAC of the `escalation_id` under a per-install secret, so
//! it is opaque, unforgeable and deterministic: the inbound side verifies by
//! recompute plus constant-time compare rather than by trusting the wire value.
//! The secret lives at `$HIVE_HOME/sentinel_secret` (0600), created lazily on
//! first use.
//!
//! Parity: `framework/sentinel/token.py`.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use hive_home::Home;
use regex::Regex;

use crate::pycompat::{
    base32_no_pad_lower, base64_decode, base64_encode, constant_time_eq, hmac_sha256, random_secret,
};

/// Number of base32 characters kept from the HMAC digest.
pub const TOKEN_LEN: usize = 16;

const SECRET_FILENAME: &str = "sentinel_secret";

fn ref_pattern() -> &'static Regex {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    PATTERN.get_or_init(|| {
        // base32 alphabet is A-Z2-7; the token is lowercased, so match a-z2-7.
        Regex::new(r"(?i)ref:\s*([a-z2-7]{6,32})").expect("INFALLIBLE: static regex")
    })
}

fn strip_pattern() -> &'static Regex {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    PATTERN.get_or_init(|| {
        Regex::new(r"(?i)\(?\s*ref:\s*[a-z2-7]{6,32}\s*\)?").expect("INFALLIBLE: static regex")
    })
}

/// Owns the per-install HMAC secret and the token lifecycle.
#[derive(Debug)]
pub struct TokenManager {
    secret_path: PathBuf,
    cached: Mutex<Option<Vec<u8>>>,
}

impl TokenManager {
    /// A manager whose secret lives under `home`.
    pub fn new(home: &Home) -> Self {
        Self::with_secret_path(home.root.join(SECRET_FILENAME))
    }

    /// A manager with an explicit secret path.
    pub fn with_secret_path(path: impl Into<PathBuf>) -> Self {
        Self {
            secret_path: path.into(),
            cached: Mutex::new(None),
        }
    }

    /// The process-wide manager under the resolved `HIVE_HOME`.
    pub fn global() -> Arc<TokenManager> {
        static GLOBAL: OnceLock<Arc<TokenManager>> = OnceLock::new();
        Arc::clone(GLOBAL.get_or_init(|| Arc::new(TokenManager::new(&crate::store::global_home()))))
    }

    /// The secret path (tests re-point it).
    pub fn secret_path(&self) -> &Path {
        &self.secret_path
    }

    /// Pin the HMAC secret in memory. Used by embedders that provision the
    /// secret out of band and by tests that need deterministic tokens.
    pub fn set_secret(&self, secret: Vec<u8>) {
        let mut cached = self
            .cached
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *cached = Some(secret);
    }

    /// Drop the cached secret so the next call reloads (or regenerates) it.
    pub fn reset_secret_cache(&self) {
        let mut cached = self
            .cached
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *cached = None;
    }

    fn load_or_create_secret(&self) -> Vec<u8> {
        let mut cached = self
            .cached
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(secret) = cached.as_ref() {
            return secret.clone();
        }

        if let Ok(data) = fs::read(&self.secret_path) {
            let text = String::from_utf8_lossy(&data);
            let trimmed = text.trim();
            if !trimmed.is_empty() {
                if let Some(decoded) = base64_decode(trimmed).filter(|bytes| !bytes.is_empty()) {
                    *cached = Some(decoded.clone());
                    return decoded;
                }
                crate::store::warn(&format!(
                    "sentinel: could not decode secret at {}, regenerating",
                    self.secret_path.display()
                ));
            }
        }

        let secret = random_secret();
        // A planted symlink must never be written through: fall back to an
        // in-memory secret for this run (tokens still work until restart).
        let is_symlink = fs::symlink_metadata(&self.secret_path)
            .map(|metadata| metadata.file_type().is_symlink())
            .unwrap_or(false);
        if is_symlink {
            crate::store::warn(&format!(
                "sentinel: refusing to write through symlink at {}; using ephemeral secret",
                self.secret_path.display()
            ));
        } else if let Some(parent) = self.secret_path.parent() {
            if let Err(error) = fs::create_dir_all(parent) {
                crate::store::warn(&format!(
                    "sentinel: could not persist secret; using ephemeral: {error}"
                ));
            } else if let Err(error) = write_secret_file(&self.secret_path, &secret) {
                crate::store::warn(&format!(
                    "sentinel: could not persist secret; using ephemeral: {error}"
                ));
            }
        }
        *cached = Some(secret.clone());
        secret
    }

    /// Deterministic opaque token for an escalation id.
    pub fn make_token(&self, escalation_id: &str) -> String {
        let secret = self.load_or_create_secret();
        let mac = hmac_sha256(&secret, escalation_id.as_bytes());
        let encoded = base32_no_pad_lower(&mac);
        encoded.chars().take(TOKEN_LEN).collect()
    }

    /// Constant-time check that `token` matches `escalation_id`.
    pub fn verify_token(&self, token: Option<&str>, escalation_id: &str) -> bool {
        let Some(token) = token.filter(|text| !text.is_empty()) else {
            return false;
        };
        let presented = token.to_ascii_lowercase();
        let expected = self.make_token(escalation_id);
        constant_time_eq(presented.as_bytes(), expected.as_bytes())
    }
}

fn write_secret_file(path: &Path, secret: &[u8]) -> std::io::Result<()> {
    let encoded = base64_encode(secret);
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    file.write_all(encoded.as_bytes())?;
    file.flush()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

/// Pull a `(ref: …)` token out of a free-text reply.
pub fn extract_token(text: Option<&str>) -> Option<String> {
    let text = text.filter(|value| !value.is_empty())?;
    let captures = ref_pattern().captures(text)?;
    Some(captures.get(1)?.as_str().to_ascii_lowercase())
}

/// Render the footer appended to an outbound escalation message.
pub fn format_ref(token: &str) -> String {
    format!("(ref: {token})")
}

/// Remove the `(ref: …)` footer from a reply so it is not fed to the queen.
pub fn strip_ref(text: Option<&str>) -> String {
    let Some(text) = text else {
        return String::new();
    };
    let replaced = strip_pattern().replace_all(text, "");
    replaced.trim().to_string()
}

// ----- package-level helpers backed by the global manager -------------------

/// `make_token` under the default install secret.
pub fn make_token(escalation_id: &str) -> String {
    TokenManager::global().make_token(escalation_id)
}

/// `verify_token` under the default install secret.
pub fn verify_token(token: Option<&str>, escalation_id: &str) -> bool {
    TokenManager::global().verify_token(token, escalation_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_tokens() -> (tempfile::TempDir, TokenManager) {
        let dir = tempfile::tempdir().expect("tempdir");
        let manager = TokenManager::with_secret_path(dir.path().join(SECRET_FILENAME));
        manager.set_secret(vec![0u8; 32]);
        (dir, manager)
    }

    // Parity: test_sentinel_token.py::test_token_round_trips
    #[test]
    fn token_round_trips() {
        let (_dir, tokens) = test_tokens();
        let token = tokens.make_token("esc_abc123");
        assert!(tokens.verify_token(Some(&token), "esc_abc123"));
    }

    // Parity: classifier/token known answers from the Python reference.
    #[test]
    fn token_matches_python_known_answers() {
        let (_dir, tokens) = test_tokens();
        let cases = [
            ("esc_abc123", "xxljbrwdb52qaoq7"),
            ("esc_x", "hokz3jljqgqppbrj"),
        ];
        for (escalation_id, expected) in cases {
            assert_eq!(tokens.make_token(escalation_id), expected);
        }
    }

    // Parity: test_sentinel_token.py::test_token_is_deterministic
    #[test]
    fn token_is_deterministic_and_distinct_per_id() {
        let (_dir, tokens) = test_tokens();
        assert_eq!(tokens.make_token("esc_x"), tokens.make_token("esc_x"));
        assert_ne!(tokens.make_token("esc_a"), tokens.make_token("esc_b"));
    }

    // Parity: test_sentinel_token.py::test_verify_rejects_wrong_id / tampered / empty
    #[test]
    fn verify_rejects_wrong_tampered_and_empty() {
        let (_dir, tokens) = test_tokens();
        let token = tokens.make_token("esc_a");
        assert!(!tokens.verify_token(Some(&token), "esc_b"));
        assert!(!tokens.verify_token(None, "esc_a"));
        assert!(!tokens.verify_token(Some(""), "esc_a"));
        let replacement = if token.starts_with('x') { "y" } else { "x" };
        let tampered = format!("{replacement}{}", &token[1..]);
        assert!(!tokens.verify_token(Some(&tampered), "esc_a"));
        // Case-insensitive verification.
        assert!(tokens.verify_token(Some(&token.to_ascii_uppercase()), "esc_a"));
    }

    // Parity: test_sentinel_token.py::test_extract_token_from_reply / missing
    #[test]
    fn extract_and_strip_ref() {
        let (_dir, tokens) = test_tokens();
        let token = tokens.make_token("esc_a");
        let reply = format!("Yes go ahead {}", format_ref(&token));
        assert_eq!(extract_token(Some(&reply)), Some(token.clone()));
        assert_eq!(extract_token(Some("just a normal reply")), None);
        assert_eq!(extract_token(None), None);
        assert_eq!(extract_token(Some("")), None);
        assert_eq!(strip_ref(Some(&reply)), "Yes go ahead");
        assert_eq!(strip_ref(None), "");
        // Non-ASCII around the footer is preserved (R-013).
        let unicode = format!("继续 🙂 {}", format_ref(&token));
        assert_eq!(extract_token(Some(&unicode)), Some(token));
        assert_eq!(strip_ref(Some(&unicode)), "继续 🙂");
    }

    // Parity-exempt: token.py has no case-normalisation test.
    #[test]
    fn extract_is_case_insensitive() {
        let (_dir, tokens) = test_tokens();
        let token = tokens.make_token("esc_a");
        let upper = format!("REF: {}", token.to_ascii_uppercase());
        assert_eq!(extract_token(Some(&upper)), Some(token));
    }

    // Parity-exempt: token.py::_load_or_create_secret has no Python test; this
    // asserts the 0600 per-install file lifecycle directly.
    #[cfg(unix)]
    #[test]
    fn secret_created_lazily_with_0600_and_reloaded() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join(SECRET_FILENAME);
        let first = TokenManager::with_secret_path(&path);
        let token = first.make_token("esc_a");
        let metadata = fs::metadata(&path).expect("secret exists");
        assert_eq!(metadata.permissions().mode() & 0o777, 0o600);
        assert_eq!(token.len(), TOKEN_LEN);

        let second = TokenManager::with_secret_path(&path);
        assert!(second.verify_token(Some(&token), "esc_a"));
    }

    // Parity-exempt: Go-only filesystem hardening; a planted symlink must not
    // be written through.
    #[cfg(unix)]
    #[test]
    fn secret_refuses_symlink() {
        let dir = tempfile::tempdir().expect("tempdir");
        let target = dir.path().join("target.txt");
        fs::write(&target, b"unchanged").expect("write target");
        let link = dir.path().join(SECRET_FILENAME);
        std::os::unix::fs::symlink(&target, &link).expect("symlink");
        let tokens = TokenManager::with_secret_path(&link);
        let _ = tokens.make_token("esc_link");
        assert_eq!(fs::read(&target).expect("read target"), b"unchanged");
    }

    #[test]
    fn concurrent_tokens_are_stable() {
        use std::sync::Arc;
        use std::thread;

        let (dir, tokens) = test_tokens();
        let tokens = Arc::new(tokens);
        let mut handles = Vec::new();
        for _ in 0..8 {
            let tokens = Arc::clone(&tokens);
            handles.push(thread::spawn(move || {
                for index in 0..32 {
                    let id = format!("esc_{index}");
                    let token = tokens.make_token(&id);
                    assert!(tokens.verify_token(Some(&token), &id));
                }
            }));
        }
        for handle in handles {
            handle.join().expect("thread");
        }
        drop(dir);
    }
}
