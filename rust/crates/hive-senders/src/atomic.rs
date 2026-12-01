//! Atomic write-then-rename used by the sender stores.
//!
//! Trace: TOOL-07 (GAP-05). Upstream: `rotation.py::_save_state` and
//! `threads.py::_save` (`tempfile.mkstemp` in the destination directory, then
//! `os.replace`). Reference: `go_hive/go-hive/internal/atomicfs`.
//!
//! `mkstemp` creates the temporary file with mode 0600 on Unix, and the rename
//! preserves that mode on the destination. The same mode is applied here; the
//! parent directory is tightened to 0700 because both stores contain recipient
//! addresses and, for the sender pool, credentials (R-016/R-018).

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn temporary_path(path: &Path) -> PathBuf {
    let counter = COUNTER.fetch_add(1, Ordering::Relaxed);
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "state".to_string());
    path.with_file_name(format!(".{name}.tmp.{}.{counter}", std::process::id()))
}

/// Atomically replace `path` with `data`, applying `mode` on Unix.
///
/// Matches Python's `os.replace` semantics: the destination is replaced in one
/// step, so a concurrent reader never observes a half-written file.
pub fn write_atomic(path: &Path, data: &[u8], mode: u32) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            // Best-effort: an existing directory owned by another user may not
            // be chmod-able, and upstream would still proceed with the write.
            let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
        }
    }
    let temp = temporary_path(path);
    let result = (|| -> io::Result<()> {
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&temp)?;
        file.write_all(data)?;
        file.flush()?;
        file.sync_all()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(fs::Permissions::from_mode(mode))?;
        }
        #[cfg(not(unix))]
        let _ = mode;
        drop(file);
        match fs::rename(&temp, path) {
            Ok(()) => Ok(()),
            // Windows cannot rename over an existing file.
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                fs::remove_file(path)?;
                fs::rename(&temp, path)
            }
            Err(error) => Err(error),
        }
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::write_atomic;

    #[test]
    fn writes_private_file_and_replaces_existing() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("nested").join("state.json");
        write_atomic(&path, b"first", 0o600).expect("first write");
        write_atomic(&path, b"second", 0o600).expect("replace");
        assert_eq!(fs::read(&path).expect("read"), b"second");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path).expect("metadata").permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        // No temporary file is left behind.
        let names: Vec<_> = fs::read_dir(path.parent().expect("parent"))
            .expect("read dir")
            .map(|entry| entry.expect("entry").file_name())
            .collect();
        assert_eq!(names.len(), 1);
    }

    #[test]
    fn writes_empty_file_with_requested_mode() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("empty");
        write_atomic(&path, b"", 0o644).expect("write");
        assert!(fs::read(&path).expect("read").is_empty());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path).expect("metadata").permissions().mode() & 0o777;
            assert_eq!(mode, 0o644);
        }
    }

    #[test]
    fn reports_error_when_destination_is_a_directory() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("state.json");
        fs::create_dir(&path).expect("create dir");
        assert!(write_atomic(&path, b"data", 0o600).is_err());
    }
}
