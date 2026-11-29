//! Attachment filename sanitization and collision disambiguation.
//!
//! Trace: FND-14. Parity: `tools/src/aden_tools/utils/attachments.py`;
//! reference `go_hive/go-hive/internal/attachments`.
//!
//! Both upload directions (user → assistant and assistant → user) write to
//! `{session}/data/attachments/<basename>`; identical rules keep the renderer's
//! `hive-attachment://` URLs pointing at the same shape.

use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use regex::Regex;
use std::sync::LazyLock;

/// Maximum basename length in characters.
pub const MAX_BASENAME_LEN: usize = 200;

/// Text extensions the LLM sees inline, with their MIME types.
pub const TEXT_EXT_TO_MIME: &[(&str, &str)] = &[
    (".md", "text/markdown"),
    (".txt", "text/plain"),
    (".csv", "text/csv"),
    (".tsv", "text/tab-separated-values"),
    (".json", "application/json"),
    (".jsonl", "application/x-ndjson"),
    (".yaml", "application/yaml"),
    (".yml", "application/yaml"),
    (".toml", "application/toml"),
    (".xml", "application/xml"),
    (".html", "text/html"),
    (".htm", "text/html"),
    (".svg", "image/svg+xml"),
    (".css", "text/css"),
    (".scss", "text/x-scss"),
    (".js", "text/javascript"),
    (".mjs", "text/javascript"),
    (".ts", "text/x-typescript"),
    (".tsx", "text/x-typescript"),
    (".jsx", "text/javascript"),
    (".py", "text/x-python"),
    (".rb", "text/x-ruby"),
    (".go", "text/x-go"),
    (".rs", "text/x-rust"),
    (".java", "text/x-java"),
    (".kt", "text/x-kotlin"),
    (".swift", "text/x-swift"),
    (".c", "text/x-c"),
    (".cpp", "text/x-c++"),
    (".cc", "text/x-c++"),
    (".h", "text/x-c"),
    (".hpp", "text/x-c++"),
    (".cs", "text/x-csharp"),
    (".sh", "text/x-shellscript"),
    (".bash", "text/x-shellscript"),
    (".zsh", "text/x-shellscript"),
    (".fish", "text/x-shellscript"),
    (".sql", "application/sql"),
    (".ini", "text/x-ini"),
    (".cfg", "text/x-ini"),
    (".conf", "text/x-conf"),
    (".log", "text/plain"),
    (".rst", "text/x-rst"),
    (".tex", "text/x-tex"),
];

static INVALID_CHARS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"[\x00-\x1f\\/:*?"<>|]"#).expect("valid pattern"));
static WHITESPACE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s+").expect("valid pattern"));

/// MIME type for a known text extension (case-insensitive).
pub fn text_ext_to_mime(ext: &str) -> Option<&'static str> {
    TEXT_EXT_TO_MIME
        .iter()
        .find(|(candidate, _)| candidate.eq_ignore_ascii_case(ext))
        .map(|(_, mime)| *mime)
}

/// Whether a sample looks like UTF-8 text (no NUL, valid encoding).
pub fn looks_like_text(sample: &[u8]) -> bool {
    !sample.contains(&0) && std::str::from_utf8(sample).is_ok()
}

/// Reduce an arbitrary filename to a safe basename.
///
/// - strips directory components (`..`/etc/passwd → passwd)
/// - replaces reserved/control characters with `_`
/// - collapses whitespace
/// - forces `force_ext` when given
/// - caps the result at 200 characters, trimming the stem (Python semantics)
pub fn sanitize_basename(
    original_name: &str,
    force_ext: Option<&str>,
    fallback_stem: &str,
) -> String {
    let mut base = base_name(original_name);
    if base.is_empty() {
        base = fallback_stem.to_string();
    }
    base = INVALID_CHARS.replace_all(&base, "_").into_owned();
    base = WHITESPACE.replace_all(&base, " ").trim().to_string();
    if base.is_empty() {
        base = fallback_stem.to_string();
    }
    let (mut stem, mut ext) = split_ext(&base);
    if let Some(forced) = force_ext
        && (ext.is_empty() || !ext.eq_ignore_ascii_case(forced))
    {
        ext = forced.to_string();
        if stem.is_empty() {
            stem = fallback_stem.to_string();
        }
        base = format!("{stem}{ext}");
    }
    let count = base.chars().count();
    if count > MAX_BASENAME_LEN {
        let (stem, suffix) = split_ext(&base);
        let keep = MAX_BASENAME_LEN as isize - suffix.chars().count() as isize;
        let stem_chars: Vec<char> = stem.chars().collect();
        let kept: String = if keep < 0 {
            // Python's negative slice drops from the end of the stem.
            let drop = (-keep) as usize;
            stem_chars
                .iter()
                .take(stem_chars.len().saturating_sub(drop))
                .copied()
                .collect()
        } else {
            stem_chars.iter().take(keep as usize).copied().collect()
        };
        base = format!("{kept}{suffix}");
    }
    base
}

