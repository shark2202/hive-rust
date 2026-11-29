//! Archive-then-delete disposal for the retention janitor.
//!
//! Trace: RT-15. Parity: `framework/maintenance/archive.py`; reference
//! `go_hive/go-hive/internal/maintenance/archive.go`.
//!
//! Every file/tree is archived under
//! `$HIVE_HOME/archive/janitor-<stamp>/` with member paths relative to
//! `HIVE_HOME`, so untarring the archives over a directory reproduces the
//! original layout. Each disposal target gets its OWN tarball, fully written,
//! fsynced and atomically renamed into place BEFORE its source is deleted, so
//! a crash can only leave an orphan tarball next to an intact source (a rerun
//! re-archives it) — never a deleted source missing from the archive.
//!
//! Compression: the upstream uses stdlib `tarfile`/`gzip`; Rust's std has
//! neither and the task forbids new dependencies, so this module writes a
//! spec-valid gzip stream using DEFLATE **stored** blocks plus a USTAR
//! archive. Any gzip/tar reader opens it (tests read it back independently).

use std::cell::Cell;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use chrono::Local;

use crate::retention::{DeleteDisposer, Disposer, assert_safe_target, resolve_longest_existing};
use crate::{MaintenanceError, MaintenanceResult};

/// Tar each disposal target (relative to `HIVE_HOME`), then delete it.
///
/// Parity: `archive.py::ArchiveDisposer`.
pub struct ArchiveDisposer {
    inner: DeleteDisposer,
    hive_home: PathBuf,
    run_dir: PathBuf,
    seq: Cell<u32>,
    members: Cell<usize>,
}

impl ArchiveDisposer {
    /// Create the run directory (`<archive_dir>/janitor-<stamp>/`).
    ///
    /// `archive_dir` empty means `$HIVE_HOME/archive`.
    pub fn new(hive_home: &Path, archive_dir: Option<&str>) -> MaintenanceResult<ArchiveDisposer> {
        let root = match archive_dir {
            Some(raw) if !raw.is_empty() => hive_home::expand_user(raw)
                .map_err(|err| MaintenanceError::Message(err.to_string()))?,
            _ => hive_home.join("archive"),
        };
        let stamp = Local::now().format("%Y%m%d_%H%M%S").to_string();
        let run_dir = root.join(format!("janitor-{stamp}"));
        fs::create_dir_all(&run_dir)?;
        Ok(ArchiveDisposer {
            inner: DeleteDisposer::new(hive_home),
            hive_home: resolve_longest_existing(hive_home),
            run_dir,
            seq: Cell::new(0),
            members: Cell::new(0),
        })
    }

    pub fn archive_path(&self) -> &Path {
        &self.run_dir
    }

    /// Write one durable tarball for `path`; raises on any failure.
    fn archive_one(&self, path: &Path) -> MaintenanceResult<()> {
        let resolved = resolve_longest_existing(path);
        let arcname = resolved.strip_prefix(&self.hive_home).map_err(|_| {
            MaintenanceError::Message(format!(
                "archive failed for {}: escapes HIVE_HOME",
                path.display()
            ))
        })?;
        let seq = self.seq.get() + 1;
        self.seq.set(seq);
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "root".to_string());
        let final_path = self.run_dir.join(format!("{seq:05}-{name}.tar.gz"));
        let mut tmp_name = final_path
            .file_name()
            .map(|n| n.to_os_string())
            .unwrap_or_default();
        tmp_name.push(".tmp");
        let tmp_path = final_path.with_file_name(tmp_name);
        if let Err(err) = write_tar_gz(&tmp_path, &resolved, arcname) {
            let _ = fs::remove_file(&tmp_path);
            // Do NOT delete what we failed to archive.
            return Err(MaintenanceError::Message(format!(
                "archive failed for {}: {err}",
                path.display()
            )));
        }
        if let Ok(file) = OpenOptions::new().read(true).write(true).open(&tmp_path) {
            let _ = file.sync_all();
        }
        if let Err(err) = fs::rename(&tmp_path, &final_path) {
            let _ = fs::remove_file(&tmp_path);
            return Err(MaintenanceError::Message(format!(
                "archive failed for {}: {err}",
                path.display()
            )));
        }
        self.members.set(self.members.get() + 1);
        Ok(())
    }
}

