//! schemacard: a self-hosted knowledge service for your databases.
//!
//! It introspects source databases read-only, keeps their structure and the
//! meaning people add in its own SQLite store, and serves that catalog to AI
//! agents over MCP.

pub mod cli;
pub mod config;
pub mod crypto;
pub mod drivers;
pub mod joinpath;
pub mod mcp;
pub mod model;
pub mod store;
pub mod sync;
