//! Rotating file log sink for the serve path.
//!
//! Trace: FND-09. Parity: `framework/observability/logging.py` (file-handler
//! branch); reference `go_hive/go-hive/internal/logging`.
//!
//! `$HIVE_HOME/logs/hive-server.log` rotates at 20 MiB with 3 backups.
//! `HIVE_NO_FILE_LOG` set to any non-empty value (including "0") disables it,
//! mirroring `if not os.getenv("HIVE_NO_FILE_LOG")`.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use chrono::Local;

use crate::pyenv;

/// File name under `$HIVE_HOME/logs`.
pub const SERVER_LOG_NAME: &str = "hive-server.log";
/// Rotation cap: 20 MiB.
pub const SERVER_LOG_MAX_BYTES: u64 = 20 * 1024 * 1024;
/// Backups kept (`.1`–`.3`).
pub const SERVER_LOG_BACKUPS: usize = 3;

struct Inner {
    path: PathBuf,
    max_bytes: u64,
    backups: usize,
    file: Option<File>,
    size: u64,
}

/// Append-only writer that rotates like Python's `RotatingFileHandler`.
pub struct RotatingFile {
    inner: Mutex<Inner>,
}

impl RotatingFile {
    /// Open (creating parents and file) a rotating log at `path`.
    pub fn open(path: &Path, max_bytes: u64, backups: usize) -> io::Result<Self> {
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        let file = OpenOptions::new().create(true).append(true).open(path)?;
        let size = file.metadata()?.len();
        Ok(Self {
            inner: Mutex::new(Inner {
                path: path.to_path_buf(),
                max_bytes,
                backups: backups.max(1),
                file: Some(file),
                size,
            }),
        })
    }

    /// Append one record, rotating first when it would exceed the cap.
    pub fn write_record(&self, bytes: &[u8]) -> io::Result<()> {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if inner.file.is_none() {
            return Err(io::Error::other("log file closed"));
        }
        if inner.size + bytes.len() as u64 > inner.max_bytes {
            rotate(&mut inner)?;
        }
        let file = inner
            .file
            .as_mut()
            .ok_or_else(|| io::Error::other("log file closed"))?;
        file.write_all(bytes)?;
        inner.size += bytes.len() as u64;
        Ok(())
    }

    /// Close the handle; later writes fail.
    pub fn close(&self) -> io::Result<()> {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(file) = inner.file.take() {
            file.sync_all()?;
        }
        Ok(())
    }

    /// Base log file path.
    pub fn path(&self) -> PathBuf {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .path
            .clone()
    }
}

fn rotate(inner: &mut Inner) -> io::Result<()> {
    if let Some(file) = inner.file.take() {
        file.sync_all()?;
    }
    let path = &inner.path;
    let _ = fs::remove_file(format!("{}.{}", path.display(), inner.backups));
    for index in (1..inner.backups).rev() {
        let from = format!("{}.{}", path.display(), index);
        let to = format!("{}.{}", path.display(), index + 1);
        let _ = fs::rename(from, to);
    }
    match fs::rename(path, format!("{}.1", path.display())) {
        Ok(()) => {}
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => return Err(err),
    }
    let file = OpenOptions::new().create(true).append(true).open(path)?;
    inner.file = Some(file);
    inner.size = 0;
    Ok(())
}

/// `$HIVE_HOME/logs/hive-server.log`.
pub fn server_log_path(home: &Path) -> PathBuf {
    home.join("logs").join(SERVER_LOG_NAME)
}

/// Open the server log unless `HIVE_NO_FILE_LOG` is set.
///
/// Returns `Ok(None)` when disabled, matching upstream's opt-out.
pub fn open_server_log(home: &Path) -> io::Result<Option<RotatingFile>> {
    if pyenv::non_empty("HIVE_NO_FILE_LOG") {
        return Ok(None);
    }
    RotatingFile::open(
        &server_log_path(home),
        SERVER_LOG_MAX_BYTES,
        SERVER_LOG_BACKUPS,
    )
    .map(Some)
}

/// A writer that prefixes every record with the upstream timestamp shape.
pub struct TimestampWriter<W: Write> {
    inner: W,
}

impl<W: Write> TimestampWriter<W> {
    pub fn new(inner: W) -> Self {
        Self { inner }
    }

    pub fn into_inner(self) -> W {
        self.inner
    }
}

impl<W: Write> Write for TimestampWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let stamp = format!("{} ", Local::now().format("%Y-%m-%d %H:%M:%S"));
        self.inner.write_all(stamp.as_bytes())?;
        self.inner.write_all(buf)?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_and_rotates() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("logs/hive-server.log");
        let log = RotatingFile::open(&path, 10, 2).unwrap();
        log.write_record(b"12345678").unwrap();
        log.write_record(b"abcdefgh").unwrap();
        log.write_record(b"XYZ").unwrap();
        log.close().unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"XYZ");
        assert_eq!(
            fs::read(format!("{}.1", path.display())).unwrap(),
            b"abcdefgh"
        );
        assert_eq!(
            fs::read(format!("{}.2", path.display())).unwrap(),
            b"12345678"
        );
    }

    #[test]
    fn timestamp_writer_prefixes_each_record() {
        let mut out = Vec::new();
        let mut writer = TimestampWriter::new(&mut out);
        writer.write_all(b"hello\n").unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.ends_with(" hello\n"));
        assert_eq!(text.len(), "YYYY-MM-DD HH:MM:SS ".len() + "hello\n".len());
    }

    #[test]
    fn server_log_path_is_under_home() {
        let path = server_log_path(Path::new("/tmp/hive"));
        assert!(path.ends_with("logs/hive-server.log"));
    }
}
