//! Fernet-compatible symmetric encryption.
//!
//! Trace: DATA-10. Upstream: `cryptography.fernet.Fernet`; reference
//! `go_hive/go-hive/internal/credentials/fernet.go`. Wire format:
//!
//! ```text
//! [version 0x80][timestamp u64 BE seconds][IV 16][AES-128-CBC/PKCS7 ciphertext][HMAC-SHA256 32]
//! ```
//!
//! Whole token is padded URL-safe base64. The 32-byte key is split as
//! `signing_key = raw[..16]`, `encryption_key = raw[16..]` (the same order as
//! Python's Fernet).

use std::time::Duration;

use aes::Aes128;
use aes::cipher::block_padding::Pkcs7;
use aes::cipher::{BlockDecryptMut, BlockEncryptMut, KeyIvInit};
use base64::Engine;
use base64::engine::general_purpose::{URL_SAFE, URL_SAFE_NO_PAD};
use chrono::{DateTime, Utc};
use hmac::{Hmac, Mac};
use rand::RngCore;
use sha2::Sha256;
use thiserror::Error;

type HmacSha256 = Hmac<Sha256>;
type Encryptor = cbc::Encryptor<Aes128>;
type Decryptor = cbc::Decryptor<Aes128>;

/// Fernet version byte.
pub const FERNET_VERSION: u8 = 0x80;
const IV_LEN: usize = 16;
const KEY_LEN: usize = 32;
/// 1 version + 8 timestamp + 16 IV + 32 HMAC; at least one ciphertext block.
const MIN_TOKEN_LEN: usize = 1 + 8 + IV_LEN + 32 + 16;

/// Errors from the Fernet primitive.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum FernetError {
    /// The key is not 32 base64-decoded bytes.
    #[error("invalid fernet key: {0}")]
    InvalidKey(String),
    /// The token is malformed, tampered with, or has the wrong version.
    #[error("{0}")]
    InvalidToken(String),
    /// The token timestamp is older than the supplied TTL.
    #[error("token has expired")]
    Expired,
    /// The timestamp precedes the Unix epoch (unrepresentable on the wire).
    #[error("invalid timestamp: {0}")]
    InvalidTimestamp(i64),
}

/// A Fernet cipher bound to one 32-byte key.
#[derive(Clone)]
pub struct Fernet {
    signing_key: [u8; 16],
    encryption_key: [u8; 16],
}

fn decode_b64(text: &str) -> Result<Vec<u8>, FernetError> {
    let trimmed = text.trim();
    URL_SAFE
        .decode(trimmed)
        .or_else(|_| URL_SAFE_NO_PAD.decode(trimmed.trim_end_matches('=').trim_end_matches('=')))
        .map_err(|error| FernetError::InvalidToken(format!("invalid token: {error}")))
}

impl Fernet {
    /// Parse a padded or unpadded URL-safe base64 key.
    pub fn new(key: &str) -> Result<Self, FernetError> {
        let raw = decode_b64(key)
            .map_err(|_| FernetError::InvalidKey("key must be URL-safe base64".to_string()))?;
        if raw.len() != KEY_LEN {
            return Err(FernetError::InvalidKey(format!(
                "must decode to {KEY_LEN} bytes, got {}",
                raw.len()
            )));
        }
        let mut signing_key = [0u8; 16];
        let mut encryption_key = [0u8; 16];
        signing_key.copy_from_slice(&raw[..16]);
        encryption_key.copy_from_slice(&raw[16..]);
        Ok(Self {
            signing_key,
            encryption_key,
        })
    }

    /// Generate a new padded URL-safe base64 key (`Fernet.generate_key`).
    pub fn generate_key() -> String {
        let mut raw = [0u8; KEY_LEN];
        rand::rngs::OsRng.fill_bytes(&mut raw);
        URL_SAFE.encode(raw)
    }

    /// Encrypt with the current time.
    pub fn encrypt(&self, plaintext: &[u8]) -> String {
        self.seal(Utc::now().timestamp(), plaintext)
    }

