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

    /// A plain path becomes absolute; a `file:` URI must name an absolute
    /// path. Either way the database is opened read-only and its schema read
    /// now, so a typo or a file that is not a database is caught when the
    /// source is added. Errors never quote the input, which may be another
    /// driver's connection string given by mistake.
    fn normalize_dsn(&self, dsn: &str) -> Result<String> {
        let normalized = match parse(dsn)? {
            Target::Uri { path, .. } => {
                if !path.starts_with('/') {
                    bail!(
                        "a sqlite file: URI must name an absolute path, such as file:/data/shop.db"
                    );
                }
                dsn.to_string()
            }
            Target::Path(path) => {
                let path = Path::new(path);
                if !path.is_file() {
                    bail!("the sqlite database file does not exist or is not a file");
                }
                path.canonicalize()?.to_string_lossy().into_owned()
            }
        };
        // Opening is lazy; reading the schema is what checks the header.
        open_read_only(&normalized)?
            .query_row("SELECT count(*) FROM sqlite_schema", [], |_| Ok(()))
            .context("the file is not a readable sqlite database")?;
        Ok(normalized)
    }
}

/// What a sqlite connection string names.
enum Target<'a> {
    /// A plain file path.
    Path(&'a str),
    /// A `file:` URI: its path and its query parameters.
    Uri {
        path: &'a str,
        params: Vec<(&'a str, &'a str)>,
    },
}

/// Splits a connection string and refuses the ones that name no file: an
/// empty string, `:memory:`, or a URI with `mode=memory` or `vfs=memdb`.
/// Each would sync as an empty database instead of failing.
fn parse(dsn: &str) -> Result<Target<'_>> {
    let target = match dsn.strip_prefix("file:") {
        Some(rest) => {
            // SQLite decodes %XX escapes and drops a #fragment; rather than
            // mirror that, both are refused, so what is checked here is what
            // SQLite opens.
            if rest.contains('#') {
                bail!("a sqlite file: URI must not hold a # fragment");
            }
            let (path, query) = rest.split_once('?').unwrap_or((rest, ""));
            if query.contains('%') {
                bail!("a sqlite file: URI must not hold %-escapes in its parameters");
            }
            let path = match path.strip_prefix("//") {
                // file://localhost/x and file:///x both name /x.
                Some(authority_and_path) => {
                    let slash = authority_and_path
                        .find('/')
                        .unwrap_or(authority_and_path.len());
                    let authority = &authority_and_path[..slash];
                    if !authority.is_empty() && authority != "localhost" {
                        bail!("a sqlite file: URI must not name a remote host");
                    }
                    &authority_and_path[slash..]
                }
                None => path,
            };
            let params = query
                .split('&')
                .filter(|p| !p.is_empty())
                .map(|p| p.split_once('=').unwrap_or((p, "")))
                .collect();
            Target::Uri { path, params }
        }
        None => Target::Path(dsn),
    };
    let names_memory = match &target {
        Target::Path(path) => path.trim().is_empty() || *path == ":memory:",
        Target::Uri { path, params } => {
            if params.iter().any(|&(k, _)| k == "vfs") {
                bail!("a sqlite file: URI must not choose a vfs");
            }
            path.is_empty()
                || *path == ":memory:"
                || params.iter().any(|&(k, v)| k == "mode" && v == "memory")
        }
    };
    if names_memory {
        bail!("a sqlite source must name a database file, not an empty or in-memory database");
    }
    Ok(target)
}

/// Opens a database file so that no statement can write to it.
///
/// `dsn` is a path or a `file:` URI; a URI gets `mode=ro` added when it
/// does not set a mode, and any other mode is refused. `query_only` is
/// turned on as a second guard.
fn open_read_only(dsn: &str) -> Result<Connection> {
    let mut flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let target = match parse(dsn)? {
        Target::Path(path) => path.to_string(),
        Target::Uri { params, .. } => {
            flags |= OpenFlags::SQLITE_OPEN_URI;
            match params.iter().find(|(k, _)| *k == "mode") {
                Some((_, "ro")) => dsn.to_string(),
                Some(_) => bail!("a sqlite URI must not set a mode other than ro"),
                None if dsn.contains('?') => format!("{dsn}&mode=ro"),
                None => format!("{dsn}?mode=ro"),
            }
        }
    };
    let conn = Connection::open_with_flags(&target, flags)
        .context("cannot open the sqlite database read-only")?;
    conn.pragma_update(None, "query_only", true)?;
    Ok(conn)
}

