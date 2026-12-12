//! Read-only access to BigQuery's REST API v2: the source URL and its
//! credentials, the service-account JWT exchange, and a client that only
//! lists datasets and tables and reads table metadata.

pub mod auth;
pub mod client;
pub mod config;

pub use client::BigQueryClient;
pub use config::BigQueryConfig;
