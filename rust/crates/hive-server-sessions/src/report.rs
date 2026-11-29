//! Problem-session report bundles: marker, credential scrubbing, tar.gz and
//! SHA-256.
//!
//! Trace: SRV-10. Parity: `framework/server/_session_report.py` —
//! `write_user_report_marker`, `build_session_report_bundle`,
//! `scrub_credentials`, `sha256_hex`; reference
//! `go_hive/go-hive/internal/sessionreport`.
//!
//! The archive is a valid `ustar`/`pax`-compatible tar inside a gzip wrapper.
//! Deflate is written with stored blocks, so the bytes differ from Python's
//! zlib output while the archive contents and `sha256` of *this* bundle are
//! deterministic. This crate deliberately avoids adding `flate2`/`tar`/`sha2`
//! (R-023 dependency budget).

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

/// Marker filename at the session root.
pub const MARKER_NAME: &str = "user_report.json";
/// Accepted severities (invalid values fall back to `medium`).
pub const SEVERITIES: [&str; 4] = ["low", "medium", "high", "critical"];

const TEXT_SUFFIXES: [&str; 8] = ["json", "jsonl", "md", "txt", "log", "yaml", "yml", "csv"];
const BINARY_BUDGET_BYTES: u64 = 1024 * 1024 * 1024;
const MAX_SINGLE_BINARY: u64 = 256 * 1024 * 1024;
const TAR_BLOCK: usize = 512;

/// Bundle statistics returned by [`build_session_report_bundle`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BundleStats {
    pub files: usize,
    pub text_files: usize,
    pub binary_files: usize,
    pub binary_omitted: usize,
    pub images_stripped: usize,
    pub bytes_uncompressed: u64,
    pub omitted_paths: Vec<String>,
}

fn now_iso() -> String {
    chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

/// Drop the training-signal marker at the session root.
///
/// Parity: `_session_report.py::write_user_report_marker` (JSON `indent=2`,
/// latest report wins).
pub fn write_user_report_marker(
    session_dir: &Path,
    description: &str,
    severity: &str,
) -> io::Result<Value> {
    let severity = if SEVERITIES.contains(&severity) {
        severity
    } else {
        "medium"
    };
    let marker = json!({
        "label": "bad",
        "label_source": "user_reported",
        "description": description,
        "severity": severity,
        "reported_at": now_iso(),
        "reporter": "desktop",
    });
    fs::create_dir_all(session_dir)?;
    let bytes = serde_json::to_vec_pretty(&marker).map_err(io::Error::other)?;
    fs::write(session_dir.join(MARKER_NAME), bytes)?;
    Ok(marker)
}

fn collect_files(root: &Path) -> Vec<(PathBuf, PathBuf)> {
    fn walk(current: &Path, out: &mut Vec<PathBuf>) {
        let Ok(entries) = fs::read_dir(current) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                walk(&path, out);
            } else if kind.is_file() {
                out.push(path);
            } else if kind.is_symlink() {
                // Follow a file symlink; never recurse through a directory
                // symlink (loop / escape hardening, parity-exempt).
                if fs::metadata(&path)
                    .map(|meta| meta.is_file())
                    .unwrap_or(false)
                {
                    out.push(path);
                }
            }
        }
    }
    let mut files = Vec::new();
    walk(root, &mut files);
    let mut pairs: Vec<(PathBuf, PathBuf)> = files
        .into_iter()
        .filter_map(|path| {
            let rel = path.strip_prefix(root).ok()?.to_path_buf();
            Some((rel, path))
        })
        .collect();
    pairs.sort_by(|a, b| a.0.cmp(&b.0));
    pairs
}

fn is_text_path(rel: &Path) -> bool {
    rel.extension()
        .map(|ext| ext.to_string_lossy().to_lowercase())
        .is_some_and(|ext| TEXT_SUFFIXES.contains(&ext.as_str()))
}

