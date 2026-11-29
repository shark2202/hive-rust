//! Registry client for the Hive community skill registry (upstream `registry.py`).
//!
//! Trace: DATA-07. Fetches a skill index, caches it for one hour, and offers
//! search / pack / git-source lookups. Every public method degrades to
//! `None`/empty on failure and never panics.
//!
//! The crate's allowed dependency set has no HTTP client, so network fetching
//! is injected ([`RegistryClient::fetcher`]); without one the client serves a
//! fresh or stale local cache, which is the upstream fallback path.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Map, Value};

use crate::pyutil::{json_truthy, parse_python_iso, py_str_json, python_isoformat, utc_now};

pub const DEFAULT_REGISTRY_URL: &str = "https://raw.githubusercontent.com/hive-skill-registry/hive-skill-registry/main/skill_index.json";
pub const CACHE_TTL_SECONDS: i64 = 3600;

/// `(git_url, subdirectory)` for a registry skill.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GitSource {
    pub git_url: String,
    pub subdirectory: Option<String>,
}

/// Injected network fetch: URL → response bytes.
pub type IndexFetcher = Box<dyn Fn(&str) -> Option<Vec<u8>>>;

/// Client for the Hive community skill registry.
pub struct RegistryClient {
    url: String,
    index_path: PathBuf,
    metadata_path: PathBuf,
    /// Injected network fetch; `None` means "offline, use the cache".
    pub fetcher: Option<IndexFetcher>,
}

impl RegistryClient {
    /// Build a client. `registry_url` falls back to `HIVE_REGISTRY_URL`, then
    /// the default index URL; `cache_dir` falls back to
    /// `<HIVE_HOME>/registry_cache`.
    pub fn new(registry_url: Option<String>, cache_dir: Option<PathBuf>) -> Self {
        let url = registry_url
            .filter(|value| !value.is_empty())
            .or_else(|| {
                std::env::var("HIVE_REGISTRY_URL")
                    .ok()
                    .filter(|value| !value.is_empty())
            })
            .unwrap_or_else(|| DEFAULT_REGISTRY_URL.to_string());
        let cache_root = cache_dir.unwrap_or_else(|| {
            hive_home::resolve()
                .map(|home| home.root.join("registry_cache"))
                .unwrap_or_else(|_| std::env::temp_dir().join("hive-registry-cache"))
        });
        Self {
            url,
            index_path: cache_root.join("skill_index.json"),
            metadata_path: cache_root.join("metadata.json"),
            fetcher: None,
        }
    }

    /// Attach a network fetcher.
    pub fn with_fetcher(mut self, fetcher: IndexFetcher) -> Self {
        self.fetcher = Some(fetcher);
        self
    }

    pub fn url(&self) -> &str {
        &self.url
    }

    pub fn index_path(&self) -> &Path {
        &self.index_path
    }

    pub fn metadata_path(&self) -> &Path {
        &self.metadata_path
    }

    /// Return the registry index, using the fresh cache unless forced.
    pub fn fetch_index(&self, force_refresh: bool) -> Option<Map<String, Value>> {
        if !force_refresh
            && self.is_cache_fresh()
            && let Some(cached) = self.load_cache()
        {
            return Some(cached);
        }
        let raw = self.fetcher.as_ref().and_then(|fetch| fetch(&self.url));
        let Some(raw) = raw else {
            return self.load_cache();
        };
        let Ok(text) = String::from_utf8(raw) else {
            return self.load_cache();
        };
        match serde_json::from_str::<Value>(&text) {
            Ok(Value::Object(object)) => {
                self.save_cache(&object);
                Some(object)
            }
            _ => self.load_cache(),
        }
    }