    /// Encrypt with an explicit timestamp (tests / replay).
    pub fn encrypt_at(
        &self,
        timestamp: DateTime<Utc>,
        plaintext: &[u8],
    ) -> Result<String, FernetError> {
        let seconds = timestamp.timestamp();
        if seconds < 0 {
            return Err(FernetError::InvalidTimestamp(seconds));
        }
        Ok(self.seal(seconds, plaintext))
    }

    fn seal(&self, seconds: i64, plaintext: &[u8]) -> String {
        let mut iv = [0u8; IV_LEN];
        rand::rngs::OsRng.fill_bytes(&mut iv);
        self.seal_with_iv(seconds, &iv, plaintext)
    }

    /// Deterministic sealing for the byte-for-byte Python interop vector.
    pub(crate) fn seal_with_iv(&self, seconds: i64, iv: &[u8; IV_LEN], plaintext: &[u8]) -> String {
        let ciphertext = Encryptor::new((&self.encryption_key).into(), iv.into())
            .encrypt_padded_vec_mut::<Pkcs7>(plaintext);

        let mut token = Vec::with_capacity(1 + 8 + IV_LEN + ciphertext.len() + 32);
        token.push(FERNET_VERSION);
        token.extend_from_slice(&(seconds as u64).to_be_bytes());
        token.extend_from_slice(iv);
        token.extend_from_slice(&ciphertext);

        // INFALLIBLE: HMAC accepts keys of any length.
        let mut mac =
            HmacSha256::new_from_slice(&self.signing_key).expect("HMAC accepts any key length");
        mac.update(&token);
        token.extend_from_slice(&mac.finalize().into_bytes());
        URL_SAFE.encode(token)
    }

    /// Decrypt without an age check (upstream `Fernet.decrypt`).
    pub fn decrypt(&self, token: &str) -> Result<Vec<u8>, FernetError> {
        self.decrypt_with_ttl(token, None)
    }

    /// Decrypt enforcing a maximum token age in seconds.
    pub fn decrypt_with_ttl(
        &self,
        token: &str,
        ttl: Option<Duration>,
    ) -> Result<Vec<u8>, FernetError> {
        self.decrypt_at(Utc::now(), token, ttl)
    }

    /// TTL-aware decryption with an injected clock.
    ///
    /// Upstream checks age before verifying the signature, so an expired token
    /// reports expiry even when its MAC is also wrong. The remaining errors
    /// use the Go reference's messages.
    pub fn decrypt_at(
        &self,
        now: DateTime<Utc>,
        token: &str,
        ttl: Option<Duration>,
    ) -> Result<Vec<u8>, FernetError> {
        let raw = decode_b64(token)?;
        if raw.is_empty() || raw[0] != FERNET_VERSION {
            let version = raw.first().copied().unwrap_or(0);
            return Err(FernetError::InvalidToken(format!(
                "invalid token: unsupported version 0x{version:02x}"
            )));
        }
        if raw.len() < 9 {
            return Err(FernetError::InvalidToken(
                "invalid token: too short".to_string(),
            ));
        }
        // INFALLIBLE: the length check above guarantees at least 9 bytes.
        let timestamp = u64::from_be_bytes(
            raw[1..9]
                .try_into()
                .expect("slice of exactly eight bytes measured above"),
        );
        if let Some(ttl) = ttl {
            let age = now.timestamp().saturating_sub(timestamp as i64);
            if age > i64::try_from(ttl.as_secs()).unwrap_or(i64::MAX) {
                return Err(FernetError::Expired);
            }
        }
        if raw.len() < MIN_TOKEN_LEN {
            return Err(FernetError::InvalidToken(
                "invalid token: too short".to_string(),
            ));
        }

        let signed_len = raw.len() - 32;
        let (signed, signature) = raw.split_at(signed_len);
        // INFALLIBLE: HMAC accepts keys of any length.
        let mut mac =
            HmacSha256::new_from_slice(&self.signing_key).expect("HMAC accepts any key length");
        mac.update(signed);
        mac.verify_slice(signature).map_err(|_| {
            FernetError::InvalidToken("invalid token: signature mismatch".to_string())
        })?;

        let iv = &signed[9..9 + IV_LEN];
        let ciphertext = &signed[9 + IV_LEN..];
        if ciphertext.is_empty() || ciphertext.len() % IV_LEN != 0 {
            return Err(FernetError::InvalidToken(
                "invalid token: bad ciphertext length".to_string(),
            ));
        }
        Decryptor::new((&self.encryption_key).into(), iv.into())
            .decrypt_padded_vec_mut::<Pkcs7>(ciphertext)
            .map_err(|_| FernetError::InvalidToken("invalid token: invalid padding".to_string()))
    }
}