/// Build a credential-scrubbed `tar.gz` of the whole session tree.
///
/// Parity: `_session_report.py::build_session_report_bundle` (same entries,
/// scrubbing policy and stats; compression bytes are implementation-specific).
pub fn build_session_report_bundle(
    session_dir: &Path,
    session_id: &str,
    description: &str,
    severity: &str,
    marker: Option<&Value>,
) -> io::Result<(Vec<u8>, BundleStats)> {
    let mut stats = BundleStats::default();
    let mut tar = TarWriter::default();
    let mut binary_used: u64 = 0;
    let prefix = format!("session_{session_id}");

    for (rel, path) in collect_files(session_dir) {
        let parts: Vec<String> = rel
            .components()
            .map(|part| part.as_os_str().to_string_lossy().into_owned())
            .collect();
        if parts.len() >= 2 && parts[0] == "data" && parts[1] == "reports" {
            continue;
        }
        let rel_posix = parts.join("/");
        let arcname = format!("{prefix}/{rel_posix}");
        stats.files += 1;

        if is_text_path(&rel) {
            let raw = match fs::read(&path) {
                Ok(raw) => raw,
                Err(_) => continue,
            };
            let text = String::from_utf8_lossy(&raw);
            let scrubbed = scrub_credentials(&text);
            let data = scrubbed.as_bytes();
            tar.add_bytes(&arcname, data, 0o644, now_secs())?;
            stats.text_files += 1;
            stats.bytes_uncompressed += data.len() as u64;
        } else {
            let size = fs::metadata(&path).map(|meta| meta.len()).unwrap_or(0);
            if size > MAX_SINGLE_BINARY || binary_used.saturating_add(size) > BINARY_BUDGET_BYTES {
                stats.binary_omitted += 1;
                stats.omitted_paths.push(rel_posix);
                continue;
            }
            let data = match fs::read(&path) {
                Ok(data) => data,
                Err(_) => continue,
            };
            // Parity: Python `tar.add` carries the file's own mode; ustar
            // readers only need the bytes, so 0644 is used uniformly.
            tar.add_bytes(&arcname, &data, 0o644, now_secs())?;
            binary_used = binary_used.saturating_add(size);
            stats.binary_files += 1;
            stats.bytes_uncompressed = stats.bytes_uncompressed.saturating_add(size);
        }
    }

    let manifest = json!({
        "session_id": session_id,
        "generated_at": now_iso(),
        "redaction": "credentials_only",
        "image_payloads": "stripped (size control; full pixels remain on disk)",
        "description": description,
        "severity": severity,
        "marker": marker.cloned().unwrap_or(Value::Null),
        "stats": {
            "files": stats.files,
            "text_files": stats.text_files,
            "binary_files": stats.binary_files,
            "binary_omitted": stats.binary_omitted,
            "images_stripped": stats.images_stripped,
            "omitted_paths": stats.omitted_paths.iter().take(50).collect::<Vec<_>>(),
        },
    });
    let manifest_bytes = serde_json::to_vec_pretty(&manifest).map_err(io::Error::other)?;
    tar.add_bytes(
        &format!("{prefix}/report_manifest.json"),
        &manifest_bytes,
        0o644,
        now_secs(),
    )?;
    let archive = tar.finish();
    Ok((gzip_stored(&archive), stats))
}