    /// Case-insensitive substring search across name, description and tags.
    pub fn search(&self, query: &str) -> Vec<Map<String, Value>> {
        let Some(index) = self.fetch_index(false) else {
            return Vec::new();
        };
        let Some(Value::Array(skills)) = index.get("skills") else {
            return Vec::new();
        };
        let query = query.to_lowercase();
        let mut results = Vec::new();
        for entry in skills {
            let Some(entry) = entry.as_object() else {
                continue;
            };
            let name = entry
                .get("name")
                .map(py_str_json)
                .unwrap_or_default()
                .to_lowercase();
            let description = entry
                .get("description")
                .map(py_str_json)
                .unwrap_or_default()
                .to_lowercase();
            let tags = match entry.get("tags") {
                Some(Value::Array(items)) => items
                    .iter()
                    .map(py_str_json)
                    .collect::<Vec<_>>()
                    .join(" ")
                    .to_lowercase(),
                Some(value) => py_str_json(value).to_lowercase(),
                None => String::new(),
            };
            if name.contains(&query) || description.contains(&query) || tags.contains(&query) {
                results.push(entry.clone());
            }
        }
        results
    }

    /// Look up a single skill by exact name.
    pub fn get_skill_entry(&self, name: &str) -> Option<Map<String, Value>> {
        let index = self.fetch_index(false)?;
        let Value::Array(skills) = index.get("skills")? else {
            return None;
        };
        skills
            .iter()
            .filter_map(Value::as_object)
            .find(|entry| entry.get("name") == Some(&Value::String(name.to_string())))
            .cloned()
    }

    /// Skill names in a starter pack.
    pub fn get_pack(&self, pack_name: &str) -> Option<Vec<String>> {
        let index = self.fetch_index(false)?;
        let Value::Array(packs) = index.get("packs")? else {
            return None;
        };
        for pack in packs {
            let Some(pack) = pack.as_object() else {
                continue;
            };
            if pack.get("name") != Some(&Value::String(pack_name.to_string())) {
                continue;
            }
            let Some(Value::Array(skills)) = pack.get("skills") else {
                continue;
            };
            return Some(
                skills
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect(),
            );
        }
        None
    }

    /// `(git_url, subdirectory)` for a skill, or `None`.
    pub fn resolve_git_url(&self, name: &str) -> Option<GitSource> {
        let entry = self.get_skill_entry(name)?;
        let git_url = entry.get("git_url").filter(|value| json_truthy(value))?;
        let git_url = py_str_json(git_url);
        let subdirectory = entry
            .get("subdirectory")
            .filter(|value| json_truthy(value))
            .map(py_str_json);
        Some(GitSource {
            git_url,
            subdirectory,
        })
    }

    /// Read the cached index; absent/corrupt/non-object reads as `None`.
    pub fn load_cache(&self) -> Option<Map<String, Value>> {
        let text = fs::read_to_string(&self.index_path).ok()?;
        match serde_json::from_str::<Value>(&text).ok()? {
            Value::Object(object) => Some(object),
            _ => None,
        }
    }

    /// Write the index and its fetch timestamp atomically.
    pub fn save_cache(&self, data: &Map<String, Value>) {
        let Ok(index) = serde_json::to_vec_pretty(&Value::Object(data.clone())) else {
            return;
        };
        if hive_foundation::atomicfs::write_file(&self.index_path, &index, Some(0o644)).is_err() {
            return;
        }
        let meta = serde_json::json!({"last_fetched": python_isoformat(utc_now())});
        if let Ok(payload) = serde_json::to_vec_pretty(&meta) {
            let _ =
                hive_foundation::atomicfs::write_file(&self.metadata_path, &payload, Some(0o644));
        }
    }

