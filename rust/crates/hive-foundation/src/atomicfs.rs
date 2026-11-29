//! Atomic file writes, JSON helpers and JSONL append.
//!
//! Trace: FND-03. Reference: `go_hive/go-hive/internal/atomicfs`, upstream
//! `framework/utils/` atomic-write helpers.
//!
//! Every write goes through a temporary file in the destination directory,
//! is flushed and synced, then renamed over the target. A failed write never
//! leaves a half-written target (R-016).

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufReader, Write};
use std::path::Path;

use serde::Serialize;
use serde::de::DeserializeOwned;
use tempfile::NamedTempFile;

/// Marker error text for empty input (upstream `ErrEmpty`).
pub const EMPTY_INPUT: &str = "empty input";

fn parent_dir(path: &Path) -> &Path {
    path.parent().unwrap_or_else(|| Path::new("."))
}

/// Write `data` to `path` atomically.
///
/// `perm` is applied on Unix; on other platforms the process default is used.
/// An existing file keeps working because the temp file is renamed over it.
pub fn write_file(path: &Path, data: &[u8], perm: Option<u32>) -> io::Result<()> {
    let dir = parent_dir(path);
    fs::create_dir_all(dir)?;
    let mut tmp = NamedTempFile::new_in(dir)?;
    tmp.write_all(data)?;
    tmp.flush()?;
    tmp.as_file().sync_all()?;
    #[cfg(unix)]
    if let Some(mode) = perm {
        use std::os::unix::fs::PermissionsExt;
        tmp.as_file()
            .set_permissions(fs::Permissions::from_mode(mode))?;
    }
    #[cfg(not(unix))]
    let _ = perm;
    match tmp.persist(path) {
        Ok(_) => Ok(()),
        Err(err) if err.error.kind() == io::ErrorKind::AlreadyExists => {
            // Windows cannot rename over an existing file; retry once.
            fs::remove_file(path)?;
            err.file.persist(path).map(|_| ()).map_err(|e| e.error)
        }
        Err(err) => Err(err.error),
    }
}

/// Serialize `value` as pretty JSON with a trailing newline, atomically.
pub fn write_json<T: Serialize>(path: &Path, value: &T, perm: Option<u32>) -> io::Result<()> {
    let mut data = serde_json::to_vec_pretty(value).map_err(io::Error::other)?;
    data.push(b'\n');
    write_file(path, &data, perm)
}

/// Read a JSON document. Trailing newlines are fine; trailing data is not.
pub fn read_json<T: DeserializeOwned>(path: &Path) -> io::Result<T> {
    let file = File::open(path)?;
    serde_json::from_reader(BufReader::new(file)).map_err(io::Error::other)
}

/// Append one compact JSON line to `path`.
pub fn append_jsonl<T: Serialize>(path: &Path, value: &T) -> io::Result<()> {
    fs::create_dir_all(parent_dir(path))?;
    let data = serde_json::to_vec(value).map_err(io::Error::other)?;
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    file.write_all(&data)?;
    file.write_all(b"\n")?;
    file.sync_all()
}

/// Read a file, mapping the error to include its path.
pub fn read_all(path: &Path) -> io::Result<Vec<u8>> {
    fs::read(path).map_err(|e| io::Error::new(e.kind(), format!("read {}: {e}", path.display())))
}

/// Whether `path` exists.
pub fn exists(path: &Path) -> bool {
    path.symlink_metadata().is_ok()
}

/// Copy `src` to `dst` atomically.
pub fn copy_file(src: &Path, dst: &Path, perm: Option<u32>) -> io::Result<()> {
    let data = read_all(src)?;
    write_file(dst, &data, perm)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn write_and_read_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested/state.json");
        write_json(&path, &json!({"b": 1, "a": [true, null]}), Some(0o600)).unwrap();
        let back: serde_json::Value = read_json(&path).unwrap();
        assert_eq!(back, json!({"b": 1, "a": [true, null]}));
        assert!(path.exists());
    }

    #[test]
    fn overwrite_is_atomic_and_complete() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("x.txt");
        write_file(&path, b"first", None).unwrap();
        write_file(&path, b"second", None).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"second");
    }

    #[test]
    fn append_jsonl_adds_one_line_per_call() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("logs/events.jsonl");
        append_jsonl(&path, &json!({"n": 1})).unwrap();
        append_jsonl(&path, &json!({"n": 2})).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert_eq!(text, "{\"n\":1}\n{\"n\":2}\n");
    }

    #[test]
    fn copy_and_exists() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("a.bin");
        let dst = dir.path().join("sub/b.bin");
        write_file(&src, b"payload", None).unwrap();
        assert!(exists(&src));
        copy_file(&src, &dst, None).unwrap();
        assert_eq!(fs::read(&dst).unwrap(), b"payload");
        assert!(!exists(&dir.path().join("missing")));
    }

    #[cfg(unix)]
    #[test]
    fn unix_permissions_are_applied() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("private.json");
        write_file(&path, b"{}", Some(0o600)).unwrap();
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }
}
