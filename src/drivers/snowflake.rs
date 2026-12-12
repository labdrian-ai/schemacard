//! The `snowflake` driver: the databases of one Snowflake account, read
//! through the SQL API v2.
//!
//! A sync lists the databases (or takes the URL's `databases`), then per
//! database reads `INFORMATION_SCHEMA.TABLES` and `COLUMNS`, `SHOW PRIMARY
//! KEYS` and `SHOW IMPORTED KEYS`. A schema is named `DATABASE.SCHEMA`.
//! Every statement passes the client's read-only guard.

use std::collections::{BTreeMap, HashSet};

use anyhow::{Result, bail};
use serde_json::json;

use super::{BoxFuture, Driver};
use crate::model::{Column, ForeignKey, Properties, Snapshot, Table, TableKind};
use crate::snowflake::client::{Rows, TooManyRows, quote};
use crate::snowflake::{SnowflakeClient, SnowflakeConfig, config};

/// The most tables catalogued from one source.
pub const MAX_TABLES: usize = 5_000;
/// The most column rows read from one source.
pub const MAX_COLUMNS: usize = 1_000_000;
/// The most databases listed in one account.
const MAX_DATABASES: usize = 10_000;
/// The most key rows read per database.
const MAX_KEY_ROWS: usize = 1_000_000;

pub struct SnowflakeDriver;

impl Driver for SnowflakeDriver {
    fn name(&self) -> &'static str {
        "snowflake"
    }

    fn introspect<'a>(&'a self, dsn: &'a str) -> BoxFuture<'a, Result<Snapshot>> {
        Box::pin(async move {
            let client = SnowflakeClient::new(SnowflakeConfig::parse(dsn)?)?;
            snapshot(&client, MAX_TABLES).await
        })
    }

    /// Checks the URL and seals a `private_key_file` into it.
    fn normalize_dsn(&self, dsn: &str) -> Result<String> {
        config::normalize(dsn)
    }
}

/// A row's value in a named column, `None` when the column is absent or
/// the value is SQL `NULL`.
fn cell<'r>(rows: &Rows, row: &'r [Option<String>], name: &str) -> Option<&'r str> {
    rows.index(name)
        .and_then(|i| row.get(i))
        .and_then(|v| v.as_deref())
}

fn has_all(rows: &Rows, names: &[&str]) -> bool {
    names.iter().all(|n| rows.index(n).is_some())
}