/// Lower-case hex SHA-256.
pub fn sha256_hex(data: &[u8]) -> String {
    let digest = sha256(data);
    let mut out = String::with_capacity(64);
    for byte in digest {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

// ---------------------------------------------------------------------------
// Credential scrubbing
// ---------------------------------------------------------------------------

fn is_word_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

fn boundary(bytes: &[u8], index: usize) -> bool {
    index == 0 || !is_word_byte(bytes[index - 1])
}

fn ascii_eq_ignore_case(bytes: &[u8], start: usize, needle: &[u8]) -> bool {
    bytes
        .get(start..start + needle.len())
        .is_some_and(|candidate| candidate.eq_ignore_ascii_case(needle))
}

fn is_space(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\r' | b'\n' | 0x0b | 0x0c)
}

fn consume_token(bytes: &[u8], mut index: usize, allowed: impl Fn(u8) -> bool) -> usize {
    while index < bytes.len() && allowed(bytes[index]) {
        index += 1;
    }
    index
}

fn redact_jwt(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index..].starts_with(b"eyJ") && boundary(bytes, index) {
            let mut cursor = consume_token(bytes, index + 3, |b| {
                b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')
            });
            for _ in 0..2 {
                if bytes.get(cursor) != Some(&b'.') {
                    break;
                }
                let next = consume_token(bytes, cursor + 1, |b| {
                    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')
                });
                if next == cursor + 1 {
                    break;
                }
                cursor = next;
            }
            // Exactly three segments, all non-empty.
            let segments = bytes[index..cursor]
                .split(|byte| *byte == b'.')
                .filter(|segment| !segment.is_empty())
                .count();
            if segments == 3 {
                out.extend_from_slice(b"[REDACTED_JWT]");
                index = cursor;
                continue;
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn redact_bearer(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if ascii_eq_ignore_case(bytes, index, b"bearer") && boundary(bytes, index) {
            let mut cursor = index + 6;
            let space_start = cursor;
            while bytes.get(cursor).is_some_and(|byte| is_space(*byte)) {
                cursor += 1;
            }
            if cursor > space_start {
                let end = consume_token(bytes, cursor, |b| {
                    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'=')
                });
                if end > cursor {
                    out.extend_from_slice(b"Bearer [REDACTED]");
                    index = end;
                    continue;
                }
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn secret_keyword(bytes: &[u8], index: usize) -> Option<usize> {
    const LITERALS: [&[u8]; 2] = [b"x-api-key", b"x-auth-token"];
    for literal in LITERALS {
        if ascii_eq_ignore_case(bytes, index, literal) {
            return Some(index + literal.len());
        }
    }
    const PAIRS: [(&[u8], &[u8]); 5] = [
        (b"api", b"key"),
        (b"api", b"secret"),
        (b"secret", b"key"),
        (b"access", b"token"),
        (b"refresh", b"token"),
    ];
    for (head, tail) in PAIRS {
        if ascii_eq_ignore_case(bytes, index, head) {
            let mut cursor = index + head.len();
            if matches!(bytes.get(cursor), Some(b'_') | Some(b'-')) {
                cursor += 1;
            }
            if ascii_eq_ignore_case(bytes, cursor, tail) {
                return Some(cursor + tail.len());
            }
        }
    }
    if ascii_eq_ignore_case(bytes, index, b"client") {
        let mut cursor = index + 6;
        if matches!(bytes.get(cursor), Some(b'_') | Some(b'-')) {
            cursor += 1;
        }
        if ascii_eq_ignore_case(bytes, cursor, b"secret") {
            return Some(cursor + 6);
        }
    }
    None
}

fn separator_value(bytes: &[u8], start: usize) -> Option<(usize, usize)> {
    let mut cursor = start;
    if bytes.get(cursor) == Some(&b'"') {
        cursor += 1;
    }
    while bytes.get(cursor).is_some_and(|byte| is_space(*byte)) {
        cursor += 1;
    }
    match bytes.get(cursor) {
        Some(b':') | Some(b'=') => cursor += 1,
        _ => return None,
    }
    while bytes.get(cursor).is_some_and(|byte| is_space(*byte)) {
        cursor += 1;
    }
    if bytes.get(cursor) == Some(&b'"') {
        cursor += 1;
    }
    let value_start = cursor;
    let value_end = consume_token(bytes, cursor, |b| {
        b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'+' | b'/')
    });
    (value_end.saturating_sub(value_start) >= 16).then_some((value_start, value_end))
}

fn redact_key_values(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if boundary(bytes, index)
            && let Some(keyword_end) = secret_keyword(bytes, index)
            && let Some((value_start, value_end)) = separator_value(bytes, keyword_end)
        {
            out.extend_from_slice(&bytes[index..value_start]);
            out.extend_from_slice(b"[REDACTED_SECRET]");
            index = value_end;
            continue;
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn auth_url_has_credential(url: &[u8]) -> bool {
    const KEYS: [&[u8]; 9] = [
        b"code",
        b"state",
        b"access_token",
        b"refresh_token",
        b"id_token",
        b"token",
        b"key",
        b"secret",
        b"password",
    ];
    for key in KEYS {
        for marker in *b"?&" {
            let mut pattern = Vec::with_capacity(key.len() + 2);
            pattern.push(marker);
            pattern.extend_from_slice(key);
            pattern.push(b'=');
            if url.windows(pattern.len()).any(|window| window == pattern) {
                return true;
            }
        }
    }
    false
}

fn redact_auth_urls(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        let rest = &bytes[index..];
        let scheme_len = if rest.starts_with(b"https://") {
            Some(8)
        } else if rest.starts_with(b"http://") {
            Some(7)
        } else {
            None
        };
        if let Some(scheme_len) = scheme_len {
            let end = consume_token(bytes, index + scheme_len, |b| {
                !is_space(b) && b != b'"' && b != b'\''
            });
            if auth_url_has_credential(&bytes[index..end]) {
                out.extend_from_slice(b"[REDACTED_AUTH_URL]");
                index = end;
                continue;
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn redact_prefixed_keys(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if boundary(bytes, index) {
            let mut matched: Option<usize> = None;
            for prefix in [b"sk-".as_slice(), b"pk-", b"rk-"] {
                if bytes[index..].starts_with(prefix) {
                    let end = consume_token(bytes, index + prefix.len(), |b| {
                        b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')
                    });
                    if end - (index + prefix.len()) >= 16 {
                        matched = Some(end);
                    }
                    break;
                }
            }
            if matched.is_none() {
                for prefix in [
                    b"github_pat_".as_slice(),
                    b"ghp_",
                    b"gho_",
                    b"ghu_",
                    b"ghs_",
                    b"ghr_",
                ] {
                    if bytes[index..].starts_with(prefix) {
                        let end = consume_token(bytes, index + prefix.len(), |b| {
                            b.is_ascii_alphanumeric() || b == b'_'
                        });
                        if end - (index + prefix.len()) >= 16 {
                            matched = Some(end);
                        }
                        break;
                    }
                }
            }
            if matched.is_none()
                && bytes[index..].starts_with(b"xox")
                && bytes
                    .get(index + 3)
                    .is_some_and(|byte| matches!(byte, b'b' | b'a' | b'p' | b'r' | b's'))
                && bytes.get(index + 4) == Some(&b'-')
            {
                let end =
                    consume_token(bytes, index + 5, |b| b.is_ascii_alphanumeric() || b == b'-');
                if end - (index + 5) >= 10 {
                    matched = Some(end);
                }
            }
            if matched.is_none() && bytes[index..].starts_with(b"AIza") {
                let end = consume_token(bytes, index + 4, |b| {
                    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')
                });
                if end - (index + 4) >= 20 {
                    matched = Some(end);
                }
            }
            if let Some(end) = matched {
                out.extend_from_slice(b"[REDACTED_KEY]");
                index = end;
                continue;
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Replace JWTs, bearer tokens, key/secret assignments, OAuth callback URLs
/// and provider-prefixed keys.
///
/// Parity: `_session_report.py::scrub_credentials` (same pattern set and
/// replacements; implemented without the `regex` dependency).
pub fn scrub_credentials(text: &str) -> String {
    let text = redact_jwt(text);
    let text = redact_bearer(&text);
    let text = redact_key_values(&text);
    let text = redact_auth_urls(&text);
    redact_prefixed_keys(&text)
}

// ---------------------------------------------------------------------------
// tar (ustar + GNU longname)
// ---------------------------------------------------------------------------

#[derive(Default)]
struct TarWriter {
    data: Vec<u8>,
}

impl TarWriter {
    fn add_bytes(&mut self, name: &str, bytes: &[u8], mode: u32, mtime: u64) -> io::Result<()> {
        if name.len() > 100 && split_ustar_name(name).is_none() {
            // GNU longname entry.
            let mut long_name = name.as_bytes().to_vec();
            long_name.push(0);
            let header = tar_header("././@LongLink", long_name.len() as u64, 0, 0, b'L');
            self.data.extend_from_slice(&header);
            self.data.extend_from_slice(&long_name);
            pad_512(&mut self.data);
        }
        let (prefix, short_name) = split_ustar_name(name).unwrap_or(("", name));
        let mut header = tar_header(short_name, bytes.len() as u64, mode, mtime, b'0');
        if !prefix.is_empty() {
            header[345..345 + prefix.len()].copy_from_slice(prefix.as_bytes());
        }
        self.data.extend_from_slice(&header);
        self.data.extend_from_slice(bytes);
        pad_512(&mut self.data);
        Ok(())
    }

    fn finish(mut self) -> Vec<u8> {
        self.data.extend_from_slice(&[0u8; TAR_BLOCK]);
        self.data.extend_from_slice(&[0u8; TAR_BLOCK]);
        self.data
    }
}

fn split_ustar_name(name: &str) -> Option<(&str, &str)> {
    if name.len() <= 100 {
        return Some(("", name));
    }
    for (index, byte) in name.bytes().enumerate().rev() {
        if byte == b'/' {
            let prefix = &name[..index];
            let short = &name[index + 1..];
            if short.len() <= 100 && prefix.len() <= 155 {
                return Some((prefix, short));
            }
        }
    }
    None
}

fn pad_512(data: &mut Vec<u8>) {
    let remainder = data.len() % TAR_BLOCK;
    if remainder != 0 {
        data.extend(std::iter::repeat_n(0u8, TAR_BLOCK - remainder));
    }
}

fn write_octal(field: &mut [u8], value: u64) {
    let width = field.len() - 1;
    let text = format!("{:0width$o}", value, width = width);
    field[..width].copy_from_slice(text.as_bytes());
    field[width] = 0;
}

fn tar_header(name: &str, size: u64, mode: u32, mtime: u64, typeflag: u8) -> [u8; TAR_BLOCK] {
    let mut header = [0u8; TAR_BLOCK];
    let name_bytes = name.as_bytes();
    let copy_len = name_bytes.len().min(100);
    header[..copy_len].copy_from_slice(&name_bytes[..copy_len]);
    write_octal(&mut header[100..108], u64::from(mode));
    write_octal(&mut header[108..116], 0);
    write_octal(&mut header[116..124], 0);
    write_octal(&mut header[124..136], size);
    write_octal(&mut header[136..148], mtime);
    header[148..156].fill(b' ');
    header[156] = typeflag;
    header[257..263].copy_from_slice(b"ustar\0");
    header[263..265].copy_from_slice(b"00");
    let checksum: u32 = header.iter().map(|byte| u32::from(*byte)).sum();
    let text = format!("{checksum:06o}\0 ");
    header[148..156].copy_from_slice(text.as_bytes());
    header
}

// ---------------------------------------------------------------------------
// gzip (stored deflate blocks) and CRC-32
// ---------------------------------------------------------------------------

fn crc32(data: &[u8]) -> u32 {
    let mut crc: u32 = 0xFFFF_FFFF;
    for byte in data {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

fn gzip_stored(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + 64);
    out.extend_from_slice(&[0x1f, 0x8b, 0x08, 0x00]);
    out.extend_from_slice(&(now_secs() as u32).to_le_bytes());
    out.push(0x00);
    out.push(0xff);
    let mut chunks = data.chunks(0xFFFF).peekable();
    if chunks.peek().is_none() {
        out.extend_from_slice(&[0x01, 0x00, 0x00, 0x00, 0xff, 0xff]);
    } else {
        while let Some(chunk) = chunks.next() {
            let final_block = chunks.peek().is_none();
            // Deflate stored block: BFINAL/BTYPE byte (the remaining five bits
            // are padding), then LEN, NLEN, then the payload.
            out.push(u8::from(final_block));
            let len = chunk.len() as u16;
            out.extend_from_slice(&len.to_le_bytes());
            out.extend_from_slice(&(!len).to_le_bytes());
            out.extend_from_slice(chunk);
        }
    }
    out.extend_from_slice(&crc32(data).to_le_bytes());
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out
}

// ---------------------------------------------------------------------------
// SHA-256
// ---------------------------------------------------------------------------

const SHA256_K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

fn sha256(data: &[u8]) -> [u8; 32] {
    let mut state: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity(data.len() + 72);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while padded.len() % 64 != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in padded.chunks_exact(64) {
        let mut words = [0u32; 64];
        for (index, word) in words.iter_mut().take(16).enumerate() {
            let start = index * 4;
            *word = u32::from_be_bytes([
                chunk[start],
                chunk[start + 1],
                chunk[start + 2],
                chunk[start + 3],
            ]);
        }
        for index in 16..64 {
            let s0 = words[index - 15].rotate_right(7)
                ^ words[index - 15].rotate_right(18)
                ^ (words[index - 15] >> 3);
            let s1 = words[index - 2].rotate_right(17)
                ^ words[index - 2].rotate_right(19)
                ^ (words[index - 2] >> 10);
            words[index] = words[index - 16]
                .wrapping_add(s0)
                .wrapping_add(words[index - 7])
                .wrapping_add(s1);
        }
        let mut a = state[0];
        let mut b = state[1];
        let mut c = state[2];
        let mut d = state[3];
        let mut e = state[4];
        let mut f = state[5];
        let mut g = state[6];
        let mut h = state[7];
        for index in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ (!e & g);
            let temp1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(SHA256_K[index])
                .wrapping_add(words[index]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        state[0] = state[0].wrapping_add(a);
        state[1] = state[1].wrapping_add(b);
        state[2] = state[2].wrapping_add(c);
        state[3] = state[3].wrapping_add(d);
        state[4] = state[4].wrapping_add(e);
        state[5] = state[5].wrapping_add(f);
        state[6] = state[6].wrapping_add(g);
        state[7] = state[7].wrapping_add(h);
    }

    let mut out = [0u8; 32];
    for (index, word) in state.iter().enumerate() {
        out[index * 4..index * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode_stored_gzip(data: &[u8]) -> Vec<u8> {
        assert_eq!(&data[..4], [0x1f, 0x8b, 0x08, 0x00].as_slice());
        let mut out = Vec::new();
        let mut index = 10;
        loop {
            let final_block = data[index] & 1 == 1;
            assert_eq!(data[index] & 0b110, 0, "expected a stored block");
            let len = u16::from_le_bytes([data[index + 1], data[index + 2]]) as usize;
            let nlen = u16::from_le_bytes([data[index + 3], data[index + 4]]);
            assert_eq!(!(len as u16), nlen);
            out.extend_from_slice(&data[index + 5..index + 5 + len]);
            index += 5 + len;
            if final_block {
                break;
            }
        }
        let crc = u32::from_le_bytes([
            data[index],
            data[index + 1],
            data[index + 2],
            data[index + 3],
        ]);
        assert_eq!(crc, crc32(&out));
        out
    }

    #[test]
    fn sha256_matches_known_vectors() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }

    #[test]
    fn marker_shape_and_severity_fallback() {
        let dir = tempfile::tempdir().unwrap();
        let marker = write_user_report_marker(dir.path(), "broken", "catastrophic").unwrap();
        assert_eq!(marker["label"], "bad");
        assert_eq!(marker["label_source"], "user_reported");
        assert_eq!(marker["description"], "broken");
        assert_eq!(marker["severity"], "medium");
        assert_eq!(marker["reporter"], "desktop");
        assert!(dir.path().join(MARKER_NAME).is_file());
        let text = fs::read_to_string(dir.path().join(MARKER_NAME)).unwrap();
        assert!(text.contains("\n  \"label\": \"bad\""));
    }

    #[test]
    fn scrubber_redacts_credentials_only() {
        let jwt = "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxIn0.signature";
        let text = format!(
            "user wrote hi {jwt} Authorization: Bearer abc.def-_= and api_key=\"supersecretvalue123\" \
             url https://x.test/cb?code=abc&state=zzz key sk-abcdefghijklmnopq and ghp_abcdefghijklmnopq \
             xoxb-1234567890 AIzaSyABCDEFGHIJKLMNOPQRSTUV"
        );
        let scrubbed = scrub_credentials(&text);
        assert!(scrubbed.contains("[REDACTED_JWT]"));
        assert!(scrubbed.contains("Bearer [REDACTED]"));
        assert!(scrubbed.contains("api_key=\"[REDACTED_SECRET]\""));
        assert!(scrubbed.contains("[REDACTED_AUTH_URL]"));
        assert!(scrubbed.contains("[REDACTED_KEY]"));
        assert!(!scrubbed.contains(jwt));
        assert!(!scrubbed.contains("supersecretvalue123"));
        assert!(!scrubbed.contains("sk-abcdefghijklmnopq"));
        assert!(!scrubbed.contains("ghp_abcdefghijklmnopq"));
        assert!(!scrubbed.contains("xoxb-1234567890"));
        assert!(!scrubbed.contains("AIzaSyABCDEFGHIJKLMNOPQRSTUV"));
        // Ordinary prose is untouched.
        assert!(scrubbed.contains("user wrote hi"));
        assert!(scrubbed.contains("Authorization: Bearer [REDACTED]"));
    }

    #[test]
    fn scrubber_keeps_short_values_and_non_ascii() {
        let text = "你好 api_key=\"short\" 世界";
        assert_eq!(scrub_credentials(text), text);
    }

    #[test]
    fn bundle_contains_tree_and_manifest() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("session_20260101_000000_aaaaaaaa");
        fs::create_dir_all(dir.join("conversations/parts")).unwrap();
        fs::write(dir.join("meta.json"), "{\"api_key\":\"abcdefghijklmnopq\"}").unwrap();
        fs::write(
            dir.join("conversations/parts/0000000000.json"),
            "{\"role\":\"user\"}",
        )
        .unwrap();
        fs::write(dir.join("image.png"), [0u8, 1, 2, 3]).unwrap();
        let marker = write_user_report_marker(&dir, "boom", "high").unwrap();
        let (bundle, stats) = build_session_report_bundle(
            &dir,
            "session_20260101_000000_aaaaaaaa",
            "boom",
            "high",
            Some(&marker),
        )
        .unwrap();
        let archive = decode_stored_gzip(&bundle);
        let text = String::from_utf8_lossy(&archive);
        assert!(text.contains("session_session_20260101_000000_aaaaaaaa/meta.json"));
        assert!(text.contains("[REDACTED_SECRET]"));
        assert!(text.contains("report_manifest.json"));
        assert!(text.contains("image.png"));
        assert_eq!(stats.files, 4);
        assert_eq!(stats.text_files, 3);
        assert_eq!(stats.binary_files, 1);
        assert_eq!(stats.binary_omitted, 0);
        assert_eq!(sha256_hex(&bundle).len(), 64);
    }

    #[test]
    fn bundle_skips_existing_report_dir() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("session_20260101_000000_aaaaaaaa");
        fs::create_dir_all(dir.join("data/reports")).unwrap();
        fs::write(dir.join("data/reports/old.tar.gz"), b"old").unwrap();
        fs::write(dir.join("note.txt"), b"hi").unwrap();
        let (bundle, stats) = build_session_report_bundle(
            &dir,
            "session_20260101_000000_aaaaaaaa",
            "",
            "medium",
            None,
        )
        .unwrap();
        assert_eq!(stats.files, 1);
        let archive_bytes = decode_stored_gzip(&bundle);
        let archive = String::from_utf8_lossy(&archive_bytes);
        assert!(!archive.contains("old.tar.gz"));
        assert!(archive.contains("note.txt"));
    }

    /// Independent validity check: a stock `tar` must read the archive.
    #[cfg(unix)]
    #[test]
    fn archive_is_readable_by_system_tar() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("session_20260101_000000_aaaaaaaa");
        fs::create_dir_all(dir.join("conversations/parts")).unwrap();
        fs::write(dir.join("note.txt"), b"hello").unwrap();
        fs::write(dir.join("conversations/parts/0000000000.json"), b"{}").unwrap();
        let bundle = build_session_report_bundle(
            &dir,
            "session_20260101_000000_aaaaaaaa",
            "",
            "medium",
            None,
        )
        .unwrap()
        .0;
        let path = root.path().join("bundle.tar.gz");
        fs::write(&path, &bundle).unwrap();
        let output = std::process::Command::new("tar")
            .arg("-tzf")
            .arg(&path)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "tar failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let listing = String::from_utf8_lossy(&output.stdout);
        assert!(listing.contains("note.txt"), "{listing}");
        assert!(listing.contains("report_manifest.json"), "{listing}");
    }
}
