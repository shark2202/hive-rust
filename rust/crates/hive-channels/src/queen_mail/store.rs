//! The on-disk side of queen mail: the audit log, letter files and the
//! pending-delivery queue.
//!
//! Parity: `queen_mail.py::{_read_log, _log}` (the `queens/mail.jsonl` line
//! shape) and the reference store in
//! `go_hive/go-hive/internal/queenmail/{store,letter,queue}.go`. The audit log
//! keeps metadata only; letter text stays in sessions (and in the letter
//! store while delivery is pending).

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use hive_foundation::atomicfs;
use serde::{Deserialize, Serialize};

/// The audit log's file name under `HIVE_HOME/queens`.
pub const LOG_FILE: &str = "mail.jsonl";
/// A letter's `kind`.
pub const KIND_MESSAGE: &str = "message";
/// A reply's `kind`.
pub const KIND_REPLY: &str = "reply";
/// The store's directory under `HIVE_HOME/queens`.
pub const MAIL_DIR: &str = "mail";
/// The queue file inside [`MAIL_DIR`].
pub const QUEUE_FILE: &str = "queue.jsonl";

/// One line of `queens/mail.jsonl`.
///
/// Field order matches upstream's `_log` dict; `caused_by` is present as
/// `null` when the hop started a chain, and `dropped` only when it was
/// dropped.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditRecord {
    /// The hop id (`hop_<12 hex>`).
    pub id: String,
    /// Local time, seconds precision, numeric offset.
    pub at: String,
    /// `message` or `reply`.
    pub kind: String,
    /// The writer queen id.
    pub from: String,
    /// The recipient queen id.
    pub to: String,
    /// The writer's session/conversation ref.
    pub from_session: String,
    /// The recipient's session/conversation ref.
    pub to_session: String,
    /// The hop that set this one off, or `null`.
    #[serde(default)]
    pub caused_by: Option<String>,
    /// Chain depth (1 for the first hop).
    #[serde(default)]
    pub depth: i64,
    /// `len(text)` in code points.
    #[serde(default)]
    pub chars: i64,
    /// Why it was dropped; absent on a delivered hop.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dropped: Option<String>,
}

/// One stored letter: the audit metadata plus the text and delivery state the
/// store needs to retry after a restart.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredLetter {
    /// The hop id.
    pub id: String,
    /// Local time.
    #[serde(default)]
    pub at: String,
    /// `message` or `reply`.
    #[serde(default)]
    pub kind: String,
    /// Writer queen id.
    #[serde(default)]
    pub from: String,
    /// Recipient queen id.
    #[serde(default)]
    pub to: String,
    /// Writer's session/conversation ref.
    #[serde(default)]
    pub from_session: String,
    /// Recipient's session/conversation ref.
    #[serde(default)]
    pub to_session: String,
    /// The hop that set this off.
    #[serde(default)]
    pub caused_by: Option<String>,
    /// Chain depth.
    #[serde(default)]
    pub depth: i64,
    /// Text length in code points.
    #[serde(default)]
    pub chars: i64,
    /// Why it was dropped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dropped: Option<String>,
    /// The letter body.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// The writer's display name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_name: Option<String>,
    /// `pending`/`delivered`/`stored`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
}

impl StoredLetter {
    /// The audit projection of this letter.
    pub fn audit_record(&self) -> AuditRecord {
        AuditRecord {
            id: self.id.clone(),
            at: self.at.clone(),
            kind: self.kind.clone(),
            from: self.from.clone(),
            to: self.to.clone(),
            from_session: self.from_session.clone(),
            to_session: self.to_session.clone(),
            caused_by: self.caused_by.clone(),
            depth: self.depth,
            chars: self.chars,
            dropped: self.dropped.clone(),
        }
    }
}

impl From<&AuditRecord> for StoredLetter {
    fn from(record: &AuditRecord) -> Self {
        Self {
            id: record.id.clone(),
            at: record.at.clone(),
            kind: record.kind.clone(),
            from: record.from.clone(),
            to: record.to.clone(),
            from_session: record.from_session.clone(),
            to_session: record.to_session.clone(),
            caused_by: record.caused_by.clone(),
            depth: record.depth,
            chars: record.chars,
            dropped: record.dropped.clone(),
            text: None,
            from_name: None,
            state: None,
        }
    }
}

/// Persistence queen mail needs. Tests use [`InMemoryMailStore`]; production
/// uses [`FileMailStore`].
pub trait MailStore: Send + Sync {
    /// Append one audit record.
    fn append_audit(&self, record: &AuditRecord) -> io::Result<()>;

    /// Every readable audit record, in file order.
    fn read_audit(&self) -> Vec<AuditRecord>;

    /// Write one letter, replacing any earlier copy.
    fn save_letter(&self, letter: &StoredLetter) -> io::Result<()>;

    /// Read one letter back.
    fn load_letter(&self, id: &str) -> Option<StoredLetter>;

    /// Replace the queue file with `ids`.
    fn write_queue(&self, ids: &[String]) -> io::Result<()>;

    /// The queued letter ids, in order, without blanks or duplicates.
    fn read_queue(&self) -> Vec<String>;

