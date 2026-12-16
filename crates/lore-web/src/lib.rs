//! Web server and static site generator for lore.
//!
//! `lore serve` — local axum dev server for browsing articles.
//! `lore publish` — pre-renders entire corpus to static HTML + JSON.

mod home;
mod og;
pub mod api;
pub mod publish;
pub mod server;

/// `/llms.txt`: the API and MCP endpoint, for agents.
pub const LLMS_TXT: &str = include_str!("../../../docs/llms.txt");
