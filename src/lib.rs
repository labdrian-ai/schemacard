//! schemacard: a self-hosted knowledge service for your databases.
//!
//! It introspects source databases read-only, keeps their structure and the
//! meaning people add in its own SQLite store, and serves that catalog to AI
//! agents over MCP.

// `println!` panics when stdout is a closed pipe (`| head`); write through
// the CLI's `outln!`, which returns the error instead.
#![deny(clippy::print_stdout)]

pub mod bigquery;
pub mod cli;
pub mod config;
pub mod crypto;
pub mod dbt;
pub mod drivers;
pub mod joinpath;
pub mod mcp;
pub mod model;
pub mod repos;
pub mod s3;
pub mod snowflake;
pub mod store;
pub mod sync;
pub mod ui;
