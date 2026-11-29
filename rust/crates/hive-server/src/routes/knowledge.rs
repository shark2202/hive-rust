//! Skills, memories, prompts and MCP routes (SRV-06).
//!
//! Upstream: `framework/server/routes_skills.py`, `routes_memories.py`,
//! `routes_prompts.py`, `routes_mcp.py`.
//! No routes are wired yet; this is the registration seam.

use axum::Router;

use crate::app::AppState;

/// Register the knowledge group (currently empty).
pub fn register(router: Router<AppState>) -> Router<AppState> {
    router
}
