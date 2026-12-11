//! SQLite driver. Opens the file read-only and reads `sqlite_schema` plus pragmas.

use std::path::Path;

use anyhow::{Context, Result, bail};
use rusqlite::{Connection, OpenFlags, OptionalExtension};

use super::{BoxFuture, Driver};
use crate::model::{Column, ForeignKey, Snapshot, Table, TableKind};

pub struct SqliteDriver;

/// SQLite has one schema per attached database; the main one is `main`.
const SCHEMA: &str = "main";

impl Driver for SqliteDriver {
    fn name(&self) -> &'static str {
        "sqlite"
    }

    fn introspect<'a>(&'a self, dsn: &'a str) -> BoxFuture<'a, Result<Snapshot>> {
        let dsn = dsn.to_string();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || {
                let conn = open_read_only(&dsn)?;
                introspect(&conn)
            })
            .await
            .context("sqlite introspection task failed")?
        })
    }

    fn normalize_dsn(&self, dsn: &str) -> Result<String> {
        if dsn.starts_with("file:") {
            return Ok(dsn.to_string());
        }
        let path = Path::new(dsn);
        if !path.is_file() {
            bail!("sqlite database file {dsn} does not exist");
        }
        Ok(path.canonicalize()?.to_string_lossy().into_owned())
    }
}

/// Opens a database file so that no statement can write to it.
///
/// `dsn` is a path or a `file:` URI; a URI gets `mode=ro` added when it
/// does not set a mode. `query_only` is turned on as a second guard.
pub fn open_read_only(dsn: &str) -> Result<Connection> {
    let mut flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let target = if dsn.starts_with("file:") {
        flags |= OpenFlags::SQLITE_OPEN_URI;
        if dsn.contains("mode=") {
            if !dsn.contains("mode=ro") {
                bail!("sqlite URI must not set a mode other than ro");
            }
            dsn.to_string()
        } else if dsn.contains('?') {
            format!("{dsn}&mode=ro")
        } else {
            format!("{dsn}?mode=ro")
        }
    } else {
        dsn.to_string()
    };
    let conn = Connection::open_with_flags(&target, flags)
        .context("cannot open the sqlite database read-only")?;
    conn.pragma_update(None, "query_only", true)?;
    Ok(conn)
}

/// Reads tables, views, columns, keys and estimates from an open connection.
pub fn introspect(conn: &Connection) -> Result<Snapshot> {
    let mut stmt = conn.prepare(
        "SELECT name, type FROM sqlite_schema
         WHERE type IN ('table', 'view') AND name NOT LIKE 'sqlite_%'
         ORDER BY name",
    )?;
    let objects: Vec<(String, String)> = stmt
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;

    let has_stat1: bool = conn
        .query_row(
            "SELECT 1 FROM sqlite_schema WHERE name = 'sqlite_stat1'",
            [],
            |_| Ok(()),
        )
        .optional()?
        .is_some();

    let mut snapshot = Snapshot::default();
    for (name, kind) in objects {
        let kind = if kind == "view" {
            TableKind::View
        } else {
            TableKind::Table
        };
        let (columns, primary_key) = read_columns(conn, &name)?;
        let row_estimate = if has_stat1 && kind == TableKind::Table {
            stat1_estimate(conn, &name)?
        } else {
            None
        };
        if kind == TableKind::Table {
            snapshot
                .foreign_keys
                .extend(read_foreign_keys(conn, &name)?);
        }
        snapshot.tables.push(Table {
            schema: SCHEMA.to_string(),
            name,
            kind,
            columns,
            primary_key,
            row_estimate,
        });
    }
    Ok(snapshot)
}

fn read_columns(conn: &Connection, table: &str) -> Result<(Vec<Column>, Vec<String>)> {
    let mut stmt = conn.prepare(
        "SELECT cid, name, type, \"notnull\", dflt_value, pk FROM pragma_table_info(?1) ORDER BY cid",
    )?;
    let mut columns = Vec::new();
    let mut pk: Vec<(i64, String)> = Vec::new();
    let rows = stmt.query_map([table], |row| {
        Ok((
            row.get::<_, i64>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, bool>(3)?,
            row.get::<_, Option<String>>(4)?,
            row.get::<_, i64>(5)?,
        ))
    })?;
    for row in rows {
        let (cid, name, data_type, not_null, default, pk_pos) = row?;
        if pk_pos > 0 {
            pk.push((pk_pos, name.clone()));
        }
        columns.push(Column {
            name,
            data_type,
            nullable: !not_null && pk_pos == 0,
            default,
            ordinal: cid + 1,
        });
    }
    pk.sort();
    Ok((columns, pk.into_iter().map(|(_, n)| n).collect()))
}

