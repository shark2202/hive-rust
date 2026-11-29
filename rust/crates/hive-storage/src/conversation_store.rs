//! File-per-part conversation store.
//!
//! Trace: DATA-03. Parity: `framework/storage/conversation_store.py`;
//! reference `go_hive/go-hive/internal/storage/conversation_store.go`.
//!
//! Layout: `meta.json`, `cursor.json`, `parts/{seq:010}.json` and
//! `partials/{seq:010}.json`. Parts are written with Python's `json.dump`
//! formatting (`, ` / `: ` separators, `ensure_ascii=True`) and `0600` mode.

use std::path::{Path, PathBuf};

use serde_json::Map;

use crate::error::{StorageError, StorageResult};
use crate::jsonfmt;

/// Ordered JSON object used by conversation parts.
pub type JsonMap = Map<String, serde_json::Value>;

/// File-per-part conversation storage.
#[derive(Clone, Debug)]
pub struct FileConversationStore {
    base: PathBuf,
    parts_dir: PathBuf,
    partials_dir: PathBuf,
}

impl FileConversationStore {
    /// Create a store rooted at `base_path` (typically `{session}/conversations`).
    pub fn new(base_path: impl AsRef<Path>) -> Self {
        let base = base_path.as_ref().to_path_buf();
        let parts_dir = base.join("parts");
        let partials_dir = base.join("partials");
        Self {
            base,
            parts_dir,
            partials_dir,
        }
    }

    /// Base directory.
    pub fn base_path(&self) -> &Path {
        &self.base
    }

    /// `parts/`.
    pub fn parts_dir(&self) -> &Path {
        &self.parts_dir
    }

    /// `partials/`.
    pub fn partials_dir(&self) -> &Path {
        &self.partials_dir
    }

    fn write_json(&self, path: &Path, data: &JsonMap) -> StorageResult<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        jsonfmt::write_python_json(path, data)
    }

    fn read_json(&self, path: &Path) -> Option<JsonMap> {
        if !path.exists() {
            return None;
        }
        let data = std::fs::read(path).ok()?;
        match serde_json::from_slice::<serde_json::Value>(&data).ok()? {
            serde_json::Value::Object(map) => Some(map),
            _ => None,
        }
    }

    /// Write one part (`parts/{seq:010}.json`).
    pub fn write_part(&self, seq: i64, data: &JsonMap) -> StorageResult<()> {
        self.write_json(&self.parts_dir.join(part_name(seq)), data)
    }

    /// Read all parts, sorted by filename.
    pub fn read_parts(&self) -> StorageResult<Vec<JsonMap>> {
        let files = json_files(&self.parts_dir)?;
        Ok(files
            .into_iter()
            .filter_map(|path| self.read_json(&path))
            .collect())
    }

    /// Write `meta.json`.
    pub fn write_meta(&self, data: &JsonMap) -> StorageResult<()> {
        self.write_json(&self.base.join("meta.json"), data)
    }

    /// Read `meta.json`.
    pub fn read_meta(&self) -> Option<JsonMap> {
        self.read_json(&self.base.join("meta.json"))
    }

    /// Write `cursor.json`.
    pub fn write_cursor(&self, data: &JsonMap) -> StorageResult<()> {
        self.write_json(&self.base.join("cursor.json"), data)
    }

    /// Read `cursor.json`.
    pub fn read_cursor(&self) -> Option<JsonMap> {
        self.read_json(&self.base.join("cursor.json"))
    }

    /// Checkpoint an in-flight assistant turn (`partials/{seq:010}.json`).
    pub fn write_partial(&self, seq: i64, data: &JsonMap) -> StorageResult<()> {
        self.write_json(&self.partials_dir.join(part_name(seq)), data)
    }

    /// Read one partial checkpoint.
    pub fn read_partial(&self, seq: i64) -> Option<JsonMap> {
        self.read_json(&self.partials_dir.join(part_name(seq)))
    }

    /// Read all partial checkpoints, sorted by filename.
    pub fn read_all_partials(&self) -> StorageResult<Vec<JsonMap>> {
        let files = json_files(&self.partials_dir)?;
        Ok(files
            .into_iter()
            .filter_map(|path| self.read_json(&path))
            .collect())
    }

    /// Delete one partial checkpoint (missing is fine).
    pub fn clear_partial(&self, seq: i64) -> StorageResult<()> {
        let path = self.partials_dir.join(part_name(seq));
        match std::fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(err.into()),
        }
    }

    /// Delete every part below `seq`.
    pub fn delete_parts_before(&self, seq: i64, _run_id: Option<&str>) -> StorageResult<()> {
        for path in json_files(&self.parts_dir)? {
            let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) else {
                continue;
            };
            let file_seq: i64 = stem
                .parse()
                .map_err(|_| StorageError::InvalidPartFilename(stem.to_string()))?;
            if file_seq < seq {
                match std::fs::remove_file(&path) {
                    Ok(()) => {}
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                    Err(err) => return Err(err.into()),
                }
            }
        }
        Ok(())
    }

    /// No-op — file-per-part storage keeps no handles.
    pub fn close(&self) {}

    /// Clear parts, partials, cursor and meta but keep the directory tree.
    pub fn clear(&self) -> StorageResult<()> {
        for dir in [&self.parts_dir, &self.partials_dir] {
            for path in json_files(dir)? {
                match std::fs::remove_file(&path) {
                    Ok(()) => {}
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                    Err(err) => return Err(err.into()),
                }
            }
        }
        for name in ["cursor.json", "meta.json"] {
            let path = self.base.join(name);
            match std::fs::remove_file(&path) {
                Ok(()) => {}
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                Err(err) => return Err(err.into()),
            }
        }
        Ok(())
    }

    /// Delete the entire base directory and all persisted data.
    pub fn destroy(&self) -> StorageResult<()> {
        match std::fs::remove_dir_all(&self.base) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(err.into()),
        }
    }
}