/// Reads every database and returns its tables, views and keys.
pub async fn snapshot(client: &SnowflakeClient, max_tables: usize) -> Result<Snapshot> {
    let databases = if client.config().databases.is_empty() {
        let rows = client
            .query("SHOW DATABASES", "the list of databases", MAX_DATABASES)
            .await?;
        if rows.index("name").is_none() {
            bail!("Snowflake's list of databases has no column name");
        }
        rows.data
            .iter()
            .filter_map(|r| cell(&rows, r, "name"))
            // The shared database of Snowflake's own views.
            .filter(|n| *n != "SNOWFLAKE")
            .map(String::from)
            .collect()
    } else {
        client.config().databases.clone()
    };
    let catalogued: HashSet<&str> = databases.iter().map(String::as_str).collect();

    let mut tables: BTreeMap<(String, String), Table> = BTreeMap::new();
    let mut foreign_keys = Vec::new();
    let mut columns_read = 0usize;
    for db in &databases {
        let q = quote(db);
        let what = format!("the tables of database {db}");
        let rows = client
            .query(
                &format!(
                    "SELECT TABLE_SCHEMA, TABLE_NAME, TABLE_TYPE, ROW_COUNT, BYTES, CLUSTERING_KEY, IS_TRANSIENT, COMMENT \
                     FROM {q}.INFORMATION_SCHEMA.TABLES WHERE TABLE_SCHEMA <> 'INFORMATION_SCHEMA' \
                     ORDER BY TABLE_SCHEMA, TABLE_NAME"
                ),
                &what,
                max_tables + 1,
            )
            .await
            .map_err(|e| too_many(e, &format!("{max_tables} tables")))?;
        for row in &rows.data {
            let (Some(schema), Some(name)) = (
                cell(&rows, row, "table_schema"),
                cell(&rows, row, "table_name"),
            ) else {
                bail!("Snowflake listed a table of database {db} without its schema or name");
            };
            if tables.len() == max_tables {
                return Err(too_many_error(&format!("{max_tables} tables")));
            }
            let schema = format!("{db}.{schema}");
            if tables.contains_key(&(schema.clone(), name.to_string())) {
                bail!(
                    "two tables are both named {schema}.{name} (a database or schema name holds a '.'); leave one database out with databases=A,B"
                );
            }
            let table_type = cell(&rows, row, "table_type").unwrap_or("BASE TABLE");
            let kind = match table_type {
                "VIEW" | "MATERIALIZED VIEW" => TableKind::View,
                _ => TableKind::Table,
            };
            let mut properties = Properties::new();
            properties.insert("table_type".into(), json!(table_type));
            if let Some(c) = cell(&rows, row, "comment").filter(|c| !c.is_empty()) {
                properties.insert("comment".into(), json!(c));
            }
            if let Some(b) = cell(&rows, row, "bytes").and_then(|b| b.parse::<i64>().ok()) {
                properties.insert("bytes".into(), json!(b));
            }
            if let Some(k) = cell(&rows, row, "clustering_key").filter(|k| !k.is_empty()) {
                properties.insert("clustering_key".into(), json!(k));
            }
            if cell(&rows, row, "is_transient") == Some("YES") {
                properties.insert("is_transient".into(), json!(true));
            }
            tables.insert(
                (schema.clone(), name.to_string()),
                Table {
                    schema,
                    name: name.to_string(),
                    kind,
                    columns: Vec::new(),
                    primary_key: Vec::new(),
                    // A materialized view stores its rows; a view has none.
                    row_estimate: match table_type {
                        "VIEW" => None,
                        _ => cell(&rows, row, "row_count").and_then(|n| n.parse().ok()),
                    },
                    properties,
                },
            );
        }

        let what = format!("the columns of database {db}");
        let rows = client
            .query(
                &format!(
                    "SELECT TABLE_SCHEMA, TABLE_NAME, COLUMN_NAME, ORDINAL_POSITION, COLUMN_DEFAULT, IS_NULLABLE, \
                     DATA_TYPE, CHARACTER_MAXIMUM_LENGTH, NUMERIC_PRECISION, NUMERIC_SCALE, IS_IDENTITY, COMMENT \
                     FROM {q}.INFORMATION_SCHEMA.COLUMNS WHERE TABLE_SCHEMA <> 'INFORMATION_SCHEMA' \
                     ORDER BY TABLE_SCHEMA, TABLE_NAME, ORDINAL_POSITION"
                ),
                &what,
                MAX_COLUMNS - columns_read,
            )
            .await
            .map_err(|e| too_many(e, &format!("{MAX_COLUMNS} columns")))?;
        columns_read += rows.data.len();
        for row in &rows.data {
            let (Some(schema), Some(table), Some(name), Some(data_type)) = (
                cell(&rows, row, "table_schema"),
                cell(&rows, row, "table_name"),
                cell(&rows, row, "column_name"),
                cell(&rows, row, "data_type"),
            ) else {
                bail!("Snowflake listed a column of database {db} without its table, name or type");
            };
            let Some(t) = tables.get_mut(&(format!("{db}.{schema}"), table.to_string())) else {
                continue;
            };
            let mut properties = Properties::new();
            if let Some(c) = cell(&rows, row, "comment").filter(|c| !c.is_empty()) {
                properties.insert("comment".into(), json!(c));
            }
            if cell(&rows, row, "is_identity") == Some("YES") {
                properties.insert("identity".into(), json!(true));
            }
            let ordinal = cell(&rows, row, "ordinal_position")
                .and_then(|n| n.parse().ok())
                .unwrap_or(t.columns.len() as i64 + 1);
            t.columns.push(Column {
                name: name.to_string(),
                data_type: sql_type(
                    data_type,
                    cell(&rows, row, "character_maximum_length"),
                    cell(&rows, row, "numeric_precision"),
                    cell(&rows, row, "numeric_scale"),
                ),
                nullable: cell(&rows, row, "is_nullable") != Some("NO"),
                default: cell(&rows, row, "column_default")
                    .filter(|d| !d.is_empty())
                    .map(String::from),
                ordinal,
                properties,
            });
        }

        let what = format!("the primary keys of database {db}");
        let rows = client
            .query(
                &format!("SHOW PRIMARY KEYS IN DATABASE {q}"),
                &what,
                MAX_KEY_ROWS,
            )
            .await?;
        if has_all(
            &rows,
            &["schema_name", "table_name", "column_name", "key_sequence"],
        ) {
            let mut keys: BTreeMap<(String, String), Vec<(i64, String)>> = BTreeMap::new();
            let mut broken: HashSet<(String, String)> = HashSet::new();
            for row in &rows.data {
                let (Some(s), Some(t)) = (
                    cell(&rows, row, "schema_name"),
                    cell(&rows, row, "table_name"),
                ) else {
                    tracing::warn!("{db}: a primary key row names no table; left out");
                    continue;
                };
                let key = (format!("{db}.{s}"), t.to_string());
                match (
                    cell(&rows, row, "column_name"),
                    cell(&rows, row, "key_sequence").and_then(|n| n.parse::<i64>().ok()),
                ) {
                    (Some(c), Some(n)) => keys.entry(key).or_default().push((n, c.to_string())),
                    _ => {
                        tracing::warn!(
                            "{}.{}: a primary key row lacks its column or position; the key is left out",
                            key.0,
                            key.1
                        );
                        broken.insert(key);
                    }
                }
            }
            for (key, mut cols) in keys {
                if broken.contains(&key) {
                    continue;
                }
                if let Some(t) = tables.get_mut(&key) {
                    cols.sort();
                    t.primary_key = cols.into_iter().map(|(_, c)| c).collect();
                }
            }
        } else {
            tracing::warn!("{db}: SHOW PRIMARY KEYS has unexpected columns; primary keys left out");
        }

        let what = format!("the foreign keys of database {db}");
        let rows = client
            .query(
                &format!("SHOW IMPORTED KEYS IN DATABASE {q}"),
                &what,
                MAX_KEY_ROWS,
            )
            .await?;
        foreign_keys.extend(foreign_keys_of(db, &rows, &catalogued));
    }

    for t in tables.values_mut() {
        t.columns.sort_by_key(|c| c.ordinal);
    }
    // Only keys between tables this sync catalogued.
    foreign_keys.retain(|fk| {
        let known = tables.contains_key(&(fk.from_schema.clone(), fk.from_table.clone()))
            && tables.contains_key(&(fk.to_schema.clone(), fk.to_table.clone()));
        if !known {
            tracing::warn!(
                "{}.{}: foreign key {} refers to a table not catalogued; left out",
                fk.from_schema,
                fk.from_table,
                fk.name
            );
        }
        known
    });
    foreign_keys.sort_by(|a: &ForeignKey, b| {
        (&a.from_schema, &a.from_table, &a.name).cmp(&(&b.from_schema, &b.from_table, &b.name))
    });
    Ok(Snapshot {
        tables: tables.into_values().collect(),
        foreign_keys,
    })
}