    /// Whether the cached index was fetched within the TTL.
    pub fn is_cache_fresh(&self) -> bool {
        let Ok(text) = fs::read_to_string(&self.metadata_path) else {
            return false;
        };
        let Ok(Value::Object(meta)) = serde_json::from_str::<Value>(&text) else {
            return false;
        };
        let Some(last) = meta
            .get("last_fetched")
            .and_then(Value::as_str)
            .and_then(parse_python_iso)
        else {
            return false;
        };
        let age = utc_now().signed_duration_since(last);
        age < chrono::Duration::from_std(Duration::from_secs(CACHE_TTL_SECONDS as u64))
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_index() -> Map<String, Value> {
        serde_json::json!({
            "version": 1,
            "skills": [
                {
                    "name": "deep-research",
                    "description": "Multi-step web research with source verification.",
                    "version": "1.0.0",
                    "author": "anthropics",
                    "license": "MIT",
                    "tags": ["research", "web"],
                    "git_url": "https://github.com/anthropics/skills",
                    "subdirectory": "deep-research",
                    "trust_tier": "official"
                },
                {
                    "name": "code-review",
                    "description": "Automated code review for style and correctness.",
                    "version": "0.9.0",
                    "author": "contributor",
                    "tags": ["code", "review"],
                    "git_url": "https://github.com/contributor/code-review",
                    "subdirectory": null,
                    "trust_tier": "community"
                }
            ],
            "packs": [
                {
                    "name": "research-starter",
                    "description": "Research-focused skill bundle",
                    "skills": ["deep-research"]
                }
            ]
        })
        .as_object()
        .unwrap()
        .clone()
    }

    fn client() -> (tempfile::TempDir, RegistryClient) {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path().join("registry_cache");
        let client = RegistryClient::new(
            Some("https://example.com/skill_index.json".to_string()),
            Some(cache),
        );
        (dir, client)
    }

    fn write_cache(client: &RegistryClient, last_fetched: Option<String>) {
        client.save_cache(&sample_index());
        if let Some(last_fetched) = last_fetched {
            let meta = serde_json::json!({"last_fetched": last_fetched});
            fs::write(client.metadata_path(), serde_json::to_vec(&meta).unwrap()).unwrap();
        }
    }

    // Parity: tests/test_skill_registry.py::TestFetchIndex::test_returns_none_on_network_error
    #[test]
    fn network_none_returns_cache_or_none() {
        let (_dir, client) = client();
        let client = client.with_fetcher(Box::new(|_| None));
        assert!(client.fetch_index(false).is_none());
    }

    // Parity: tests/test_skill_registry.py::TestFetchIndex::test_fetches_and_caches_index
    #[test]
    fn fetches_and_caches_index() {
        let (_dir, client) = client();
        let raw = serde_json::to_vec(&Value::Object(sample_index())).unwrap();
        let client = client.with_fetcher(Box::new(move |_| Some(raw.clone())));
        let index = client.fetch_index(false).unwrap();
        assert_eq!(index["skills"].as_array().unwrap().len(), 2);
        assert!(client.index_path().is_file());
    }

    // Parity: tests/test_skill_registry.py::TestFetchIndex::test_uses_fresh_cache_without_network
    #[test]
    fn fresh_cache_skips_network() {
        let (_dir, client) = client();
        write_cache(&client, Some(python_isoformat(utc_now())));
        let hits = std::rc::Rc::new(std::cell::Cell::new(0));
        let captured = std::rc::Rc::clone(&hits);
        let client = client.with_fetcher(Box::new(move |_| {
            captured.set(captured.get() + 1);
            None
        }));
        assert!(client.fetch_index(false).is_some());
        assert_eq!(hits.get(), 0);
    }

    // Parity: tests/test_skill_registry.py::TestFetchIndex::test_refreshes_when_cache_is_stale
    #[test]
    fn stale_cache_refreshes() {
        let (_dir, client) = client();
        let old = python_isoformat(utc_now() - chrono::Duration::seconds(CACHE_TTL_SECONDS + 60));
        write_cache(&client, Some(old));
        let hits = std::rc::Rc::new(std::cell::Cell::new(0));
        let captured = std::rc::Rc::clone(&hits);
        let raw = serde_json::to_vec(&Value::Object(sample_index())).unwrap();
        let client = client.with_fetcher(Box::new(move |_| {
            captured.set(captured.get() + 1);
            Some(raw.clone())
        }));
        client.fetch_index(false);
        assert_eq!(hits.get(), 1);
    }

    // Parity: tests/test_skill_registry.py::TestFetchIndex::test_force_refresh_bypasses_fresh_cache
    #[test]
    fn force_refresh_bypasses_fresh_cache() {
        let (_dir, client) = client();
        write_cache(&client, Some(python_isoformat(utc_now())));
        let hits = std::rc::Rc::new(std::cell::Cell::new(0));
        let captured = std::rc::Rc::clone(&hits);
        let raw = serde_json::to_vec(&Value::Object(sample_index())).unwrap();
        let client = client.with_fetcher(Box::new(move |_| {
            captured.set(captured.get() + 1);
            Some(raw.clone())
        }));
        client.fetch_index(true);
        assert_eq!(hits.get(), 1);
    }

    // Parity: tests/test_skill_registry.py::TestFetchIndex::test_falls_back_to_stale_cache_on_network_error
    #[test]
    fn stale_cache_fallback_on_network_error() {
        let (_dir, client) = client();
        write_cache(&client, None);
        let client = client.with_fetcher(Box::new(|_| None));
        let index = client.fetch_index(false).unwrap();
        assert_eq!(index["version"], 1);
    }

    fn stubbed() -> (tempfile::TempDir, RegistryClient) {
        let (dir, client) = client();
        let raw = serde_json::to_vec(&Value::Object(sample_index())).unwrap();
        let client = client.with_fetcher(Box::new(move |_| Some(raw.clone())));
        (dir, client)
    }

    // Parity: tests/test_skill_registry.py::TestSearch
    #[test]
    fn search_matches_name_description_tag_case_insensitively() {
        let (_dir, client) = stubbed();
        assert_eq!(client.search("deep").len(), 1);
        assert!(
            client
                .search("source verification")
                .iter()
                .any(|entry| entry["name"] == "deep-research")
        );
        assert!(
            client
                .search("review")
                .iter()
                .any(|entry| entry["name"] == "code-review")
        );
        assert_eq!(client.search("DEEP").len(), 1);
        assert!(client.search("xyzzy-no-match").is_empty());
    }

    #[test]
    fn search_unavailable_returns_empty() {
        let (_dir, client) = client();
        let client = client.with_fetcher(Box::new(|_| None));
        assert!(client.search("anything").is_empty());
    }

    // Parity: tests/test_skill_registry.py::TestGetSkillEntry
    #[test]
    fn get_skill_entry_exact_name() {
        let (_stub_dir, stubbed_client) = stubbed();
        let entry = stubbed_client.get_skill_entry("deep-research").unwrap();
        assert_eq!(entry["name"], "deep-research");
        assert!(stubbed_client.get_skill_entry("nonexistent").is_none());
        let (_dir, client) = client();
        let client = client.with_fetcher(Box::new(|_| None));
        assert!(client.get_skill_entry("deep-research").is_none());
    }

    // Parity: tests/test_skill_registry.py::TestGetPack
    #[test]
    fn get_pack_names() {
        let (_stub_dir, stubbed_client) = stubbed();
        assert_eq!(
            stubbed_client.get_pack("research-starter"),
            Some(vec!["deep-research".to_string()])
        );
        assert!(stubbed_client.get_pack("nonexistent-pack").is_none());
        let (_dir, client) = client();
        let client = client.with_fetcher(Box::new(|_| None));
        assert!(client.get_pack("research-starter").is_none());
    }

    // Parity: tests/test_skill_registry.py::TestResolveGitUrl
    #[test]
    fn resolve_git_url_sources() {
        let (_dir, client) = stubbed();
        let source = client.resolve_git_url("deep-research").unwrap();
        assert_eq!(source.git_url, "https://github.com/anthropics/skills");
        assert_eq!(source.subdirectory.as_deref(), Some("deep-research"));
        let source = client.resolve_git_url("code-review").unwrap();
        assert_eq!(source.subdirectory, None);
        assert!(client.resolve_git_url("not-there").is_none());
    }

    // Parity: tests/test_skill_registry.py::TestCacheAtomicWrite
    #[test]
    fn cache_round_trip_and_no_temp_files() {
        let (dir, client) = client();
        client.save_cache(&sample_index());
        assert!(client.index_path().is_file());
        assert_eq!(client.load_cache(), Some(sample_index()));
        for entry in fs::read_dir(dir.path().join("registry_cache")).unwrap() {
            let name = entry.unwrap().file_name().to_string_lossy().into_owned();
            assert!(!name.contains(".tmp"), "leftover temp file {name}");
        }
    }

    #[test]
    fn load_cache_absent_is_none() {
        let (_dir, client) = client();
        assert!(client.load_cache().is_none());
    }

    #[test]
    fn corrupt_cache_is_none() {
        let (_dir, client) = client();
        fs::create_dir_all(client.index_path().parent().unwrap()).unwrap();
        fs::write(client.index_path(), "{not json").unwrap();
        assert!(client.load_cache().is_none());
    }
}