/// Reads tables, views, columns, keys and estimates from an open connection.
/// A view that no longer compiles and a foreign key whose parent is missing
/// are skipped with a warning; they do not fail the whole sync.
fn introspect(conn: &Connection) -> Result<Snapshot> {
    // substr, not LIKE: '_' is a LIKE wildcard, and LIKE ignores case.
    let mut stmt = conn.prepare(
        "SELECT name, type FROM sqlite_schema
         WHERE type IN ('table', 'view') AND substr(name, 1, 7) <> 'sqlite_'
         ORDER BY name",
    )?;
    let objects: Vec<(String, String)> = stmt
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let names: Vec<String> = objects.iter().map(|(n, _)| n.clone()).collect();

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
        let (columns, primary_key) = match read_columns(conn, &name) {
            Ok(read) => read,
            Err(e) if kind == TableKind::View => {
                tracing::warn!("skipping view {name}: {e:#}");
                continue;
            }
            Err(e) => return Err(e),
        };
        let row_estimate = if has_stat1 && kind == TableKind::Table {
            stat1_estimate(conn, &name)?
        } else {
            None
        };
        if kind == TableKind::Table {
            snapshot
                .foreign_keys
                .extend(read_foreign_keys(conn, &name, &names)?);
        }
        snapshot.tables.push(Table {
            schema: SCHEMA.to_string(),
            name,
            kind,
            columns,
            primary_key,
            row_estimate,
            properties: Default::default(),
        });
    }
    Ok(snapshot)
}

/// Whether the table was declared WITHOUT ROWID.
fn without_rowid(conn: &Connection, table: &str) -> Result<bool> {
    Ok(conn
        .query_row(
            "SELECT wr FROM pragma_table_list WHERE schema = 'main' AND name = ?1",
            [table],
            |row| row.get(0),
        )
        .optional()?
        .unwrap_or(false))
}

fn read_columns(conn: &Connection, table: &str) -> Result<(Vec<Column>, Vec<String>)> {
    let mut stmt = conn.prepare(
        "SELECT cid, name, type, \"notnull\", dflt_value, pk FROM pragma_table_info(?1) ORDER BY cid",
    )?;
    let rows: Vec<(i64, String, String, bool, Option<String>, i64)> = stmt
        .query_map([table], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
                row.get(5)?,
            ))
        })?
        .collect::<rusqlite::Result<_>>()?;
    let pk_columns = rows.iter().filter(|r| r.5 > 0).count();
    // SQLite lets primary key columns hold NULL, except a rowid alias (a
    // lone INTEGER PRIMARY KEY) and the keys of a WITHOUT ROWID table.
    let keys_are_not_null = without_rowid(conn, table)?;
    let mut columns = Vec::new();
    let mut pk: Vec<(i64, String)> = Vec::new();
    for (cid, name, data_type, not_null, default, pk_pos) in rows {
        let rowid_alias =
            pk_pos > 0 && pk_columns == 1 && data_type.eq_ignore_ascii_case("INTEGER");
        if pk_pos > 0 {
            pk.push((pk_pos, name.clone()));
        }
        columns.push(Column {
            name,
            data_type,
            nullable: !not_null && !rowid_alias && !(pk_pos > 0 && keys_are_not_null),
            default,
            ordinal: cid + 1,
            properties: Default::default(),
        });
    }
    pk.sort();
    Ok((columns, pk.into_iter().map(|(_, n)| n).collect()))
}

/// The rows of one foreign key: its id, the parent table as written, and
/// each (child column, parent column) pair.
type KeyRows = (i64, String, Vec<(String, Option<String>)>);