fn part_name(seq: i64) -> String {
    format!("{seq:010}.json")
}

fn json_files(dir: &Path) -> StorageResult<Vec<PathBuf>> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(err.into()),
    };
    let mut files = Vec::new();
    for entry in entries {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            continue;
        }
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if !name.ends_with(".json") {
            continue;
        }
        files.push(entry.path());
    }
    files.sort_by(|left, right| left.file_name().cmp(&right.file_name()));
    Ok(files)
}

#[cfg(test)]
mod tests {
    // Parity: tests/test_node_conversation.py::TestFileConversationStore
    use super::*;
    use serde_json::json;

    fn map(value: serde_json::Value) -> JsonMap {
        value.as_object().unwrap().clone()
    }

    #[test]
    fn part_names_are_zero_padded_ten_digits() {
        assert_eq!(part_name(0), "0000000000.json");
        assert_eq!(part_name(42), "0000000042.json");
        assert_eq!(part_name(-1), "-000000001.json");
    }

    #[test]
    fn meta_and_cursor_crud() {
        let dir = tempfile::tempdir().unwrap();
        let store = FileConversationStore::new(dir.path().join("conv"));
        assert!(store.read_meta().is_none());
        store
            .write_meta(&map(json!({"system_prompt": "hi"})))
            .unwrap();
        assert_eq!(store.read_meta().unwrap()["system_prompt"], json!("hi"));

        store.write_cursor(&map(json!({"next_seq": 5}))).unwrap();
        assert_eq!(store.read_cursor().unwrap()["next_seq"], json!(5));
    }

    #[test]
    fn parts_roundtrip_in_order() {
        let dir = tempfile::tempdir().unwrap();
        let store = FileConversationStore::new(dir.path().join("conv"));
        for seq in [2, 0, 1] {
            store
                .write_part(seq, &map(json!({"seq": seq, "content": seq.to_string()})))
                .unwrap();
        }
        let parts = store.read_parts().unwrap();
        assert_eq!(parts.len(), 3);
        for (index, part) in parts.iter().enumerate() {
            assert_eq!(part["seq"], json!(index as i64));
        }
    }