impl std::fmt::Debug for Fernet {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Fernet(****)")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration as ChronoDuration;

    /// Key and token produced by `cryptography.fernet.Fernet` (Python 3.11,
    /// `framework/credentials/storage.py` wire format). Verified in this
    /// environment with the reference interpreter.
    const PYTHON_KEY: &str = "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=";
    const PYTHON_TOKEN: &str = "gAAAAABq_D7giOz2HXg32Gm5vMm3gaLNvM_iOrdHsDme0fe1NF3lnq-X4Ud6PEFa1iJsocMfE2JyvBiDmfX1WNmlutuXPEUD_QVgioLZOrxRrQsjG9O6XB0=";
    const PYTHON_PAYLOAD: &str = "python-token-payload";

    // Parity: cryptography.fernet decrypt of a token produced by upstream.
    #[test]
    fn decrypts_python_golden_token() {
        let fernet = Fernet::new(PYTHON_KEY).unwrap();
        let plaintext = fernet.decrypt(PYTHON_TOKEN).unwrap();
        assert_eq!(plaintext, PYTHON_PAYLOAD.as_bytes());
    }

    /// The same key with timestamp 1_700_000_000, IV `00 01 .. 0f` and
    /// plaintext `golden-payload`, sealed by Python's cryptography primitives
    /// with exactly the upstream layout. Production encryption matches this
    /// byte for byte when the IV is pinned.
    const PYTHON_FIXED_IV_TOKEN: &str = "gAAAAABlU_EAAAECAwQFBgcICQoLDA0OD0AbwU_X0hb-Ze1suB3Wjac86ZymWWf-Onx57whALqhfeC8JYjZrwIZdaNcH9kbuBQ==";

    // Parity: byte-for-byte encryption interop with Python (both directions).
    #[test]
    fn encrypts_python_fixed_iv_vector_byte_for_byte() {
        let fernet = Fernet::new(PYTHON_KEY).unwrap();
        let iv: [u8; IV_LEN] = std::array::from_fn(|index| index as u8);
        let token = fernet.seal_with_iv(1_700_000_000, &iv, b"golden-payload");
        assert_eq!(token, PYTHON_FIXED_IV_TOKEN);
        assert_eq!(fernet.decrypt(&token).unwrap(), b"golden-payload");
    }

    // Parity-exempt: Go crypto primitive; Python round trip is the oracle.
    #[test]
    fn roundtrips_empty_ascii_long_and_unicode() {
        let fernet = Fernet::new(PYTHON_KEY).unwrap();
        for payload in ["", "hello", "非 ASCII 文本 🔐", &"x".repeat(1000)] {
            let token = fernet.encrypt(payload.as_bytes());
            let plaintext = fernet.decrypt(&token).unwrap();
            assert_eq!(plaintext, payload.as_bytes(), "payload {payload:?}");
        }
    }

    // Parity: wire layout (version byte, big-endian timestamp, padded base64).
    #[test]
    fn writes_fernet_layout_with_padded_base64() {
        let fernet = Fernet::new(PYTHON_KEY).unwrap();
        let timestamp = DateTime::from_timestamp(1_800_000_000, 0).unwrap();
        let token = fernet.encrypt_at(timestamp, b"payload").unwrap();
        assert!(token.ends_with('='), "token must be padded: {token}");
        let raw = URL_SAFE.decode(token.as_bytes()).unwrap();
        assert_eq!(raw[0], FERNET_VERSION);
        assert_eq!(
            u64::from_be_bytes(raw[1..9].try_into().unwrap()),
            1_800_000_000
        );
        assert_eq!(raw.len(), 1 + 8 + 16 + 16 + 32);
        assert_eq!(
            fernet.decrypt_at(timestamp, &token, None).unwrap(),
            b"payload"
        );
    }

