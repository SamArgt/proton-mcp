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
