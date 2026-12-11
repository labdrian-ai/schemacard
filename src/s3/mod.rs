//! Read-only access to S3-compatible object storage (AWS S3, MinIO,
//! Cloudflare R2): the source URL, a SigV4 signer and a client that only
//! lists objects and reads byte ranges.

pub mod client;
pub mod config;
pub mod csv;
pub mod parquet;
pub mod sigv4;

pub use client::{ObjectInfo, S3Client};
pub use config::S3Config;
