//! Read-only drivers that introspect a source database.
//!
//! A driver turns a connection string into a [`Snapshot`]. Adding a new
//! database (MySQL, BigQuery, ...) means implementing [`Driver`] and listing
//! it in [`by_name`]; nothing else in schemacard knows about drivers.

use std::future::Future;
use std::pin::Pin;

use anyhow::Result;

use crate::model::Snapshot;

pub mod mysql;
pub mod postgres;
pub mod postgres_tls;
pub mod s3;
pub mod sqlite;

/// A boxed future, so drivers stay object safe.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

pub trait Driver: Send + Sync {
    /// The name used on the command line and stored with each source.
    fn name(&self) -> &'static str;

    /// Connects read-only and reads the structure of the database.
    /// Errors must not contain the connection string.
    fn introspect<'a>(&'a self, dsn: &'a str) -> BoxFuture<'a, Result<Snapshot>>;

    /// Normalizes a connection string before it is stored, such as turning
    /// a relative SQLite path into an absolute one.
    fn normalize_dsn(&self, dsn: &str) -> Result<String> {
        Ok(dsn.to_string())
    }
}

/// Names of the drivers this build supports.
pub const NAMES: &[&str] = &["mysql", "postgres", "s3", "sqlite"];

/// Looks up a driver by name.
pub fn by_name(name: &str) -> Option<Box<dyn Driver>> {
    match name {
        "mysql" | "mariadb" => Some(Box::new(mysql::MysqlDriver)),
        "postgres" | "postgresql" => Some(Box::new(postgres::PostgresDriver)),
        "sqlite" => Some(Box::new(sqlite::SqliteDriver)),
        "s3" => Some(Box::new(s3::S3Driver)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_drivers_resolve() {
        for name in NAMES {
            assert_eq!(by_name(name).unwrap().name(), *name);
        }
        assert_eq!(by_name("mariadb").unwrap().name(), "mysql");
        assert!(by_name("oracle").is_none());
    }
}