/// The foreign keys of `SHOW IMPORTED KEYS`, read by column name; keys
/// into a database the source does not read are left out.
fn foreign_keys_of(db: &str, rows: &Rows, catalogued: &HashSet<&str>) -> Vec<ForeignKey> {
    const NEEDED: &[&str] = &[
        "fk_database_name",
        "fk_schema_name",
        "fk_table_name",
        "fk_column_name",
        "pk_database_name",
        "pk_schema_name",
        "pk_table_name",
        "pk_column_name",
        "key_sequence",
    ];
    if !has_all(rows, NEEDED) {
        tracing::warn!("{db}: SHOW IMPORTED KEYS has unexpected columns; foreign keys left out");
        return Vec::new();
    }
    // Key: the referencing table and the constraint; value: the referenced
    // table and the column pairs in key order.
    type Group = ((String, String), Vec<(i64, String, String)>);
    let mut groups: BTreeMap<(String, String, String), Group> = BTreeMap::new();
    let mut broken: HashSet<(String, String, String)> = HashSet::new();
    for row in &rows.data {
        let get = |n: &str| cell(rows, row, n);
        let (
            Some(fk_db),
            Some(fk_schema),
            Some(fk_table),
            Some(fk_col),
            Some(pk_db),
            Some(pk_schema),
            Some(pk_table),
            Some(pk_col),
            Some(seq),
        ) = (
            get("fk_database_name"),
            get("fk_schema_name"),
            get("fk_table_name"),
            get("fk_column_name"),
            get("pk_database_name"),
            get("pk_schema_name"),
            get("pk_table_name"),
            get("pk_column_name"),
            get("key_sequence").and_then(|n| n.parse::<i64>().ok()),
        )
        else {
            // Without the whole row its constraint cannot be told apart; a
            // named one is dropped whole below.
            tracing::warn!("{db}: a foreign key row lacks a value; its key is left out");
            if let (Some(s), Some(t), Some(n)) = (
                get("fk_schema_name"),
                get("fk_table_name"),
                get("fk_name").filter(|n| !n.is_empty()),
            ) {
                let fk_db = get("fk_database_name").unwrap_or(db);
                broken.insert((format!("{fk_db}.{s}"), t.to_string(), n.to_string()));
            }
            continue;
        };
        if !catalogued.contains(pk_db) || !catalogued.contains(fk_db) {
            tracing::warn!(
                "{fk_db}.{fk_schema}.{fk_table}: a foreign key refers to database {pk_db}, which this source does not read; left out"
            );
            continue;
        }
        // Rows are grouped by constraint name; an unnamed key cannot be
        // told from another one of the same table.
        let Some(name) = get("fk_name").filter(|n| !n.is_empty()) else {
            tracing::warn!("{fk_db}.{fk_schema}.{fk_table}: a foreign key has no name; left out");
            continue;
        };
        let entry = groups
            .entry((
                format!("{fk_db}.{fk_schema}"),
                fk_table.to_string(),
                name.to_string(),
            ))
            .or_insert_with(|| {
                (
                    (format!("{pk_db}.{pk_schema}"), pk_table.to_string()),
                    Vec::new(),
                )
            });
        entry.1.push((seq, fk_col.to_string(), pk_col.to_string()));
    }
    let mut out = Vec::new();
    for (key, ((to_schema, to_table), mut pairs)) in groups {
        if broken.contains(&key) {
            continue;
        }
        let (from_schema, from_table, name) = key;
        pairs.sort();
        out.push(ForeignKey {
            name,
            from_schema,
            from_table,
            from_columns: pairs.iter().map(|p| p.1.clone()).collect(),
            to_schema,
            to_table,
            to_columns: pairs.into_iter().map(|p| p.2).collect(),
        });
    }
    out
}

/// The error for more tables or columns than a source catalogues.
fn too_many_error(what: &str) -> anyhow::Error {
    anyhow::anyhow!(
        "the account holds more than the {what} catalogued per source; list fewer databases with databases=A,B"
    )
}

/// Turns the client's row bound into [`too_many_error`]; other errors pass.
fn too_many(e: anyhow::Error, what: &str) -> anyhow::Error {
    if e.downcast_ref::<TooManyRows>().is_some() {
        too_many_error(what)
    } else {
        e
    }
}

/// A column's type: `DATA_TYPE` with its length, precision and scale.
pub fn sql_type(
    data_type: &str,
    length: Option<&str>,
    precision: Option<&str>,
    scale: Option<&str>,
) -> String {
    let base = match data_type {
        "TEXT" => "VARCHAR",
        other => other,
    };
    match (base, length, precision, scale) {
        ("VARCHAR" | "BINARY", Some(n), _, _) => format!("{base}({n})"),
        ("NUMBER", _, Some(p), Some(s)) => format!("NUMBER({p},{s})"),
        ("NUMBER", _, Some(p), None) => format!("NUMBER({p})"),
        _ => base.to_string(),
    }
}

#[cfg(test)]
mod tests;
