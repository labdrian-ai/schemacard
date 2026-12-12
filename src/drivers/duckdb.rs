//! DuckDB driver. Opens one database file read-only and reads DuckDB's
//! catalog functions. Built only with the cargo feature `duckdb`.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context, Result, anyhow, bail};
use duckdb::types::Value;
use duckdb::{AccessMode, Config, Connection};

use super::{BoxFuture, Driver};
use crate::model::{Column, ForeignKey, Properties, Snapshot, Table, TableKind};

pub struct DuckdbDriver;

impl Driver for DuckdbDriver {
    fn name(&self) -> &'static str {
        "duckdb"
    }

    fn introspect<'a>(&'a self, dsn: &'a str) -> BoxFuture<'a, Result<Snapshot>> {
        let dsn = dsn.to_string();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || {
                let conn = open_read_only(&dsn)?;
                introspect(&conn).map_err(|e| without_path(e, &dsn))
            })
            .await
            .context("duckdb introspection task failed")?
        })
    }

    /// The path becomes absolute, and the file is opened read-only and its
    /// catalog read now, so a typo or a file that is not a DuckDB database
    /// is caught when the source is added. Errors never quote the input.
    fn normalize_dsn(&self, dsn: &str) -> Result<String> {
        let path = checked_path(dsn)?;
        let normalized = path
            .canonicalize()
            .context("cannot resolve the duckdb file's path")?
            .to_string_lossy()
            .into_owned();
        let conn = open_read_only(&normalized)?;
        introspect(&conn).map_err(|e| without_path(e, &normalized))?;
        Ok(normalized)
    }
}

/// Refuses what names no local database file: an empty string,
/// `:memory:`, and anything that is not an existing regular file, such as
/// `md:`, `s3://` or a directory.
fn checked_path(dsn: &str) -> Result<&Path> {
    if dsn.trim().is_empty() || dsn.starts_with(':') {
        bail!("a duckdb source must name a database file, not an empty or in-memory database");
    }
    let path = Path::new(dsn);
    if !path.is_file() {
        bail!("the duckdb database file does not exist or is not a file");
    }
    Ok(path)
}

/// Opens a database file so that no statement can write to it, read any
/// other file, reach the network or load an extension, and no statement
/// can change those settings.
fn open_read_only(dsn: &str) -> Result<Connection> {
    checked_path(dsn)?;
    let config = Config::default()
        .access_mode(AccessMode::ReadOnly)
        .and_then(|c| c.enable_external_access(false))
        .and_then(|c| c.with("autoload_known_extensions", "false"))
        .and_then(|c| c.with("autoinstall_known_extensions", "false"))
        // Last: once locked, no setting changes, by SET or otherwise.
        .and_then(|c| c.with("lock_configuration", "true"))
        .context("cannot configure duckdb")?;
    Connection::open_with_flags(dsn, config).map_err(|e| {
        anyhow!(
            "cannot open the duckdb database read-only: {}",
            reason(&e.to_string(), dsn)
        )
    })
}

/// DuckDB's message without the file's path. A lock error also names the
/// other process (its program, PID and user), so any message that looks
/// like one, worded as DuckDB 2.0 does or otherwise, is reduced to its
/// reason.
fn reason(message: &str, path: &str) -> String {
    let lower = message.to_ascii_lowercase();
    if [
        "could not set lock",
        "conflicting lock",
        "(pid ",
        " pid ",
        " by user ",
    ]
    .iter()
    .any(|marker| lower.contains(marker))
    {
        return "another process has the file open for writing".into();
    }
    if path.is_empty() {
        return message.to_string();
    }
    message.replace(path, "<file>")
}

fn without_path(e: anyhow::Error, path: &str) -> anyhow::Error {
    anyhow!("{}", reason(&format!("{e:#}"), path))
}

/// The file's own database: neither `system` nor `temp`.
const OWN: &str = "database_name = current_database()";

