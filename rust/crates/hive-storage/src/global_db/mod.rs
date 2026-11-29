//! Cloud team global-DB access (HTTP client, safe SQL, count cache, CLI).
//!
//! Trace: DATA-04. Parity: `framework/global_db/`; reference
//! `go_hive/go-hive/internal/globaldb/`.

pub mod cli;
pub mod client;
pub mod count_cache;
pub mod grid_query;

pub use cli::{CliOutcome, EXPORT_PAGE, IMPORT_BATCH};
pub use client::{Client, HttpRequest, HttpResponse, Transport, parse_cloud_config, quote_table};
pub use count_cache::{
    CountSnapshot, TableCount, TableCountCache, fetch_global_counts, global_count_cache,
    global_was_used, note_global_used, record_global_tables,
};
pub use grid_query::{
    Filter, SelectOptions, SqlBuildError, build_count, build_delete, build_filter_clause,
    build_group_counts, build_search_clause, build_select, quote_ident, sql_literal,
};