/// Reads the foreign keys of `table`. The parent's name is written as the
/// parent declares it (SQLite matches it ignoring case); a key whose parent
/// or parent key is missing is skipped with a warning.
fn read_foreign_keys(conn: &Connection, table: &str, names: &[String]) -> Result<Vec<ForeignKey>> {
    let mut stmt = conn.prepare(
        "SELECT id, \"table\", \"from\", \"to\" FROM pragma_foreign_key_list(?1) ORDER BY id, seq",
    )?;
    let rows: Vec<(i64, String, String, Option<String>)> = stmt
        .query_map([table], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })?
        .collect::<rusqlite::Result<_>>()?;

    // Group the rows of each key, in order.
    let mut groups: Vec<KeyRows> = Vec::new();
    for (id, parent, from, to) in rows {
        match groups.last_mut() {
            Some((last, _, cols)) if *last == id => cols.push((from, to)),
            _ => groups.push((id, parent, vec![(from, to)])),
        }
    }

    let mut keys = Vec::new();
    for (id, parent, cols) in groups {
        let Some(parent) = names.iter().find(|n| n.eq_ignore_ascii_case(&parent)) else {
            tracing::warn!(
                "skipping a foreign key of {table}: its parent table {parent} does not exist"
            );
            continue;
        };
        let (parent_columns, parent_key) = match read_columns(conn, parent) {
            Ok(read) => read,
            Err(e) => {
                tracing::warn!("skipping a foreign key of {table}: cannot read {parent}: {e:#}");
                continue;
            }
        };
        let implicit = cols.iter().any(|(_, to)| to.is_none());
        let to_columns: Vec<String> = if implicit {
            // A NULL target column means the parent's primary key, which
            // must have exactly as many columns as the key.
            if parent_key.len() != cols.len() {
                tracing::warn!(
                    "skipping a foreign key of {table}: {parent} has no matching primary key"
                );
                continue;
            }
            parent_key
        } else {
            cols.iter().filter_map(|(_, to)| to.clone()).collect()
        };
        let missing = to_columns.iter().find(|to| {
            !parent_columns
                .iter()
                .any(|c| c.name.eq_ignore_ascii_case(to))
        });
        if let Some(missing) = missing {
            tracing::warn!("skipping a foreign key of {table}: {parent} has no column {missing}");
            continue;
        }
        keys.push(ForeignKey {
            name: format!("fk_{table}_{id}"),
            from_schema: SCHEMA.to_string(),
            from_table: table.to_string(),
            from_columns: cols.into_iter().map(|(from, _)| from).collect(),
            to_schema: SCHEMA.to_string(),
            to_table: parent.clone(),
            to_columns,
        });
    }
    Ok(keys)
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

    fn shop() -> (tempfile::TempDir, String) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("shop.db");
        fixture(&path);
        let path = path.to_str().unwrap().to_string();
        (dir, path)
    }

    #[test]
    fn introspects_tables_views_keys_and_estimates() {
        let (_dir, path) = shop();
        let snap = introspect(&open_read_only(&path).unwrap()).unwrap();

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
        let (_dir, path) = shop();
        let conn = open_read_only(&path).unwrap();
        assert!(conn.execute("DELETE FROM customers", []).is_err());

        let uri = format!("file:{path}");
        let conn = open_read_only(&uri).unwrap();
        assert!(conn.execute("DELETE FROM customers", []).is_err());
        assert!(open_read_only(&format!("{uri}?mode=rw")).is_err());
        assert!(open_read_only(&format!("{uri}?cache=shared&mode=rwc")).is_err());
        // A parameter whose name merely contains "mode" is not a mode.
        let conn = open_read_only(&format!("{uri}?xmode=rw")).unwrap();
        assert!(conn.execute("DELETE FROM customers", []).is_err());
    }

    #[test]
    fn missing_file_is_an_error_not_a_new_database() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("absent.db");
        assert!(open_read_only(path.to_str().unwrap()).is_err());
        assert!(!path.exists());
        assert!(SqliteDriver.normalize_dsn(path.to_str().unwrap()).is_err());
        let uri = format!("file:{}", path.display());
        assert!(SqliteDriver.normalize_dsn(&uri).is_err());
        assert!(!path.exists());
    }

    #[test]
    fn empty_and_in_memory_databases_are_refused() {
        for dsn in [
            "",
            "  ",
            ":memory:",
            "file::memory:",
            "file:",
            "file:shop?mode=memory",
            "file:/shop.db?vfs=memdb",
            "file:/shop.db?vfs=%6Demdb",
            "file:/shop.db?vfs=memdb#a",
            "file:/shop.db?mode=%6Demory",
        ] {
            assert!(SqliteDriver.normalize_dsn(dsn).is_err(), "{dsn:?}");
            assert!(open_read_only(dsn).is_err(), "{dsn:?}");
        }
    }

    #[test]
    fn a_file_that_is_not_a_database_is_refused_when_added() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("notes.txt");
        std::fs::write(&path, "not a database, just some text that is long enough").unwrap();
        let path = path.to_str().unwrap();
        assert!(SqliteDriver.normalize_dsn(path).is_err());
        assert!(SqliteDriver.normalize_dsn(&format!("file:{path}")).is_err());
        let dir_uri = format!("file:{}", dir.path().display());
        assert!(SqliteDriver.normalize_dsn(&dir_uri).is_err());
    }

    #[test]
    fn uris_are_checked_when_added() {
        let (_dir, path) = shop();
        let absolute = format!("file:{path}");
        assert_eq!(SqliteDriver.normalize_dsn(&absolute).unwrap(), absolute);
        assert!(
            SqliteDriver
                .normalize_dsn(&format!("file://{path}"))
                .is_ok()
        );
        assert!(SqliteDriver.normalize_dsn("file:shop.db").is_err());
        assert!(
            SqliteDriver
                .normalize_dsn(&format!("file://elsewhere{path}"))
                .is_err()
        );
    }

    #[test]
    fn errors_do_not_quote_the_connection_string() {
        let secret = "postgres://shop:hunter2-marker@db.example/shop";
        let err = SqliteDriver.normalize_dsn(secret).unwrap_err();
        assert!(!format!("{err:#}").contains("hunter2-marker"));
    }

    #[test]
    fn tables_named_like_internal_ones_are_kept() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("odd.db");
        Connection::open(&path)
            .unwrap()
            .execute_batch(
                "CREATE TABLE sqliteXusers (id INTEGER PRIMARY KEY); CREATE TABLE sqlite (id INT);",
            )
            .unwrap();
        let snap = introspect(&open_read_only(path.to_str().unwrap()).unwrap()).unwrap();
        let names: Vec<_> = snap.tables.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, ["sqlite", "sqliteXusers"]);
    }

    #[test]
    fn broken_views_and_dangling_keys_are_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("broken.db");
        Connection::open(&path)
            .unwrap()
            .execute_batch(
                "CREATE TABLE Customers (id INTEGER PRIMARY KEY);
                 CREATE TABLE lines (order_id INTEGER, no INTEGER, PRIMARY KEY (order_id, no));
                 CREATE TABLE orders (
                     id INTEGER PRIMARY KEY,
                     customer_id INTEGER REFERENCES customers(id),
                     coupon_id INTEGER REFERENCES coupons(id),
                     buyer_id INTEGER REFERENCES customers(nope),
                     line_id INTEGER REFERENCES lines,
                     stale_id INTEGER REFERENCES stale
                 );
                 CREATE TABLE gone (id INTEGER PRIMARY KEY);
                 CREATE VIEW stale AS SELECT id FROM gone;
                 DROP TABLE gone;",
            )
            .unwrap();
        let snap = introspect(&open_read_only(path.to_str().unwrap()).unwrap()).unwrap();
        let names: Vec<_> = snap.tables.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, ["Customers", "lines", "orders"]);
        // Only customer_id survives: a missing parent, a missing column, a
        // key of the wrong width and a broken view parent are all skipped.
        assert_eq!(snap.foreign_keys.len(), 1);
        assert_eq!(snap.foreign_keys[0].to_table, "Customers");
        assert_eq!(snap.foreign_keys[0].from_columns, ["customer_id"]);
    }

    #[test]
    fn only_rowid_aliases_and_without_rowid_keys_are_not_null() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("keys.db");
        Connection::open(&path)
            .unwrap()
            .execute_batch(
                "CREATE TABLE a (id INTEGER PRIMARY KEY);
                 CREATE TABLE b (code TEXT PRIMARY KEY);
                 CREATE TABLE c (code TEXT PRIMARY KEY) WITHOUT ROWID;",
            )
            .unwrap();
        let snap = introspect(&open_read_only(path.to_str().unwrap()).unwrap()).unwrap();
        let nullable: Vec<_> = snap.tables.iter().map(|t| t.columns[0].nullable).collect();
        assert_eq!(nullable, [false, true, false]);
    }
}