fn read_foreign_keys(conn: &Connection, table: &str) -> Result<Vec<ForeignKey>> {
    let mut stmt = conn.prepare(
        "SELECT id, seq, \"table\", \"from\", \"to\" FROM pragma_foreign_key_list(?1) ORDER BY id, seq",
    )?;
    let rows: Vec<(i64, String, String, Option<String>)> = stmt
        .query_map([table], |row| {
            Ok((row.get(0)?, row.get(2)?, row.get(3)?, row.get(4)?))
        })?
        .collect::<rusqlite::Result<_>>()?;

    let mut keys: Vec<(i64, ForeignKey)> = Vec::new();
    for (id, to_table, from, to) in rows {
        // A NULL target column means the parent's primary key.
        let to = match to {
            Some(column) => column,
            None => primary_key_column(conn, &to_table, keys_len(&keys, id))?,
        };
        match keys.iter_mut().find(|(key_id, _)| *key_id == id) {
            Some((_, fk)) => {
                fk.from_columns.push(from);
                fk.to_columns.push(to);
            }
            None => keys.push((
                id,
                ForeignKey {
                    name: format!("fk_{table}_{id}"),
                    from_schema: SCHEMA.to_string(),
                    from_table: table.to_string(),
                    from_columns: vec![from],
                    to_schema: SCHEMA.to_string(),
                    to_table,
                    to_columns: vec![to],
                },
            )),
        }
    }
    Ok(keys.into_iter().map(|(_, fk)| fk).collect())
}

fn keys_len(keys: &[(i64, ForeignKey)], id: i64) -> usize {
    keys.iter()
        .find(|(key_id, _)| *key_id == id)
        .map_or(0, |(_, fk)| fk.from_columns.len())
}

fn primary_key_column(conn: &Connection, table: &str, position: usize) -> Result<String> {
    let (_, pk) = read_columns(conn, table)?;
    pk.get(position)
        .cloned()
        .with_context(|| format!("foreign key to {table} has no matching primary key column"))
}

fn stat1_estimate(conn: &Connection, table: &str) -> Result<Option<i64>> {
    let stat: Option<String> = conn
        .query_row(
            "SELECT stat FROM sqlite_stat1 WHERE tbl = ?1 LIMIT 1",
            [table],
            |row| row.get(0),
        )
        .optional()?;
    Ok(stat.and_then(|s| s.split_whitespace().next()?.parse().ok()))
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(crate) fn fixture(path: &Path) {
        let conn = Connection::open(path).unwrap();
        conn.execute_batch(
            "CREATE TABLE customers (
                 id INTEGER PRIMARY KEY,
                 email TEXT NOT NULL,
                 created_at TEXT DEFAULT CURRENT_TIMESTAMP
             );
             CREATE TABLE orders (
                 id INTEGER PRIMARY KEY,
                 customer_id INTEGER NOT NULL REFERENCES customers(id),
                 total_cents INTEGER NOT NULL DEFAULT 0
             );
             CREATE TABLE order_items (
                 order_id INTEGER NOT NULL REFERENCES orders,
                 line_no INTEGER NOT NULL,
                 sku TEXT,
                 PRIMARY KEY (order_id, line_no)
             );
             CREATE VIEW big_orders AS SELECT * FROM orders WHERE total_cents > 10000;
             INSERT INTO customers (email) VALUES ('ada@example.com'), ('bob@example.com');
             ANALYZE;",
        )
        .unwrap();
    }

    #[test]
    fn introspects_tables_views_keys_and_estimates() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("shop.db");
        fixture(&path);

        let conn = open_read_only(path.to_str().unwrap()).unwrap();
        let snap = introspect(&conn).unwrap();

        let names: Vec<_> = snap.tables.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, ["big_orders", "customers", "order_items", "orders"]);

        let customers = &snap.tables[1];
        assert_eq!(customers.kind, TableKind::Table);
        assert_eq!(customers.schema, "main");
        assert_eq!(customers.primary_key, ["id"]);
        assert_eq!(customers.row_estimate, Some(2));
        let email = &customers.columns[1];
        assert_eq!(
            (
                email.name.as_str(),
                email.data_type.as_str(),
                email.nullable
            ),
            ("email", "TEXT", false)
        );
        assert_eq!(
            customers.columns[2].default.as_deref(),
            Some("CURRENT_TIMESTAMP")
        );

        assert_eq!(snap.tables[2].primary_key, ["order_id", "line_no"]);
        assert_eq!(snap.tables[0].kind, TableKind::View);

        assert_eq!(snap.foreign_keys.len(), 2);
        let items_fk = snap
            .foreign_keys
            .iter()
            .find(|fk| fk.from_table == "order_items")
            .unwrap();
        assert_eq!(items_fk.to_table, "orders");
        assert_eq!(
            items_fk.to_columns,
            ["id"],
            "implicit target resolves to the PK"
        );
    }

    #[test]
    fn connection_refuses_writes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("shop.db");
        fixture(&path);
        let conn = open_read_only(path.to_str().unwrap()).unwrap();
        assert!(conn.execute("DELETE FROM customers", []).is_err());

        let uri = format!("file:{}", path.display());
        let conn = open_read_only(&uri).unwrap();
        assert!(conn.execute("DELETE FROM customers", []).is_err());
        assert!(open_read_only(&format!("{uri}?mode=rw")).is_err());
    }

    #[test]
    fn missing_file_is_an_error_not_a_new_database() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("absent.db");
        assert!(open_read_only(path.to_str().unwrap()).is_err());
        assert!(!path.exists());
        assert!(SqliteDriver.normalize_dsn(path.to_str().unwrap()).is_err());
    }
}
