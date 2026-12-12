//! Read-only drivers that introspect a source database.
//!
//! A driver turns a connection string into a [`Snapshot`]. Adding a new
//! database (MySQL, BigQuery, ...) means implementing [`Driver`] and listing
//! it in [`by_name`]; nothing else in schemacard knows about drivers.

use std::future::Future;
use std::pin::Pin;

use anyhow::Result;

use crate::model::Snapshot;

pub mod bigquery;
#[cfg(feature = "duckdb")]
pub mod duckdb;
pub mod mysql;
pub mod postgres;
pub mod postgres_tls;
pub mod s3;
pub mod snowflake;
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

    /// Whether this build can use the driver, checked before a connection
    /// string is read.
    fn available(&self) -> Result<()> {
        Ok(())
    }
}

/// Names of the drivers. `duckdb` is listed in every build; one built
/// without the cargo feature `duckdb` says how to get it.
pub const NAMES: &[&str] = &[
    "bigquery",
    "duckdb",
    "mysql",
    "postgres",
    "s3",
    "snowflake",
    "sqlite",
];

/// Looks up a driver by name.
pub fn by_name(name: &str) -> Option<Box<dyn Driver>> {
    match name {
        "bigquery" => Some(Box::new(bigquery::BigQueryDriver)),
        #[cfg(feature = "duckdb")]
        "duckdb" => Some(Box::new(duckdb::DuckdbDriver)),
        #[cfg(not(feature = "duckdb"))]
        "duckdb" => Some(Box::new(NotBuilt("duckdb"))),
        "mysql" | "mariadb" => Some(Box::new(mysql::MysqlDriver)),
        "postgres" | "postgresql" => Some(Box::new(postgres::PostgresDriver)),
        "sqlite" => Some(Box::new(sqlite::SqliteDriver)),
        "s3" => Some(Box::new(s3::S3Driver)),
        "snowflake" => Some(Box::new(snowflake::SnowflakeDriver)),
        _ => None,
    }
}

/// A driver behind a cargo feature this build left out: it refuses to add
/// or sync a source and names the feature to build with.
#[cfg(not(feature = "duckdb"))]
struct NotBuilt(&'static str);

#[cfg(not(feature = "duckdb"))]
impl NotBuilt {
    fn refusal(&self) -> anyhow::Error {
        anyhow::anyhow!(
            "this schemacard was built without the {0} driver: build it with \
             `cargo build --release --features {0}`",
            self.0
        )
    }
}

#[cfg(not(feature = "duckdb"))]
impl Driver for NotBuilt {
    fn name(&self) -> &'static str {
        self.0
    }

    fn introspect<'a>(&'a self, _dsn: &'a str) -> BoxFuture<'a, Result<Snapshot>> {
        Box::pin(async move { Err(self.refusal()) })
    }

    fn normalize_dsn(&self, _dsn: &str) -> Result<String> {
        Err(self.refusal())
    }

    fn available(&self) -> Result<()> {
        Err(self.refusal())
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

    #[cfg(not(feature = "duckdb"))]
    #[tokio::test]
    async fn a_build_without_duckdb_says_how_to_get_it() {
        let driver = by_name("duckdb").unwrap();
        for err in [
            driver.available().unwrap_err(),
            driver.normalize_dsn("/data/shop.duckdb").unwrap_err(),
            driver.introspect("/data/shop.duckdb").await.unwrap_err(),
        ] {
            let err = err.to_string();
            assert!(err.contains("--features duckdb"), "{err}");
            assert!(!err.contains("shop"), "{err}");
        }
    }
}
