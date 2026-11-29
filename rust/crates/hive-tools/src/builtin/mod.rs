//! In-process builtin tools: `read_file`, `write_file`, `terminal_exec`.
//!
//! Trace: RT-07. Parity: `tools/src/aden_tools/file_ops.py` (read/write),
//! `tools/src/terminal_tools/exec.py` (terminal), via
//! `go_hive/go-hive/internal/tools/builtin`.
//!
//! The file tools run inside a sandbox root: relative paths anchor to it,
//! absolute paths are accepted only when they resolve inside it, and symlink
//! targets are checked before any read or write. Writes are atomic
//! (`hive-foundation::atomicfs`) and go through the stale-edit guard: an
//! existing file must have been read first and must not have changed since.
//!
//! `terminal_exec` runs the command through `/bin/bash -lc` in its own process
//! group, with a default 60 s deadline (clamped to 600 s), per-stream 256 KiB
//! capture, optional stdin/env/cwd, and a process-group kill on timeout.
//!
//! Not ported here (G5/Phase 2 or Go-only P1): auto-promotion to background
//! jobs, `output_handle` spillover, PTY/job/search tool families and the
//! SaaS integrations. Capacity that is absent returns upstream-shaped errors
//! rather than fabricated success.

pub mod args;
pub mod file_state;
pub mod paths;
pub mod read;
pub mod terminal;
pub mod write;

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use serde_json::{Map, Value};

use crate::error::ToolError;
use crate::tool::{Tool, ToolResult};

pub use terminal::{DEFAULT_COMMAND_TIMEOUT, MAX_COMMAND_OUTPUT_BYTES, MAX_COMMAND_TIMEOUT};

/// Default line count returned by `read_file` when `limit` is 0.
pub const DEFAULT_READ_LIMIT: usize = 2000;
/// Maximum runes kept per line by the numbered view.
pub const MAX_READ_LINE_LENGTH: usize = 2000;
/// Byte budget for one `read_file` result.
pub const MAX_READ_OUTPUT_BYTES: usize = 50 * 1024;
/// Largest file `read_file` will open (10 MiB).
pub const MAX_READ_FILE_BYTES: u64 = 10 << 20;
/// Entries shown by a `read_file` directory listing.
pub const MAX_DIRECTORY_LISTING_ENTRIES: usize = 200;

/// Outcome of one builtin call. Expected failures (non-zero exit, refused
/// path, unreadable file) are content the model sees; infrastructure failures
/// are returned as `Err`.
#[derive(Clone, Debug, PartialEq)]
pub struct BuiltinResult {
    /// Content shown to the model.
    pub content: String,
    /// Whether the loop should mark this as an error.
    pub is_error: bool,
}

impl BuiltinResult {
    /// Plain text result.
    pub fn text(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            is_error: false,
        }
    }

    /// Error-marked result.
    pub fn error(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            is_error: true,
        }
    }

    /// Convert into the registry result type.
    pub fn into_tool_result(self, tool_use_id: impl Into<String>) -> ToolResult {
        ToolResult {
            tool_use_id: tool_use_id.into(),
            content: self.content,
            is_error: self.is_error,
            image_content: None,
        }
    }
}

/// Executes the builtin tools inside one sandbox root (one per session).
pub struct BuiltinToolbox {
    root: String,
    output_limit: usize,
    max_timeout: Duration,
    max_read_size: u64,
    safe_write_roots: Vec<PathBuf>,
    file_state: Mutex<file_state::FileStateCache>,
}

impl std::fmt::Debug for BuiltinToolbox {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BuiltinToolbox")
            .field("root", &self.root)
            .field("output_limit", &self.output_limit)
            .field("max_timeout", &self.max_timeout)
            .field("max_read_size", &self.max_read_size)
            .finish_non_exhaustive()
    }
}

impl Default for BuiltinToolbox {
    fn default() -> Self {
        Self::new("")
    }
}

impl BuiltinToolbox {
    /// A toolbox rooted at `root`; an empty root means the process working
    /// directory at call time.
    pub fn new(root: impl Into<String>) -> Self {
        Self {
            root: root.into(),
            output_limit: MAX_COMMAND_OUTPUT_BYTES,
            max_timeout: MAX_COMMAND_TIMEOUT,
            max_read_size: MAX_READ_FILE_BYTES,
            safe_write_roots: Vec::new(),
            file_state: Mutex::new(file_state::FileStateCache::new()),
        }
    }

    /// Override the per-stream terminal capture cap (tests/embedding).
    pub fn set_output_limit(&mut self, bytes: usize) {
        self.output_limit = bytes;
    }

    /// Override the read_file file-size cap (tests/embedding).
    pub fn set_max_read_size(&mut self, bytes: u64) {
        self.max_read_size = bytes;
    }

    /// Override the terminal deadline ceiling.
    pub fn set_max_timeout(&mut self, timeout: Duration) {
        self.max_timeout = timeout;
    }

    /// Configure the optional write ceiling (`write_safe_root`).
    ///
    /// Parity: `file_ops.py::register_file_tools(write_safe_root=...)`.
    pub fn set_safe_write_roots(&mut self, roots: impl IntoIterator<Item = PathBuf>) {
        self.safe_write_roots = roots.into_iter().collect();
    }

    /// The sandbox root as configured.
    pub fn root(&self) -> &str {
        &self.root
    }

    pub(crate) fn output_limit(&self) -> usize {
        if self.output_limit == 0 {
            MAX_COMMAND_OUTPUT_BYTES
        } else {
            self.output_limit
        }
    }

    pub(crate) fn max_timeout(&self) -> Duration {
        if self.max_timeout.is_zero() {
            MAX_COMMAND_TIMEOUT
        } else {
            self.max_timeout
        }
    }