fn introspect(conn: &Connection) -> Result<Snapshot> {
    // (schema, name) -> table, so tables and views come out in one order.
    let mut tables: BTreeMap<(String, String), Table> = BTreeMap::new();

    let mut stmt = conn.prepare(&format!(
        "SELECT schema_name, table_name, comment, estimated_size FROM duckdb_tables()
         WHERE {OWN} AND NOT internal AND NOT temporary"
    ))?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let (schema, name): (String, String) = (row.get(0)?, row.get(1)?);
        let table = Table {
            schema: schema.clone(),
            name: name.clone(),
            kind: TableKind::Table,
            columns: Vec::new(),
            primary_key: Vec::new(),
            row_estimate: row.get(3)?,
            properties: comment_property(row.get(2)?),
        };
        tables.insert((schema, name), table);
    }

    let mut stmt = conn.prepare(&format!(
        "SELECT schema_name, view_name, comment FROM duckdb_views()
         WHERE {OWN} AND NOT internal AND NOT temporary"
    ))?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let (schema, name): (String, String) = (row.get(0)?, row.get(1)?);
        let view = Table {
            schema: schema.clone(),
            name: name.clone(),
            kind: TableKind::View,
            columns: Vec::new(),
            primary_key: Vec::new(),
            row_estimate: None,
            properties: comment_property(row.get(2)?),
        };
        tables.insert((schema, name), view);
    }

    // duckdb_columns() gives a generated column's expression as its
    // default; information_schema says whether it is generated.
    let mut stmt = conn.prepare(&format!(
        "SELECT c.schema_name, c.table_name, c.column_name, c.column_index, c.data_type,
                c.is_nullable, c.column_default, c.comment,
                coalesce(i.is_generated = 'ALWAYS', false)
         FROM duckdb_columns() c
         LEFT JOIN information_schema.columns i
           ON i.table_catalog = c.database_name AND i.table_schema = c.schema_name
          AND i.table_name = c.table_name AND i.column_name = c.column_name
         WHERE c.{OWN} AND NOT c.internal
         ORDER BY c.schema_name, c.table_name, c.column_index"
    ))?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let key: (String, String) = (row.get(0)?, row.get(1)?);
        let Some(table) = tables.get_mut(&key) else {
            continue;
        };
        let default: Option<String> = row.get(6)?;
        let generated: bool = row.get(8)?;
        table.columns.push(Column {
            name: row.get(2)?,
            data_type: row.get(4)?,
            nullable: row.get(5)?,
            default: if generated {
                default.map(|e| format!("GENERATED ALWAYS AS ({e}) VIRTUAL"))
            } else {
                default
            },
            ordinal: row.get(3)?,
            properties: comment_property(row.get(7)?),
        });
    }

    let mut snapshot = Snapshot::default();
    let mut stmt = conn.prepare(&format!(
        "SELECT schema_name, table_name, constraint_type, constraint_name,
                constraint_column_names, referenced_table, referenced_column_names
         FROM duckdb_constraints()
         WHERE {OWN} AND constraint_type IN ('PRIMARY KEY', 'FOREIGN KEY')
         ORDER BY schema_name, table_name, constraint_index"
    ))?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let (schema, name): (String, String) = (row.get(0)?, row.get(1)?);
        let kind: String = row.get(2)?;
        let columns = names(row.get(4)?);
        if kind == "PRIMARY KEY" {
            if let Some(table) = tables.get_mut(&(schema, name)) {
                table.primary_key = columns;
            }
            continue;
        }
        let parent: Option<String> = row.get(5)?;
        let to_columns = names(row.get(6)?);
        let Some(parent) = parent.filter(|_| !columns.is_empty()) else {
            tracing::warn!("skipping a foreign key of {schema}.{name}: it names no parent");
            continue;
        };
        if to_columns.len() != columns.len() {
            tracing::warn!("skipping a foreign key of {schema}.{name}: its columns do not pair");
            continue;
        }
        // DuckDB keeps both ends of a foreign key in one schema.
        snapshot.foreign_keys.push(ForeignKey {
            name: row.get(3)?,
            from_schema: schema.clone(),
            from_table: name,
            from_columns: columns,
            to_schema: schema,
            to_table: parent,
            to_columns,
        });
    }

    snapshot.tables = tables.into_values().collect();
    Ok(snapshot)
}

/// The text items of a DuckDB `VARCHAR[]`.
fn names(value: Value) -> Vec<String> {
    match value {
        Value::List(items) => items
            .into_iter()
            .filter_map(|v| match v {
                Value::Text(s) => Some(s),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

fn comment_property(comment: Option<String>) -> Properties {
    let mut properties = Properties::new();
    if let Some(comment) = comment.filter(|c| !c.trim().is_empty()) {
        properties.insert("comment".into(), comment.into());
    }
    properties
}

#[cfg(test)]
mod tests;