    /// Save a letter and append its id to the queue.
    fn enqueue(&self, letter: &StoredLetter) -> io::Result<()> {
        self.save_letter(letter)?;
        let mut ids = self.read_queue();
        if !ids.iter().any(|id| id == &letter.id) {
            ids.push(letter.id.clone());
            self.write_queue(&ids)?;
        }
        Ok(())
    }

    /// Remove a delivered letter from the queue.
    fn ack(&self, id: &str) -> io::Result<()> {
        let mut ids = self.read_queue();
        let before = ids.len();
        ids.retain(|existing| existing != id);
        if ids.len() != before {
            self.write_queue(&ids)?;
        }
        Ok(())
    }
}

/// A letter id becomes a file name; keep it to one path segment.
pub fn valid_letter_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 128 && id != "." && id != ".." && !id.contains(['/', '\\', '\0'])
}

/// Count the letters each queen sent on `day` (a local date), leaving out
/// dropped lines and replies, as the daily limit does.
pub fn daily_counts(records: &[AuditRecord], day: &str) -> BTreeMap<String, i64> {
    let mut counts = BTreeMap::new();
    for record in records {
        if record.kind != KIND_MESSAGE || record.dropped.is_some() || !record.at.starts_with(day) {
            continue;
        }
        *counts.entry(record.from.clone()).or_insert(0) += 1;
    }
    counts
}

fn read_lines_lossy(path: &Path) -> Option<String> {
    let bytes = fs::read(path).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// The file-backed store, rooted at `HIVE_HOME/queens`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileMailStore {
    queens_dir: PathBuf,
}

impl FileMailStore {
    /// Root a store at `HIVE_HOME/queens`.
    pub fn new(queens_dir: impl Into<PathBuf>) -> Self {
        Self {
            queens_dir: queens_dir.into(),
        }
    }

    /// The queens directory.
    pub fn queens_dir(&self) -> &Path {
        &self.queens_dir
    }

    /// `queens/mail`.
    pub fn mail_dir(&self) -> PathBuf {
        self.queens_dir.join(MAIL_DIR)
    }

    /// `queens/mail/letters`.
    pub fn letters_dir(&self) -> PathBuf {
        self.mail_dir().join("letters")
    }

    /// `queens/mail/queue.jsonl`.
    pub fn queue_file(&self) -> PathBuf {
        self.mail_dir().join(QUEUE_FILE)
    }

    /// `queens/mail.jsonl`.
    pub fn audit_file(&self) -> PathBuf {
        self.queens_dir.join(LOG_FILE)
    }
}

impl MailStore for FileMailStore {
    fn append_audit(&self, record: &AuditRecord) -> io::Result<()> {
        atomicfs::append_jsonl(&self.audit_file(), record)
    }

    fn read_audit(&self) -> Vec<AuditRecord> {
        let Some(text) = read_lines_lossy(&self.audit_file()) else {
            return Vec::new();
        };
        let mut records = Vec::new();
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            if let Ok(record) = serde_json::from_str::<AuditRecord>(line) {
                records.push(record);
            }
        }
        records
    }

    fn save_letter(&self, letter: &StoredLetter) -> io::Result<()> {
        if !valid_letter_id(&letter.id) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("invalid letter id {:?}", letter.id),
            ));
        }
        let mut data = serde_json::to_vec(letter).map_err(io::Error::other)?;
        data.push(b'\n');
        atomicfs::write_file(
            &self.letters_dir().join(format!("{}.json", letter.id)),
            &data,
            Some(0o600),
        )
    }

    fn load_letter(&self, id: &str) -> Option<StoredLetter> {
        if !valid_letter_id(id) {
            return None;
        }
        let bytes = fs::read(self.letters_dir().join(format!("{id}.json"))).ok()?;
        let letter: StoredLetter = serde_json::from_slice(&bytes).ok()?;
        (!letter.id.is_empty()).then_some(letter)
    }

    fn write_queue(&self, ids: &[String]) -> io::Result<()> {
        let path = self.queue_file();
        if ids.is_empty() {
            match fs::remove_file(&path) {
                Ok(()) => Ok(()),
                Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
                Err(error) => Err(error),
            }
        } else {
            let mut body = String::new();
            for id in ids {
                body.push_str(id);
                body.push('\n');
            }
            atomicfs::write_file(&path, body.as_bytes(), Some(0o600))
        }
    }

    fn read_queue(&self) -> Vec<String> {
        let Some(text) = read_lines_lossy(&self.queue_file()) else {
            return Vec::new();
        };
        let mut seen = BTreeSet::new();
        let mut ids = Vec::new();
        for line in text.lines() {
            let id = line.trim();
            if id.is_empty() || !seen.insert(id.to_string()) {
                continue;
            }
            ids.push(id.to_string());
        }
        ids
    }
}

#[derive(Default)]
struct MemoryState {
    audit: Vec<AuditRecord>,
    letters: BTreeMap<String, StoredLetter>,
    queue: Vec<String>,
}

/// An in-memory [`MailStore`] for tests and fakes.
#[derive(Default)]
pub struct InMemoryMailStore {
    state: Mutex<MemoryState>,
}

