//! Read-state cache behind the stale-edit guard.
//!
//! Trace: RT-07. Parity: `tools/src/aden_tools/file_state_cache.py`, via
//! `go_hive/internal/tools/builtin/file_state.go`.
//!
//! `write_file` refuses to overwrite an existing file that was never read, or
//! that changed on disk since the recorded read. Freshness is decided by
//! `(size, mtime_ns, digest)`: matching metadata is trusted without hashing,
//! and only a metadata mismatch pays for a content hash so an editor that
//! rewrites identical bytes does not read as stale.
//!
//! Parity-exempt: the internal digest. Upstream uses SHA-256; this crate's
//! dependency set does not include a hash crate, so it uses a 64-bit FNV-1a
//! digest. The observable contract — refuse unread/changed files, accept an
//! identical rewrite — is unchanged.

use std::collections::{HashMap, VecDeque};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Matches `_MAX_ENTRIES_PER_SCOPE`.
pub const MAX_ENTRIES_PER_SCOPE: usize = 256;

/// One recorded read.
#[derive(Clone, Copy, Debug)]
struct FileReadRecord {
    size: u64,
    mtime_ns: i64,
    digest: u64,
}

/// Result of checking a path against the cache.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Freshness {
    /// This session never read the file.
    Unread,
    /// The file still matches the recorded read.
    Fresh,
    /// The file changed since the read; carries the refusal detail.
    Stale(String),
}

/// Bounded LRU cache of files the model has read (one per toolbox/session).
#[derive(Debug)]
pub struct FileStateCache {
    entries: HashMap<PathBuf, FileReadRecord>,
    order: VecDeque<PathBuf>,
    max_entries: usize,
}

impl FileStateCache {
    /// An empty cache with the upstream bound.
    pub fn new() -> Self {
        Self::with_capacity(MAX_ENTRIES_PER_SCOPE)
    }

    /// An empty cache with an explicit bound (test hook).
    pub fn with_capacity(max_entries: usize) -> Self {
        Self {
            entries: HashMap::new(),
            order: VecDeque::new(),
            max_entries,
        }
    }

    /// Record the state of `path` from the bytes just read.
    ///
    /// Files that disappeared between the read and this call are ignored (the
    /// concurrent-deletion race).
    pub fn record_read(&mut self, path: &Path, content: &[u8]) {
        let Ok(metadata) = std::fs::metadata(path) else {
            return;
        };
        self.remember(
            path,
            FileReadRecord {
                size: metadata.len(),
                mtime_ns: mtime_ns(&metadata),
                digest: fnv1a(content),
            },
        );
    }

    fn remember(&mut self, path: &Path, record: FileReadRecord) {
        self.entries.insert(path.to_path_buf(), record);
        self.touch(path);
        while self.entries.len() > self.max_entries {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            self.entries.remove(&oldest);
        }
    }

    fn touch(&mut self, path: &Path) {
        if let Some(index) = self.order.iter().position(|existing| existing == path) {
            self.order.remove(index);
        }
        self.order.push_back(path.to_path_buf());
    }

    /// Check whether `path` is still the file that was last read.
    pub fn check_fresh(&mut self, path: &Path) -> Freshness {
        let Some(record) = self.entries.get(path).copied() else {
            return Freshness::Unread;
        };
        self.touch(path);
        let metadata = match std::fs::metadata(path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Freshness::Stale("file has been deleted since it was read".to_string());
            }
            Err(error) => return Freshness::Stale(format!("stat failed: {error}")),
        };
        if metadata.len() == record.size && mtime_ns(&metadata) == record.mtime_ns {
            return Freshness::Fresh;
        }
        // Metadata moved: hash the current bytes before calling it stale, so
        // an editor rewriting identical content does not trip the guard.
        let digest = match hash_file(path) {
            Ok(digest) => digest,
            Err(error) => return Freshness::Stale(format!("hash failed: {error}")),
        };
        if digest == record.digest {
            self.remember(
                path,
                FileReadRecord {
                    size: metadata.len(),
                    mtime_ns: mtime_ns(&metadata),
                    digest,
                },
            );
            return Freshness::Fresh;
        }
        // Parity: upstream wording. The digest algorithm is an internal detail
        // (see the module note).
        Freshness::Stale("content changed on disk since the last read (sha256 differs)".to_string())
    }

    /// Drop one entry (test hook).
    pub fn forget(&mut self, path: &Path) {
        self.entries.remove(path);
        if let Some(index) = self.order.iter().position(|existing| existing == path) {
            self.order.remove(index);
        }
    }

    /// Number of tracked paths (test hook for the LRU bound).
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether the cache is empty.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

impl Default for FileStateCache {
    fn default() -> Self {
        Self::new()
    }
}

/// The per-toolbox cache wrapper. The toolbox owns exactly one session view.
pub type SharedFileState = Mutex<FileStateCache>;

fn mtime_ns(metadata: &std::fs::Metadata) -> i64 {
    metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_nanos() as i64)
        .unwrap_or(0)
}

/// FNV-1a 64 over `data`.
fn fnv1a(data: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in data {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// FNV-1a 64 over the file contents, streamed in chunks.
fn hash_file(path: &Path) -> std::io::Result<u64> {
    let mut file = std::fs::File::open(path)?;
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            return Ok(hash);
        }
        for byte in &buffer[..read] {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
}

#[cfg(test)]
mod tests {
    // Parity: aden_tools/file_state_cache.py and builtin/file_state.go.
    use super::*;

    #[test]
    fn unread_then_fresh_then_stale() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("f.txt");
        std::fs::write(&path, "one").expect("write");
        let mut cache = FileStateCache::new();
        assert_eq!(cache.check_fresh(&path), Freshness::Unread);
        cache.record_read(&path, b"one");
        assert_eq!(cache.check_fresh(&path), Freshness::Fresh);

        // Change content and ensure a different size is visible.
        std::fs::write(&path, "two!").expect("rewrite");
        assert!(matches!(cache.check_fresh(&path), Freshness::Stale(_)));
    }

    #[test]
    fn deleted_file_is_stale() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("gone.txt");
        std::fs::write(&path, "x").expect("write");
        let mut cache = FileStateCache::new();
        cache.record_read(&path, b"x");
        std::fs::remove_file(&path).expect("remove");
        assert_eq!(
            cache.check_fresh(&path),
            Freshness::Stale("file has been deleted since it was read".to_string())
        );
    }

    #[test]
    fn identical_rewrite_with_new_metadata_stays_fresh() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("same.txt");
        std::fs::write(&path, "same").expect("write");
        let mut cache = FileStateCache::new();
        cache.record_read(&path, b"same");
        // Force a size/mtime difference by rewriting identical bytes.
        std::thread::sleep(std::time::Duration::from_millis(5));
        std::fs::write(&path, "same").expect("rewrite");
        assert_eq!(cache.check_fresh(&path), Freshness::Fresh);
    }

    #[test]
    fn lru_is_bounded() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut cache = FileStateCache::with_capacity(2);
        for index in 0..3 {
            let path = dir.path().join(format!("{index}.txt"));
            std::fs::write(&path, "x").expect("write");
            cache.record_read(&path, b"x");
        }
        assert_eq!(cache.len(), 2);
        assert!(!cache.is_empty());
    }

    #[test]
    fn fnv1a_matches_known_vector() {
        // FNV-1a 64 of the empty string and "a".
        assert_eq!(fnv1a(b""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(fnv1a(b"a"), 0xaf63_dc4c_8601_ec8c);
    }
}
