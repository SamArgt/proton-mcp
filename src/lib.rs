//! Scoped Proton Mail MCP service with side-effect-free reads and opt-in writes.
pub mod auth;
pub mod config;
mod events;
pub mod guided;
pub mod index;
pub mod mail;
pub mod mcp;
pub mod observability;
pub mod runtime;
pub mod server;
mod storage;

/// Release images supply the stack version at compile time.
pub fn version() -> &'static str {
    option_env!("PROTON_MCP_VERSION")
        .filter(|v| !v.is_empty())
        .unwrap_or(env!("CARGO_PKG_VERSION"))
}