impl Disposer for ArchiveDisposer {
    fn dry_run(&self) -> bool {
        false
    }

    fn archives(&self) -> bool {
        true
    }

    fn dispose_file(&self, path: &Path) -> MaintenanceResult<i64> {
        assert_safe_target(&self.inner.hive_home, path)?;
        self.archive_one(path)?;
        self.inner.dispose_file(path)
    }

    fn dispose_dir(&self, path: &Path) -> MaintenanceResult<(usize, i64)> {
        assert_safe_target(&self.inner.hive_home, path)?;
        self.archive_one(path)?;
        self.inner.dispose_dir(path)
    }

    /// Return the run's archive dir, or `None` if nothing was archived.
    ///
    /// Parity: `archive.py::ArchiveDisposer.close`.
    fn close(&self) -> Option<PathBuf> {
        if self.members.get() == 0 {
            if fs::remove_dir(&self.run_dir).is_ok() {
                return None;
            }
            return Some(self.run_dir.clone());
        }
        Some(self.run_dir.clone())
    }
}

// ---------------------------------------------------------------------------
// Minimal gzip (stored blocks) + USTAR writer
// ---------------------------------------------------------------------------

const BLOCK: usize = 512;

struct GzipStoredWriter<W: Write> {
    inner: W,
    crc: u32,
    size: u64,
}

impl<W: Write> GzipStoredWriter<W> {
    fn new(mut inner: W) -> io::Result<Self> {
        // magic, CM=deflate, FLG=0, MTIME=0, XFL=0, OS=unknown(255)
        inner.write_all(&[0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 255])?;
        Ok(Self {
            inner,
            crc: 0xffff_ffff,
            size: 0,
        })
    }

    fn write_block(&mut self, data: &[u8], final_block: bool) -> io::Result<()> {
        let len = data.len() as u16;
        let nlen = !len;
        self.inner.write_all(&[u8::from(final_block)])?;
        self.inner.write_all(&len.to_le_bytes())?;
        self.inner.write_all(&nlen.to_le_bytes())?;
        self.inner.write_all(data)
    }

    fn finish(&mut self) -> io::Result<()> {
        // Empty final stored block, then the gzip trailer.
        self.write_block(&[], true)?;
        self.inner.write_all(&self.crc.finalize().to_le_bytes())?;
        self.inner.write_all(&(self.size as u32).to_le_bytes())?;
        self.inner.flush()
    }
}

impl<W: Write> Write for GzipStoredWriter<W> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        for chunk in data.chunks(65_535) {
            self.write_block(chunk, false)?;
            self.crc.update(chunk);
            self.size += chunk.len() as u64;
        }
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

/// Tiny CRC-32/IEEE helper (no external crate).
trait Crc32 {
    fn update(&mut self, data: &[u8]);
    fn finalize(&self) -> u32;
}

impl Crc32 for u32 {
    fn update(&mut self, data: &[u8]) {
        let mut crc = *self;
        for &byte in data {
            crc ^= byte as u32;
            for _ in 0..8 {
                let mask = (crc & 1).wrapping_neg();
                crc = (crc >> 1) ^ (0xedb8_8320 & mask);
            }
        }
        *self = crc;
    }

    fn finalize(&self) -> u32 {
        !*self
    }
}

fn write_tar_gz(target: &Path, root: &Path, arcname: &Path) -> io::Result<()> {
    let file = File::create(target)?;
    let mut gz = GzipStoredWriter::new(BufWriter::new(file))?;

    let mut entries: Vec<PathBuf> = walkdir::WalkDir::new(root)
        .follow_links(false)
        .into_iter()
        .map(|entry| {
            entry
                .map(|entry| entry.path().to_path_buf())
                .map_err(|err| io::Error::other(err.to_string()))
        })
        .collect::<Result<_, _>>()?;
    entries.sort();
    entries.dedup();

    for entry in &entries {
        add_entry(&mut gz, root, arcname, entry)?;
    }
    // End-of-archive: two zero blocks.
    gz.write_all(&[0u8; BLOCK * 2])?;
    gz.finish()?;

    let buf = gz
        .inner
        .into_inner()
        .map_err(|err| io::Error::other(err.to_string()))?;
    buf.sync_all()
}

