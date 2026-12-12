//! Read-only access to Snowflake's SQL API v2: the source URL and its
//! credentials, key-pair JWTs, and a client that sends only one `SELECT`,
//! `SHOW` or `DESCRIBE` statement at a time.

pub mod auth;
pub mod client;
pub mod config;

pub use client::SnowflakeClient;
pub use config::SnowflakeConfig;
