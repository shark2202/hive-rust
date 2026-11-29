//! Reusable cache of table row counts + last-updated time.
//!
//! Trace: DATA-04. Parity: `framework/global_db/count_cache.py`; reference
//! `go_hive/go-hive/internal/globaldb/count_cache.go`.
//!
//! Three actors: writers call [`TableCountCache::mark_dirty`], known-fresh
//! sources call [`TableCountCache::record`], and readers call
//! [`TableCountCache::snapshot`], which refreshes lazily when dirty or stale.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use serde_json::{Map, Value};

use crate::error::StorageError;
use crate::global_db::client::Client;

/// One `(table, row_count)` pair.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TableCount {
    /// Table name.
    pub name: String,
    /// Row count.
    pub count: i64,
}

/// Point-in-time view returned by [`TableCountCache::snapshot`].
#[derive(Clone, Debug, PartialEq)]
pub struct CountSnapshot {
    /// Cached counts.
    pub tables: Vec<TableCount>,
    /// Wall-clock of the last refresh/record.
    pub updated_at: DateTime<Utc>,
    /// Seconds since that refresh.
    pub age_seconds: f64,
}

type Fetcher = Box<dyn Fn() -> Result<Vec<TableCount>, StorageError> + Send + Sync>;

#[derive(Debug, Default)]
struct Inner {
    counts: Option<Vec<TableCount>>,
    mono: Option<Instant>,
    wall: Option<DateTime<Utc>>,
    dirty: bool,
}

/// Generic `table -> row count` cache with last-updated + invalidation.
pub struct TableCountCache {
    fetcher: Fetcher,
    ttl: Duration,
    inner: Mutex<Inner>,
}