    pub(crate) fn max_read_size(&self) -> u64 {
        if self.max_read_size == 0 {
            MAX_READ_FILE_BYTES
        } else {
            self.max_read_size
        }
    }

    pub(crate) fn safe_write_roots(&self) -> &[PathBuf] {
        &self.safe_write_roots
    }

    pub(crate) fn read_state(&self) -> std::sync::MutexGuard<'_, file_state::FileStateCache> {
        self.file_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Dispatch one builtin call by name.
    ///
    /// Unknown names are an infrastructure error; a tool-level failure is a
    /// [`BuiltinResult`] with `is_error` set (or plain text where upstream
    /// returns plain text).
    pub async fn execute(
        &self,
        name: &str,
        input: Map<String, Value>,
    ) -> Result<BuiltinResult, ToolError> {
        match name {
            "read_file" => Ok(read::read_file(self, &input)),
            "write_file" => Ok(write::write_file(self, &input)),
            "terminal_exec" => terminal::terminal_exec(self, &input).await,
            other => Err(ToolError::UnknownTool(other.to_string())),
        }
    }

    /// Resolve the sandbox root (absolute, symlink-free, must be a directory).
    pub(crate) fn root_path(&self) -> Result<PathBuf, ToolError> {
        paths::resolve_root(Path::new(&self.root))
    }
}

/// Raw tool definitions (they still declare framework context params).
pub fn definitions() -> Vec<Tool> {
    vec![
        read::read_file_definition(),
        write::write_file_definition(),
        terminal::terminal_exec_definition(),
    ]
}

/// Definitions as the model sees them (context params stripped).
pub fn model_definitions() -> Vec<Tool> {
    definitions()
        .into_iter()
        .map(|mut tool| {
            tool.parameters = crate::tool::strip_context_params(&tool.input_schema());
            tool
        })
        .collect()
}

/// Register the builtin tools on a registry under the given group name.
///
/// Each tool's executor runs against `toolbox`. The group is recorded so
/// allowlists, `@server:` references and the Tool Library can see the tools.
pub fn register_builtin_tools(
    registry: &mut crate::registry::ToolRegistry,
    toolbox: std::sync::Arc<BuiltinToolbox>,
    group: &str,
) -> usize {
    let mut names = Vec::new();
    for tool in definitions() {
        let name = tool.name.clone();
        let toolbox = std::sync::Arc::clone(&toolbox);
        let executor_name = name.clone();
        registry.register_async(name.clone(), tool, move |inputs| {
            let toolbox = std::sync::Arc::clone(&toolbox);
            let executor_name = executor_name.clone();
            Box::pin(async move {
                match toolbox.execute(&executor_name, inputs).await {
                    Ok(result) => Ok(result.into_tool_result("")),
                    Err(error) => Ok(ToolResult::json_error("", error.to_string())),
                }
            })
        });
        names.push(name);
    }
    registry.record_builtin_tools(group, &names);
    names.len()
}

#[cfg(test)]
mod tests {
    // Parity: builtin/read.go, write.go and exec.go definitions; the Python
    // sources are tools/src/aden_tools/file_ops.py and terminal_tools/exec.py.
    use super::*;

    #[test]
    fn definitions_include_the_three_builtins() {
        let defs = definitions();
        let names: Vec<&str> = defs.iter().map(|tool| tool.name.as_str()).collect();
        assert_eq!(names, vec!["read_file", "write_file", "terminal_exec"]);
        assert_eq!(
            defs[0].input_schema()["required"],
            serde_json::json!(["path"])
        );
        assert_eq!(
            defs[1].input_schema()["required"],
            serde_json::json!(["path", "content"])
        );
        assert_eq!(
            defs[2].input_schema()["required"],
            serde_json::json!(["command"])
        );
    }

    #[test]
    fn model_definitions_strip_context_params() {
        for tool in model_definitions() {
            let props = tool.input_schema()["properties"]
                .as_object()
                .cloned()
                .unwrap_or_default();
            assert!(
                !props.contains_key("session_cwd"),
                "{} leaked session_cwd",
                tool.name
            );
        }
        let raw = definitions();
        assert!(
            raw[0].input_schema()["properties"]
                .get("session_cwd")
                .is_some()
        );
        assert!(
            raw[2].input_schema()["properties"]
                .get("session_cwd")
                .is_some()
        );
    }

    #[tokio::test]
    async fn unknown_builtin_is_an_error() {
        let toolbox = BuiltinToolbox::new("");
        let error = toolbox
            .execute("nope", Map::new())
            .await
            .expect_err("unknown");
        assert_eq!(error.to_string(), "Unknown tool: nope");
    }

    // Parity: the limits documented by file_ops.py (10 MiB / 2000 lines /
    // 50 KiB) and terminal_tools/exec.py (256 KiB / 60 s / 600 s).
    #[test]
    fn limits_match_the_upstream_contract() {
        assert_eq!(DEFAULT_READ_LIMIT, 2000);
        assert_eq!(MAX_READ_LINE_LENGTH, 2000);
        assert_eq!(MAX_READ_OUTPUT_BYTES, 50 * 1024);
        assert_eq!(MAX_READ_FILE_BYTES, 10 << 20);
        assert_eq!(MAX_COMMAND_OUTPUT_BYTES, 256 * 1024);
        assert_eq!(DEFAULT_COMMAND_TIMEOUT, Duration::from_secs(60));
        assert_eq!(MAX_COMMAND_TIMEOUT, Duration::from_secs(600));
        assert_eq!(MAX_DIRECTORY_LISTING_ENTRIES, 200);
    }
}
