//! Library surface for the memory-mcp crate.
//!
//! `main.rs` is a thin binary; integration tests under `tests/` and any
//! external embedder consume the modules through this lib target.

pub mod backend;
pub mod server;
pub mod types;