impl TableCountCache {
    /// Create a cache backed by `fetcher`.
    pub fn new<F>(fetcher: F, ttl_seconds: f64) -> Self
    where
        F: Fn() -> Result<Vec<TableCount>, StorageError> + Send + Sync + 'static,
    {
        Self {
            fetcher: Box::new(fetcher),
            ttl: Duration::from_secs_f64(ttl_seconds.max(0.0)),
            inner: Mutex::new(Inner {
                dirty: true,
                ..Inner::default()
            }),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// A write happened — force a refresh on the next read.
    pub fn mark_dirty(&self) {
        self.lock().dirty = true;
    }

    /// Populate from counts a caller already fetched (no extra round-trip).
    pub fn record(&self, counts: &[TableCount]) {
        let mut inner = self.lock();
        inner.counts = Some(counts.to_vec());
        stamp(&mut inner);
    }

    fn fresh_locked(&self, inner: &Inner) -> bool {
        inner.counts.is_some()
            && inner.mono.is_some()
            && !inner.dirty
            && inner.mono.is_some_and(|mono| mono.elapsed() <= self.ttl)
    }

    /// Return current counts, refreshing lazily when dirty/stale/forced.
    ///
    /// `None` only when there is nothing cached *and* the fetch fails; a failed
    /// refresh with prior data falls back to the last-known counts.
    pub fn snapshot(&self, force: bool) -> Option<CountSnapshot> {
        let mut inner = self.lock();
        if force || !self.fresh_locked(&inner) {
            match (self.fetcher)() {
                Err(_) => {
                    inner.counts.as_ref()?;
                }
                Ok(counts) => {
                    inner.counts = Some(counts);
                    stamp(&mut inner);
                }
            }
        }
        let counts = inner.counts.as_ref()?;
        let wall = inner.wall?;
        let mono = inner.mono?;
        Some(CountSnapshot {
            tables: counts.clone(),
            updated_at: wall,
            age_seconds: mono.elapsed().as_secs_f64().max(0.0),
        })
    }
}

fn stamp(inner: &mut Inner) {
    inner.mono = Some(Instant::now());
    inner.wall = Some(Utc::now());
    inner.dirty = false;
}

/// Shared instance used across the runtime.
pub fn global_count_cache() -> &'static TableCountCache {
    static GLOBAL: OnceLock<TableCountCache> = OnceLock::new();
    GLOBAL.get_or_init(|| {
        TableCountCache::new(
            || {
                Err(StorageError::NotSignedIn(
                    "Sign in to use the shared global DB — no cloud session (HIVE_CLOUD_JWT / HIVE_CLOUD_BASE unset)."
                        .to_string(),
                ))
            },
            60.0,
        )
    })
}

static GLOBAL_USED: AtomicBool = AtomicBool::new(false);

/// Mark that a global-scope tracker tool was used (read or write).
pub fn note_global_used() {
    GLOBAL_USED.store(true, Ordering::SeqCst);
}

/// Whether the agent has touched the global DB this process.
pub fn global_was_used() -> bool {
    GLOBAL_USED.load(Ordering::SeqCst)
}

/// Fetch row counts for the team's global-DB tables.
pub fn fetch_global_counts(client: &Client) -> Result<Vec<TableCount>, StorageError> {
    let response = client.list_tables()?;
    let Some(tables) = response.get("tables").and_then(Value::as_array) else {
        return Ok(Vec::new());
    };
    let mut out = Vec::with_capacity(tables.len());
    for table in tables {
        let Some(table) = table.as_object() else {
            continue;
        };
        let Some(name) = table.get("name").and_then(Value::as_str) else {
            continue;
        };
        if name.is_empty() {
            continue;
        }
        out.push(TableCount {
            name: name.to_string(),
            count: int_or_zero(table.get("row_count")),
        });
    }
    Ok(out)
}

/// Refresh the shared cache from a `/v1/global-db/tables` response (UI path).
pub fn record_global_tables(tables: &[Map<String, Value>]) {
    let counts: Vec<TableCount> = tables
        .iter()
        .filter_map(|table| {
            let name = table.get("name").and_then(Value::as_str)?;
            if name.is_empty() {
                return None;
            }
            Some(TableCount {
                name: name.to_string(),
                count: int_or_zero(table.get("row_count")),
            })
        })
        .collect();
    global_count_cache().record(&counts);
}

fn int_or_zero(value: Option<&Value>) -> i64 {
    match value {
        None | Some(Value::Null) => 0,
        Some(Value::Bool(flag)) => i64::from(*flag),
        Some(Value::Number(number)) => {
            if let Some(int) = number.as_i64() {
                int
            } else if let Some(uint) = number.as_u64() {
                i64::try_from(uint).unwrap_or(i64::MAX)
            } else {
                number.as_f64().map(|value| value as i64).unwrap_or(0)
            }
        }
        Some(Value::String(text)) => text.parse().unwrap_or(0),
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    // Parity: framework/global_db/count_cache.py
    use super::*;
    use crate::global_db::client::{HttpResponse, RecordingTransport};
    use serde_json::json;
    use std::sync::Arc;

    #[test]
    fn snapshot_returns_none_when_fetch_fails_and_nothing_cached() {
        let cache = TableCountCache::new(|| Err(StorageError::message("offline")), 60.0);
        assert!(cache.snapshot(false).is_none());
    }

    #[test]
    fn record_populates_and_snapshot_is_fresh() {
        let cache = TableCountCache::new(|| Err(StorageError::message("offline")), 60.0);
        cache.record(&[TableCount {
            name: "leads".to_string(),
            count: 3,
        }]);
        let snapshot = cache.snapshot(false).unwrap();
        assert_eq!(snapshot.tables[0].count, 3);
        assert!(snapshot.age_seconds >= 0.0);
    }

    #[test]
    fn dirty_forces_refresh_and_failure_keeps_stale() {
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = Arc::clone(&calls);
        let cache = TableCountCache::new(
            move || {
                counter.fetch_add(1, Ordering::SeqCst);
                Err(StorageError::message("offline"))
            },
            60.0,
        );
        cache.record(&[TableCount {
            name: "leads".to_string(),
            count: 1,
        }]);
        cache.mark_dirty();
        let snapshot = cache.snapshot(false).unwrap();
        assert_eq!(snapshot.tables[0].count, 1);
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // A forced refresh over prior data also falls back.
        assert!(cache.snapshot(true).is_some());
    }

    #[test]
    fn ttl_expiry_refreshes() {
        let cache = TableCountCache::new(
            || {
                Ok(vec![TableCount {
                    name: "fresh".to_string(),
                    count: 9,
                }])
            },
            0.01,
        );
        cache.record(&[TableCount {
            name: "stale".to_string(),
            count: 1,
        }]);
        std::thread::sleep(Duration::from_millis(20));
        let snapshot = cache.snapshot(false).unwrap();
        assert_eq!(snapshot.tables[0].name, "fresh");
    }

    #[test]
    fn fetch_global_counts_reads_tables_envelope() {
        let transport = Arc::new(RecordingTransport::new(HttpResponse {
            status: 200,
            body: serde_json::to_vec(&json!({
                "tables": [
                    {"name": "leads", "row_count": 5},
                    {"name": "contacts", "row_count": "7"},
                    {"name": "", "row_count": 1},
                    {"row_count": 2}
                ]
            }))
            .unwrap(),
        }));
        let client = Client::new("https://api.example.com", "jwt", transport);
        let counts = fetch_global_counts(&client).unwrap();
        assert_eq!(
            counts,
            vec![
                TableCount {
                    name: "leads".to_string(),
                    count: 5
                },
                TableCount {
                    name: "contacts".to_string(),
                    count: 7
                }
            ]
        );
    }

    #[test]
    fn record_global_tables_updates_shared_cache() {
        note_global_used();
        assert!(global_was_used());
        record_global_tables(&[json!({"name": "leads", "row_count": 4})
            .as_object()
            .unwrap()
            .clone()]);
        let snapshot = global_count_cache().snapshot(true).unwrap();
        assert_eq!(snapshot.tables[0].name, "leads");
        assert_eq!(snapshot.tables[0].count, 4);
    }

    #[test]
    fn int_or_zero_coercions() {
        assert_eq!(int_or_zero(None), 0);
        assert_eq!(int_or_zero(Some(&Value::Null)), 0);
        assert_eq!(int_or_zero(Some(&json!(true))), 1);
        assert_eq!(int_or_zero(Some(&json!(4.0))), 4);
        assert_eq!(int_or_zero(Some(&json!("6"))), 6);
        assert_eq!(int_or_zero(Some(&json!("nope"))), 0);
    }
}
