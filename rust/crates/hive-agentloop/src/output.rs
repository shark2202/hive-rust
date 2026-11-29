//! Output accumulation for `set_output`-style key/value results.
//!
//! Parity: `framework/agent_loop/internals/types.py::OutputAccumulator`.
//! Large values spill to disk and are replaced by a prose recovery pointer so
//! parent agents can read the full data later.

use std::sync::Arc;

use serde_json::{Map, Value};

use crate::store::ConversationStore;

/// Accumulates output key/value pairs with optional write-through persistence.
#[derive(Clone, Default)]
pub struct OutputAccumulator {
    pub values: Map<String, Value>,
    pub store: Option<Arc<dyn ConversationStore>>,
    pub spillover_dir: Option<String>,
    pub max_value_chars: i64,
    pub run_id: Option<String>,
}

impl OutputAccumulator {
    pub fn new() -> Self {
        Self::default()
    }

    /// Set a key/value pair, auto-spilling large values to files.
    ///
    /// Parity: `OutputAccumulator.set` / `_auto_spill`.
    pub async fn set(&mut self, key: &str, value: Value) {
        let value = self.auto_spill(key, value);
        self.values.insert(key.to_string(), value);
        if let Some(store) = self.store.clone() {
            let mut cursor = store.read_cursor().await.ok().flatten().unwrap_or_default();
            let mut outputs = match cursor.get("outputs") {
                Some(Value::Object(map)) => map.clone(),
                _ => Map::new(),
            };
            if let Some(stored) = self.values.get(key) {
                outputs.insert(key.to_string(), stored.clone());
            }
            cursor.insert("outputs".into(), Value::Object(outputs));
            let _ = store.write_cursor(cursor).await;
        }
    }

    fn auto_spill(&self, key: &str, value: Value) -> Value {
        if self.max_value_chars <= 0 {
            return value;
        }
        let Some(dir) = self.spillover_dir.as_deref() else {
            return value;
        };
        if let Value::String(text) = &value
            && text.chars().count() <= self.max_value_chars as usize
        {
            return value;
        }
        let is_structured = matches!(value, Value::Object(_) | Value::Array(_));
        let val_str = match &value {
            Value::String(text) => text.clone(),
            other => serde_json::to_string(other).unwrap_or_default(),
        };
        if val_str.chars().count() <= self.max_value_chars as usize {
            return value;
        }

        let path = std::path::Path::new(dir);
        if let Err(error) = std::fs::create_dir_all(path) {
            return Value::String(format!("Output spilled failed: {error}"));
        }
        let extension = if is_structured { ".json" } else { ".txt" };
        let file_name = format!("output_{key}{extension}");
        let file_path = path.join(&file_name);
        let write_content = if is_structured {
            serde_json::to_string_pretty(&value).unwrap_or(val_str)
        } else {
            val_str
        };
        if let Err(error) = std::fs::write(&file_path, write_content.as_bytes()) {
            return Value::String(format!("Output spilled failed: {error}"));
        }
        let size = std::fs::metadata(&file_path)
            .map(|meta| meta.len())
            .unwrap_or(0);
        let abs_path = std::fs::canonicalize(&file_path)
            .unwrap_or(file_path)
            .to_string_lossy()
            .into_owned();
        Value::String(format!(
            "Output saved at: {abs_path} ({size} bytes). Read the full data with terminal_exec(\"cat {abs_path}\")."
        ))
    }

    pub fn get(&self, key: &str) -> Option<&Value> {
        self.values.get(key)
    }

    pub fn to_dict(&self) -> Map<String, Value> {
        self.values.clone()
    }

    /// All required keys are present and non-null.
    pub fn has_all_keys(&self, required: &[String]) -> bool {
        required
            .iter()
            .all(|key| self.values.get(key).is_some_and(|value| !value.is_null()))
    }