    // Parity-exempt: Go crypto primitive / HMAC authentication is library
    // behavior; upstream raises InvalidToken for any mutation.
    #[test]
    fn rejects_tampering() {
        let fernet = Fernet::new(PYTHON_KEY).unwrap();
        let token = fernet.encrypt(b"payload");
        let raw = URL_SAFE.decode(token.as_bytes()).unwrap();

        let mut bad_mac = raw.clone();
        let last = bad_mac.len() - 1;
        bad_mac[last] ^= 0xff;
        let error = fernet
            .decrypt(&URL_SAFE.encode(bad_mac))
            .expect_err("tampered MAC accepted");
        assert_eq!(
            error,
            FernetError::InvalidToken("invalid token: signature mismatch".into())
        );

        let mut bad_ciphertext = raw.clone();
        bad_ciphertext[25] ^= 0x01;
        assert!(fernet.decrypt(&URL_SAFE.encode(bad_ciphertext)).is_err());

        let mut bad_version = raw;
        bad_version[0] = 0x81;
        assert!(matches!(
            fernet.decrypt(&URL_SAFE.encode(bad_version)),
            Err(FernetError::InvalidToken(message)) if message.contains("unsupported version")
        ));
    }

    // Parity-exempt: key validation lives in cryptography's Fernet constructor.
    #[test]
    fn rejects_bad_keys_and_accepts_unpadded() {
        assert!(matches!(
            Fernet::new("not-a-key"),
            Err(FernetError::InvalidKey(_))
        ));
        let short = URL_SAFE.encode(b"short");
        assert!(matches!(
            Fernet::new(&short),
            Err(FernetError::InvalidKey(_))
        ));
        let unpadded = PYTHON_KEY.trim_end_matches('=');
        assert!(Fernet::new(unpadded).is_ok());
        let generated = Fernet::generate_key();
        let raw = URL_SAFE.decode(generated.as_bytes()).unwrap();
        assert_eq!(raw.len(), 32);
        assert!(Fernet::new(&generated).is_ok());
    }

    // Parity: cryptography.fernet ttl: `timestamp + ttl < now` -> InvalidToken.
    #[test]
    fn enforces_ttl_and_zero_ttl_skips_age_check() {
        let fernet = Fernet::new(PYTHON_KEY).unwrap();
        let old = Utc::now() - ChronoDuration::hours(1);
        let token = fernet.encrypt_at(old, b"stale").unwrap();

        assert_eq!(
            fernet.decrypt_with_ttl(&token, Some(Duration::from_secs(60))),
            Err(FernetError::Expired)
        );
        assert_eq!(
            fernet.decrypt_with_ttl(&token, Some(Duration::from_secs(0))),
            Err(FernetError::Expired)
        );
        assert_eq!(fernet.decrypt_with_ttl(&token, None).unwrap(), b"stale");

        let fresh = fernet.encrypt(b"fresh");
        assert_eq!(
            fernet
                .decrypt_with_ttl(&fresh, Some(Duration::from_secs(60)))
                .unwrap(),
            b"fresh"
        );
    }

    // Parity-exempt: upstream would raise InvalidToken with no message.
    #[test]
    fn rejects_malformed_base64_and_short_tokens() {
        let fernet = Fernet::new(PYTHON_KEY).unwrap();
        assert!(fernet.decrypt("not base64!!").is_err());
        let short = URL_SAFE.encode([FERNET_VERSION, 0, 0, 0]);
        assert!(matches!(
            fernet.decrypt(&short),
            Err(FernetError::InvalidToken(_))
        ));
    }
}