/// If `directory/basename` exists, suffix the stem with ` (2)`, ` (3)`, …
///
/// A symlink (including a broken one) counts as existing so a chosen name is
/// never a link an exclusive create would follow.
pub fn disambiguate_filename(directory: &Path, basename: &str) -> String {
    if !path_exists(&directory.join(basename)) {
        return basename.to_string();
    }
    let (stem, suffix) = split_ext(basename);
    for index in 2..10_000 {
        let candidate = format!("{stem} ({index}){suffix}");
        if !path_exists(&directory.join(&candidate)) {
            return candidate;
        }
    }
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis())
        .unwrap_or_default();
    format!("{stem}-{millis}{suffix}")
}

fn path_exists(path: &Path) -> bool {
    path.symlink_metadata().is_ok()
}

fn base_name(name: &str) -> String {
    match name.rfind(['/', '\\']) {
        Some(index) => name[index + 1..].to_string(),
        None => name.to_string(),
    }
}

/// Python `os.path.splitext`: all-leading-dot names have no extension.
fn split_ext(name: &str) -> (String, String) {
    let Some(dot) = name.rfind('.') else {
        return (name.to_string(), String::new());
    };
    if name[..dot].bytes().all(|byte| byte == b'.') {
        return (name.to_string(), String::new());
    }
    (name[..dot].to_string(), name[dot..].to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_directories_and_reserved_chars() {
        assert_eq!(
            sanitize_basename("../../etc/passwd", None, "upload"),
            "passwd"
        );
        // Backslashes are path separators on Windows, so they are stripped
        // with the directory part (Go parity decision, R-016).
        assert_eq!(
            sanitize_basename("a:b*c?d\"e<f>g|h\\i", None, "upload"),
            "i"
        );
        assert_eq!(
            sanitize_basename("a:b*c?d\"e<f>g|h", None, "upload"),
            "a_b_c_d_e_f_g_h"
        );
        assert_eq!(sanitize_basename("", None, "upload"), "upload");
        assert_eq!(sanitize_basename("   ", None, "upload"), "upload");
    }

    #[test]
    fn collapses_whitespace_and_caps_at_200_chars() {
        // Control characters become "_" before whitespace is collapsed, as in
        // the Python reference.
        assert_eq!(
            sanitize_basename("a \t\n b.txt", None, "upload"),
            "a __ b.txt"
        );
        assert_eq!(sanitize_basename("a   b.txt", None, "upload"), "a b.txt");
        let long = format!("{}.txt", "x".repeat(500));
        let result = sanitize_basename(&long, None, "upload");
        assert_eq!(result.chars().count(), MAX_BASENAME_LEN);
        assert!(result.ends_with(".txt"));
    }

    #[test]
    fn force_extension_replaces_or_adds_suffix() {
        assert_eq!(
            sanitize_basename("photo.jpg", Some(".pdf"), "upload"),
            "photo.pdf"
        );
        assert_eq!(
            sanitize_basename("README", Some(".md"), "upload"),
            "README.md"
        );
        assert_eq!(
            sanitize_basename("photo.JPG", Some(".jpg"), "upload"),
            "photo.JPG"
        );
    }

    #[test]
    fn dotfile_has_no_extension() {
        assert_eq!(sanitize_basename(".bashrc", None, "upload"), ".bashrc");
        // Python keeps ".." here; callers validate before joining (R-016).
        assert_eq!(sanitize_basename("..", None, "upload"), "..");
    }

    #[test]
    fn text_detection() {
        assert!(looks_like_text(b"hello\n"));
        assert!(!looks_like_text(b"hello\0"));
        assert!(!looks_like_text(&[0xff, 0xfe]));
        assert!(looks_like_text("héllo".as_bytes()));
    }

    #[test]
    fn mime_lookup_is_case_insensitive() {
        assert_eq!(text_ext_to_mime(".md"), Some("text/markdown"));
        assert_eq!(text_ext_to_mime(".YAML"), Some("application/yaml"));
        assert_eq!(text_ext_to_mime(".bin"), None);
    }

    #[test]
    fn disambiguation_follows_finder_convention() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(disambiguate_filename(dir.path(), "a.txt"), "a.txt");
        std::fs::write(dir.path().join("a.txt"), b"x").unwrap();
        assert_eq!(disambiguate_filename(dir.path(), "a.txt"), "a (2).txt");
        std::fs::write(dir.path().join("a (2).txt"), b"x").unwrap();
        assert_eq!(disambiguate_filename(dir.path(), "a.txt"), "a (3).txt");
    }

    #[cfg(unix)]
    #[test]
    fn broken_symlink_counts_as_existing() {
        let dir = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(dir.path().join("missing"), dir.path().join("a.txt")).unwrap();
        assert_eq!(disambiguate_filename(dir.path(), "a.txt"), "a (2).txt");
    }

    #[test]
    fn joined_paths_stay_inside_directory() {
        let dir = tempfile::tempdir().unwrap();
        let name = sanitize_basename("../../secret", None, "upload");
        assert_eq!(
            dir.path().join(name),
            std::path::PathBuf::from(dir.path()).join("secret")
        );
    }
}