    #[test]
    fn corrupt_parts_are_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let store = FileConversationStore::new(dir.path().join("conv"));
        store.write_part(1, &map(json!({"seq": 1}))).unwrap();
        std::fs::write(store.parts_dir().join("0000000000.json"), b"{truncated").unwrap();
        let parts = store.read_parts().unwrap();
        assert_eq!(parts.len(), 1);
        assert_eq!(parts[0]["seq"], json!(1));
    }

    #[test]
    fn idempotent_write_overwrites() {
        let dir = tempfile::tempdir().unwrap();
        let store = FileConversationStore::new(dir.path().join("conv"));
        store.write_part(0, &map(json!({"v": 1}))).unwrap();
        store.write_part(0, &map(json!({"v": 2}))).unwrap();
        let parts = store.read_parts().unwrap();
        assert_eq!(parts.len(), 1);
        assert_eq!(parts[0]["v"], json!(2));
    }

    #[test]
    fn delete_parts_before_removes_older_sequences() {
        let dir = tempfile::tempdir().unwrap();
        let store = FileConversationStore::new(dir.path().join("conv"));
        for seq in 0..5 {
            store.write_part(seq, &map(json!({"seq": seq}))).unwrap();
        }
        store.delete_parts_before(3, None).unwrap();
        let parts = store.read_parts().unwrap();
        assert_eq!(
            parts
                .iter()
                .map(|part| part["seq"].clone())
                .collect::<Vec<_>>(),
            vec![json!(3), json!(4)]
        );
    }

    #[test]
    fn partials_are_separate_from_parts() {
        let dir = tempfile::tempdir().unwrap();
        let store = FileConversationStore::new(dir.path().join("conv"));
        store
            .write_part(0, &map(json!({"seq": 0, "content": "real"})))
            .unwrap();
        store
            .write_partial(1, &map(json!({"seq": 1, "content": "inflight"})))
            .unwrap();
        assert_eq!(store.read_parts().unwrap().len(), 1);
        let partials = store.read_all_partials().unwrap();
        assert_eq!(partials.len(), 1);
        assert_eq!(partials[0]["content"], json!("inflight"));
        assert_eq!(store.read_partial(1).unwrap()["content"], json!("inflight"));
        assert!(store.read_partial(99).is_none());

        store.clear_partial(1).unwrap();
        assert!(store.read_all_partials().unwrap().is_empty());
    }

    #[test]
    fn clear_keeps_directories_and_destroy_removes_tree() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().join("conv");
        let store = FileConversationStore::new(&base);
        store.write_meta(&map(json!({"a": 1}))).unwrap();
        store.write_cursor(&map(json!({"b": 2}))).unwrap();
        store.write_part(0, &map(json!({"seq": 0}))).unwrap();
        store.write_partial(1, &map(json!({"seq": 1}))).unwrap();

        store.clear().unwrap();
        assert!(base.is_dir());
        assert!(store.read_parts().unwrap().is_empty());
        assert!(store.read_all_partials().unwrap().is_empty());
        assert!(store.read_meta().is_none());
        assert!(store.read_cursor().is_none());

        store.write_part(0, &map(json!({"seq": 0}))).unwrap();
        store.destroy().unwrap();
        assert!(!base.exists());
        store.destroy().unwrap();
    }

    #[test]
    fn files_are_owner_only_and_use_python_format() {
        let dir = tempfile::tempdir().unwrap();
        let store = FileConversationStore::new(dir.path().join("conv"));
        store
            .write_part(0, &map(json!({"content": "你好", "n": 1})))
            .unwrap();
        let path = store.parts_dir().join("0000000000.json");
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(text, "{\"content\": \"\\u4f60\\u597d\", \"n\": 1}");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
    }

    #[cfg(unix)]
    #[test]
    fn write_into_read_only_directory_reports_error() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let store = FileConversationStore::new(dir.path().join("conv"));
        store.write_part(0, &map(json!({"seq": 0}))).unwrap();
        let parts = store.parts_dir().to_path_buf();
        let original = std::fs::metadata(&parts).unwrap().permissions();
        std::fs::set_permissions(&parts, std::fs::Permissions::from_mode(0o555)).unwrap();
        // Root (and some CI sandboxes) ignore directory permissions; skip.
        if std::fs::write(parts.join(".probe"), b"x").is_ok() {
            let _ = std::fs::remove_file(parts.join(".probe"));
            std::fs::set_permissions(&parts, original).unwrap();
            return;
        }
        let result = store.write_part(1, &map(json!({"seq": 1})));
        std::fs::set_permissions(&parts, original).unwrap();
        assert!(result.is_err());
        assert_eq!(store.read_parts().unwrap().len(), 1);
    }
}