impl InMemoryMailStore {
    /// A fresh, empty store.
    pub fn new() -> Self {
        Self::default()
    }
}

impl MailStore for InMemoryMailStore {
    fn append_audit(&self, record: &AuditRecord) -> io::Result<()> {
        self.state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .audit
            .push(record.clone());
        Ok(())
    }

    fn read_audit(&self) -> Vec<AuditRecord> {
        self.state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .audit
            .clone()
    }

    fn save_letter(&self, letter: &StoredLetter) -> io::Result<()> {
        if !valid_letter_id(&letter.id) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("invalid letter id {:?}", letter.id),
            ));
        }
        self.state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .letters
            .insert(letter.id.clone(), letter.clone());
        Ok(())
    }

    fn load_letter(&self, id: &str) -> Option<StoredLetter> {
        self.state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .letters
            .get(id)
            .cloned()
    }

    fn write_queue(&self, ids: &[String]) -> io::Result<()> {
        let mut seen = BTreeSet::new();
        let normalized: Vec<String> = ids
            .iter()
            .filter(|id| !id.is_empty() && seen.insert((*id).clone()))
            .cloned()
            .collect();
        self.state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .queue = normalized;
        Ok(())
    }

    fn read_queue(&self) -> Vec<String> {
        self.state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .queue
            .clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(id: &str, from: &str, at: &str, kind: &str) -> AuditRecord {
        AuditRecord {
            id: id.into(),
            at: at.into(),
            kind: kind.into(),
            from: from.into(),
            to: "queen_sales".into(),
            from_session: "s-1".into(),
            to_session: "s-2".into(),
            caused_by: None,
            depth: 1,
            chars: 3,
            dropped: None,
        }
    }

    #[test]
    fn file_store_round_trips_audit_letters_and_queue() {
        let dir = tempfile::tempdir().unwrap();
        let store = FileMailStore::new(dir.path().join("queens"));
        let first = record(
            "hop_000000000001",
            "queen_growth",
            "2026-11-30T01:02:03+08:00",
            "message",
        );
        store.append_audit(&first).unwrap();
        let mut second = record(
            "hop_000000000002",
            "queen_growth",
            "2026-11-30T01:02:04+08:00",
            "reply",
        );
        second.dropped = Some("unreachable".into());
        store.append_audit(&second).unwrap();
        // Corrupt lines are skipped like upstream's _read_log.
        fs::write(
            store.audit_file(),
            format!("{}\nnot json\n\n", serde_json::to_string(&first).unwrap()),
        )
        .unwrap();
        assert_eq!(store.read_audit(), vec![first]);

        let letter = StoredLetter {
            text: Some("你好，世界".into()),
            from_name: Some("Growth".into()),
            state: Some("stored".into()),
            ..StoredLetter::from(&record(
                "hop_000000000003",
                "queen_growth",
                "2026-11-30T01:02:05+08:00",
                "message",
            ))
        };
        store.enqueue(&letter).unwrap();
        assert_eq!(store.read_queue(), vec!["hop_000000000003".to_string()]);
        assert_eq!(store.load_letter("hop_000000000003"), Some(letter.clone()));
        store.ack("hop_000000000003").unwrap();
        assert!(store.read_queue().is_empty());
        assert!(!store.queue_file().exists());

        assert!(!valid_letter_id("../../etc/passwd"));
        assert!(store.load_letter("../../etc/passwd").is_none());
        assert!(
            store
                .save_letter(&StoredLetter {
                    id: "a/b".into(),
                    ..letter
                })
                .is_err()
        );
    }

    #[test]
    fn daily_counts_skip_replies_dropped_other_days_and_unicode_days() {
        let mut dropped = record("h4", "queen_growth", "2026-11-30T09:00:00+08:00", "message");
        dropped.dropped = Some("off".into());
        let records = vec![
            record("h1", "queen_growth", "2026-11-30T01:00:00+08:00", "message"),
            record("h2", "queen_growth", "2026-11-30T02:00:00+08:00", "message"),
            record("h3", "queen_growth", "2026-11-30T03:00:00+08:00", "reply"),
            record("h5", "queen_sales", "2026-11-30T04:00:00+08:00", "message"),
            record("h6", "queen_growth", "2026-12-01T00:00:00+08:00", "message"),
            dropped,
        ];
        let counts = daily_counts(&records, "2026-11-30");
        assert_eq!(counts.get("queen_growth"), Some(&2));
        assert_eq!(counts.get("queen_sales"), Some(&1));
    }

    #[test]
    fn queue_deduplicates_and_keeps_order() {
        let store = InMemoryMailStore::new();
        store
            .write_queue(&["a".into(), "b".into(), "a".into()])
            .unwrap();
        assert_eq!(store.read_queue(), vec!["a".to_string(), "b".to_string()]);
        let letter = StoredLetter::from(&record("c", "q", "2026-11-30T00:00:00+08:00", "message"));
        store.enqueue(&letter).unwrap();
        store.enqueue(&letter).unwrap();
        assert_eq!(
            store.read_queue(),
            vec!["a".to_string(), "b".to_string(), "c".to_string()]
        );
    }
}