fn add_entry<W: Write>(gz: &mut W, root: &Path, arcname: &Path, path: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(path)?;
    let file_type = meta.file_type();
    let relative = path.strip_prefix(root).unwrap_or_else(|_| Path::new(""));
    let full = if relative.as_os_str().is_empty() {
        arcname.to_path_buf()
    } else {
        arcname.join(relative)
    };
    let mut name = full.to_string_lossy().replace('\\', "/");
    if name.is_empty() {
        name = ".".to_string();
    }
    let is_dir = file_type.is_dir();
    if is_dir && !name.ends_with('/') {
        name.push('/');
    }

    let (prefix, short_name) = split_ustar_name(&name).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("path too long for tar: {name}"),
        )
    })?;

    let mut header = [0u8; BLOCK];
    header[0..short_name.len()].copy_from_slice(short_name.as_bytes());
    let mode = mode_of(&meta, is_dir);
    write_octal(&mut header[100..108], mode as u64);
    write_octal(&mut header[108..116], 0); // uid
    write_octal(&mut header[116..124], 0); // gid
    let size = if file_type.is_file() { meta.len() } else { 0 };
    write_octal(&mut header[124..136], size);
    let mtime = meta
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);
    write_octal(&mut header[136..148], mtime);
    header[148..156].fill(b' ');
    header[156] = if file_type.is_symlink() {
        b'2'
    } else if is_dir {
        b'5'
    } else {
        b'0'
    };
    if file_type.is_symlink() {
        let link = fs::read_link(path)?;
        let link = link.to_string_lossy();
        if link.len() > 100 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("symlink target too long for tar: {link}"),
            ));
        }
        header[157..157 + link.len()].copy_from_slice(link.as_bytes());
    }
    header[257..263].copy_from_slice(b"ustar\0");
    header[263..265].copy_from_slice(b"00");
    header[345..345 + prefix.len()].copy_from_slice(prefix.as_bytes());
    let checksum: u64 = header.iter().map(|byte| *byte as u64).sum();
    let field = format!("{checksum:06o}\0 ");
    header[148..156].copy_from_slice(field.as_bytes());

    gz.write_all(&header)?;
    if file_type.is_file() {
        let mut file = File::open(path)?;
        let mut remaining = size;
        let mut buffer = [0u8; 64 * 1024];
        while remaining > 0 {
            let want = remaining.min(buffer.len() as u64) as usize;
            let read = file.read(&mut buffer[..want])?;
            if read == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    format!("file shrank while archiving: {}", path.display()),
                ));
            }
            gz.write_all(&buffer[..read])?;
            remaining -= read as u64;
        }
        let padding = (BLOCK - (size as usize % BLOCK)) % BLOCK;
        if padding > 0 {
            gz.write_all(&vec![0u8; padding])?;
        }
    }
    Ok(())
}

fn mode_of(meta: &fs::Metadata, is_dir: bool) -> u32 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = meta.permissions().mode() & 0o7777;
        if mode == 0 {
            return if is_dir { 0o755 } else { 0o644 };
        }
        mode
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        if is_dir { 0o755 } else { 0o644 }
    }
}

fn write_octal(field: &mut [u8], value: u64) {
    let digits = field.len() - 1;
    let text = format!("{value:0digits$o}", digits = digits);
    let bytes = text.as_bytes();
    let copied = bytes.len().min(digits);
    field[..copied].copy_from_slice(&bytes[bytes.len() - copied..]);
    field[digits] = 0;
}

/// Split a path into USTAR `(prefix, name)`; both fit their 155/100 fields.
fn split_ustar_name(name: &str) -> Option<(String, String)> {
    if name.len() <= 100 {
        return Some((String::new(), name.to_string()));
    }
    for (index, _) in name.rmatch_indices('/') {
        let (prefix, rest) = name.split_at(index);
        let rest = &rest[1..];
        if !rest.is_empty() && prefix.len() <= 155 && rest.len() <= 100 {
            return Some((prefix.to_string(), rest.to_string()));
        }
    }
    None
}