    /// Missing output keys (`None` values count as missing).
    ///
    /// Parity: `AgentLoop._get_missing_output_keys`.
    pub fn missing_keys(
        &self,
        output_keys: Option<&[String]>,
        nullable_keys: Option<&[String]>,
    ) -> Vec<String> {
        let Some(output_keys) = output_keys else {
            return Vec::new();
        };
        let nullable = nullable_keys.unwrap_or(&[]);
        output_keys
            .iter()
            .filter(|key| {
                if nullable.iter().any(|candidate| candidate == *key) {
                    return false;
                }
                self.values.get(*key).is_none_or(Value::is_null)
            })
            .cloned()
            .collect()
    }

    /// Restore values from the store cursor's `outputs` section.
    ///
    /// Parity: `OutputAccumulator.restore`.
    pub async fn restore(
        store: Arc<dyn ConversationStore>,
        run_id: Option<String>,
        spillover_dir: Option<String>,
        max_value_chars: i64,
    ) -> Self {
        let cursor = store.read_cursor().await.ok().flatten().unwrap_or_default();
        let values = match cursor.get("outputs") {
            Some(Value::Object(map)) => map.clone(),
            _ => Map::new(),
        };
        Self {
            values,
            store: Some(store),
            spillover_dir,
            max_value_chars,
            run_id,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::MemoryConversationStore;
    use serde_json::json;

    #[tokio::test]
    async fn set_get_and_missing_keys() {
        let mut accumulator = OutputAccumulator::new();
        accumulator.set("a", json!(1)).await;
        accumulator.set("b", Value::Null).await;
        assert_eq!(accumulator.get("a"), Some(&json!(1)));
        let keys = vec!["a".to_string(), "b".to_string(), "c".to_string()];
        assert_eq!(accumulator.missing_keys(Some(&keys), None), vec!["b", "c"]);
        let nullable = vec!["b".to_string()];
        assert_eq!(
            accumulator.missing_keys(Some(&keys), Some(&nullable)),
            vec!["c"]
        );
        assert_eq!(accumulator.to_dict().len(), 2);
    }

    #[tokio::test]
    async fn set_writes_through_cursor() {
        let store = Arc::new(MemoryConversationStore::new());
        let mut accumulator = OutputAccumulator {
            store: Some(store.clone()),
            ..OutputAccumulator::default()
        };
        accumulator.set("k", json!({"v": 1})).await;
        let cursor = store.read_cursor().await.unwrap().unwrap();
        assert_eq!(cursor["outputs"]["k"], json!({"v": 1}));
    }

    #[tokio::test]
    async fn restore_reads_outputs() {
        let store = Arc::new(MemoryConversationStore::new());
        let mut accumulator = OutputAccumulator {
            store: Some(store.clone()),
            ..OutputAccumulator::default()
        };
        accumulator.set("k", json!("v")).await;
        let restored = OutputAccumulator::restore(store, None, None, 0).await;
        assert_eq!(restored.get("k"), Some(&json!("v")));
    }

    #[tokio::test]
    async fn large_values_spill_with_prose_pointer() {
        let dir = tempfile::tempdir().unwrap();
        let mut accumulator = OutputAccumulator {
            spillover_dir: Some(dir.path().to_string_lossy().into_owned()),
            max_value_chars: 10,
            ..OutputAccumulator::default()
        };
        accumulator
            .set("big", json!({"text": "x".repeat(100)}))
            .await;
        let stored = accumulator.get("big").unwrap().as_str().unwrap();
        assert!(stored.starts_with("Output saved at: "));
        assert!(stored.contains("output_big.json"));
        let written = std::fs::read_to_string(dir.path().join("output_big.json")).unwrap();
        assert!(written.contains("\"text\""));
    }

    #[tokio::test]
    async fn short_strings_do_not_spill() {
        let dir = tempfile::tempdir().unwrap();
        let mut accumulator = OutputAccumulator {
            spillover_dir: Some(dir.path().to_string_lossy().into_owned()),
            max_value_chars: 10,
            ..OutputAccumulator::default()
        };
        accumulator.set("small", json!("short")).await;
        assert_eq!(accumulator.get("small"), Some(&json!("short")));
        assert!(!dir.path().join("output_small.txt").exists());
    }
}
