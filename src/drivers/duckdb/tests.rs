use std::path::PathBuf;

use super::*;

/// An acme shop in two schemas, with every kind of object the driver reads
/// and some it leaves out (a sequence, a macro, an enum type).
fn shop() -> (tempfile::TempDir, String) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("shop.duckdb");
    let conn = Connection::open(&path).unwrap();
    conn.execute_batch(
        "CREATE SCHEMA sales;
         CREATE TYPE mood AS ENUM ('sad', 'ok');
         CREATE TABLE customers (
             id INTEGER PRIMARY KEY,
             email VARCHAR NOT NULL UNIQUE,
             created_at TIMESTAMP DEFAULT current_timestamp,
             feeling mood
         );
         CREATE TABLE products (
             sku VARCHAR, region VARCHAR,
             price DECIMAL(10,2) DEFAULT 0,
             tags VARCHAR[],
             PRIMARY KEY (sku, region)
         );
         CREATE TABLE orders (
             id BIGINT PRIMARY KEY,
             customer_id INTEGER REFERENCES customers(id),
             sku VARCHAR, region VARCHAR,
             total_cents INTEGER CHECK (total_cents >= 0),
             total_eur DOUBLE GENERATED ALWAYS AS (total_cents / 100.0) VIRTUAL,
             FOREIGN KEY (sku, region) REFERENCES products(sku, region)
         );
         CREATE TABLE sales.targets (month DATE PRIMARY KEY, amount HUGEINT);
         CREATE VIEW sales.big_orders AS SELECT id, total_cents FROM main.orders WHERE total_cents > 10000;
         CREATE SEQUENCE order_ids;
         CREATE MACRO twice(x) AS x * 2;
         COMMENT ON TABLE main.customers IS 'People who buy';
         COMMENT ON COLUMN main.customers.email IS 'Login email';
         COMMENT ON VIEW sales.big_orders IS 'Orders over 100 EUR';
         INSERT INTO customers (id, email) VALUES (1, 'ada@example.com'), (2, 'bob@example.com');
         INSERT INTO products VALUES ('p1', 'eu', 3.5, ['x']);
         INSERT INTO orders (id, customer_id, sku, region, total_cents) VALUES (1, 1, 'p1', 'eu', 350);
         CHECKPOINT;",
    )
    .unwrap();
    drop(conn);
    let path = path.to_str().unwrap().to_string();
    (dir, path)
}

fn table<'a>(snap: &'a Snapshot, schema: &str, name: &str) -> &'a Table {
    snap.tables
        .iter()
        .find(|t| t.schema == schema && t.name == name)
        .unwrap()
}

#[test]
fn introspects_schemas_tables_views_columns_keys_and_comments() {
    let (_dir, path) = shop();
    let snap = introspect(&open_read_only(&path).unwrap()).unwrap();

    let names: Vec<_> = snap
        .tables
        .iter()
        .map(|t| format!("{}.{}", t.schema, t.name))
        .collect();
    assert_eq!(
        names,
        [
            "main.customers",
            "main.orders",
            "main.products",
            "sales.big_orders",
            "sales.targets"
        ]
    );

    let customers = table(&snap, "main", "customers");
    assert_eq!(customers.kind, TableKind::Table);
    assert_eq!(customers.primary_key, ["id"]);
    assert_eq!(customers.row_estimate, Some(2));
    assert_eq!(customers.properties["comment"], "People who buy");
    let cols: Vec<_> = customers
        .columns
        .iter()
        .map(|c| (c.ordinal, c.name.as_str(), c.data_type.as_str(), c.nullable))
        .collect();
    assert_eq!(
        cols,
        [
            (1, "id", "INTEGER", false),
            (2, "email", "VARCHAR", false),
            (3, "created_at", "TIMESTAMP", true),
            (4, "feeling", "ENUM('sad', 'ok')", true),
        ]
    );
    assert_eq!(customers.columns[1].properties["comment"], "Login email");
    assert!(customers.columns[0].properties.is_empty());
    assert_eq!(
        customers.columns[2].default.as_deref(),
        Some("current_timestamp")
    );

    let orders = table(&snap, "main", "orders");
    let total_eur = &orders.columns[5];
    assert_eq!(total_eur.name, "total_eur");
    let generated = total_eur.default.as_deref().unwrap();
    assert!(
        generated.starts_with("GENERATED ALWAYS AS (") && generated.ends_with(") VIRTUAL"),
        "{generated}"
    );
    assert!(generated.contains("total_cents"), "{generated}");
    assert_eq!(orders.columns[4].default, None);

    let products = table(&snap, "main", "products");
    assert_eq!(products.primary_key, ["sku", "region"]);
    assert_eq!(products.columns[2].default.as_deref(), Some("0"));
    assert_eq!(products.columns[3].data_type, "VARCHAR[]");

    let view = table(&snap, "sales", "big_orders");
    assert_eq!(view.kind, TableKind::View);
    assert_eq!(view.row_estimate, None);
    assert_eq!(view.properties["comment"], "Orders over 100 EUR");
    assert_eq!(view.columns.len(), 2);
    assert!(view.primary_key.is_empty());

    let targets = table(&snap, "sales", "targets");
    assert_eq!(targets.primary_key, ["month"]);
    assert_eq!(targets.row_estimate, Some(0));

    let mut keys: Vec<_> = snap
        .foreign_keys
        .iter()
        .map(|k| {
            (
                k.from_schema.as_str(),
                k.from_table.as_str(),
                k.from_columns.join(","),
                k.to_schema.as_str(),
                k.to_table.as_str(),
                k.to_columns.join(","),
            )
        })
        .collect();
    keys.sort();
    assert_eq!(
        keys,
        [
            (
                "main",
                "orders",
                "customer_id".to_string(),
                "main",
                "customers",
                "id".to_string()
            ),
            (
                "main",
                "orders",
                "sku,region".to_string(),
                "main",
                "products",
                "sku,region".to_string()
            ),
        ]
    );
    assert!(snap.foreign_keys.iter().all(|k| !k.name.is_empty()));
}

#[test]
fn the_connection_refuses_writes_other_files_extensions_and_settings() {
    let (dir, path) = shop();
    let conn = open_read_only(&path).unwrap();
    let other = dir.path().join("other.csv");
    std::fs::write(&other, "a\n1\n").unwrap();
    let other = other.to_str().unwrap();
    for sql in [
        "INSERT INTO customers (id, email) VALUES (3, 'cy@example.com')".to_string(),
        "DELETE FROM customers".to_string(),
        "CREATE TABLE x (a INTEGER)".to_string(),
        "DROP TABLE orders".to_string(),
        "COMMENT ON TABLE customers IS 'changed'".to_string(),
        format!("ATTACH '{}' AS w", dir.path().join("w.duckdb").display()),
        "ATTACH ':memory:' AS m".to_string(),
        format!("SELECT * FROM read_csv('{other}')"),
        format!(
            "COPY customers TO '{}'",
            dir.path().join("out.csv").display()
        ),
        "SET enable_external_access = true".to_string(),
        "SET access_mode = 'READ_WRITE'".to_string(),
        "SET autoinstall_known_extensions = true".to_string(),
        "INSTALL httpfs".to_string(),
        "LOAD httpfs".to_string(),
    ] {
        assert!(conn.execute_batch(&sql).is_err(), "{sql} was accepted");
    }
    drop(conn);
    // Nothing was written next to the database.
    let mut files: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    files.sort();
    assert_eq!(files, ["other.csv", "shop.duckdb"]);
    // And the database still holds its rows.
    let snap = introspect(&open_read_only(&path).unwrap()).unwrap();
    assert_eq!(table(&snap, "main", "customers").row_estimate, Some(2));
}

/// Each is refused by the path check, before DuckDB sees it, with one of
/// two fixed messages. `md:`, `s3://` and `https://` are refused as names
/// of no existing file (no such file exists in the test's directory); a
/// stored path is always absolute, so DuckDB never reads a scheme.
#[test]
fn what_names_no_database_file_is_refused_with_a_fixed_message() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("absent-x7.duckdb");
    let missing = missing.to_str().unwrap().to_string();
    let folder = dir.path().to_str().unwrap().to_string();
    let not_a_file = "the duckdb database file does not exist or is not a file";
    let no_file = "a duckdb source must name a database file, not an empty or in-memory database";
    for (dsn, want) in [
        ("", no_file),
        ("  ", no_file),
        (":memory:", no_file),
        (":memory:shop", no_file),
        ("md:shop", not_a_file),
        ("s3://bucket/shop.duckdb", not_a_file),
        ("https://example.com/shop.duckdb", not_a_file),
        (&missing, not_a_file),
        (&folder, not_a_file),
    ] {
        let err = format!("{:#}", DuckdbDriver.normalize_dsn(dsn).unwrap_err());
        assert_eq!(err, want, "{dsn}");
        let err = format!("{:#}", open_read_only(dsn).unwrap_err());
        assert_eq!(err, want, "{dsn}");
    }
    assert!(!PathBuf::from(&missing).exists());
}

#[test]
fn a_file_that_is_not_duckdb_is_refused_with_the_reason_and_no_path() {
    let dir = tempfile::tempdir().unwrap();
    for (name, bytes) in [
        ("empty-q4.duckdb", &b""[..]),
        (
            "text-q4.duckdb",
            &b"not a database at all, just some text"[..],
        ),
        ("lite-q4.db", &b"SQLite format 3\0"[..]),
    ] {
        let path = dir.path().join(name);
        std::fs::write(&path, bytes).unwrap();
        let path = path.to_str().unwrap();
        let err = format!("{:#}", DuckdbDriver.normalize_dsn(path).unwrap_err());
        assert!(
            err.starts_with("cannot open the duckdb database read-only"),
            "{err}"
        );
        assert!(!err.contains("q4"), "{err}");
    }
}

#[test]
fn normalize_returns_the_canonical_path_and_keeps_the_file() {
    let (dir, path) = shop();
    let before = std::fs::read(&path).unwrap();
    let dotted = format!("{}/./shop.duckdb", dir.path().display());
    let normalized = DuckdbDriver.normalize_dsn(&dotted).unwrap();
    assert_eq!(
        PathBuf::from(&normalized),
        PathBuf::from(&path).canonicalize().unwrap()
    );
    assert_eq!(std::fs::read(&path).unwrap(), before);
}

#[tokio::test]
async fn the_driver_introspects_through_its_trait() {
    let (_dir, path) = shop();
    let driver: Box<dyn Driver> = Box::new(DuckdbDriver);
    let snap = driver.introspect(&path).await.unwrap();
    assert_eq!(snap.tables.len(), 5);
    assert_eq!(snap.foreign_keys.len(), 2);
}

/// The file a child process holds open for writing, and the file it
/// removes to say so.
const HOLD_ENV: &str = "SCHEMACARD_TEST_DUCKDB_HOLD";

/// Not a test: run in a child process by the test below, it holds the file
/// named by `HOLD_ENV` open for writing until its `.ready` file is removed
/// (at most 60 s).
#[test]
#[ignore = "a helper run in a child process"]
fn hold_open_for_writing() {
    let Ok(path) = std::env::var(HOLD_ENV) else {
        return;
    };
    let conn = Connection::open(&path).unwrap();
    conn.execute_batch("SELECT 1").unwrap();
    let ready = PathBuf::from(format!("{path}.ready"));
    std::fs::write(&ready, "").unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while ready.exists() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    drop(conn);
}

/// DuckDB's real lock message, from a writer in another process, names that
/// process's program, PID and user; none of it reaches the error.
#[test]
fn a_writer_in_another_process_is_reported_without_its_details() {
    let (_dir, path) = shop();
    let ready = PathBuf::from(format!("{path}.ready"));
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--ignored",
            "--exact",
            "drivers::duckdb::tests::hold_open_for_writing",
        ])
        .env(HOLD_ENV, &path)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while !ready.exists() {
        assert!(
            std::time::Instant::now() < deadline,
            "the writer never started"
        );
        assert!(
            child.try_wait().unwrap().is_none(),
            "the writer exited early"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let add = DuckdbDriver.normalize_dsn(&path).map(|_| ());
    let sync = open_read_only(&path).map(|_| ());
    std::fs::remove_file(&ready).unwrap();
    assert!(child.wait().unwrap().success());
    for result in [add, sync] {
        assert_eq!(
            format!("{:#}", result.unwrap_err()),
            "cannot open the duckdb database read-only: another process has the file open for writing"
        );
    }
    // Once the writer is gone, the file reads again.
    assert!(DuckdbDriver.normalize_dsn(&path).is_ok());
}

#[test]
fn a_lock_message_is_reduced_to_its_reason() {
    let lock = "IO Error: Could not set lock on file \"/data/shop.duckdb\": Conflicting lock \
                is held in /usr/bin/other (PID 4242) by user someone. See also https://duckdb.org";
    assert_eq!(
        reason(lock, "/data/shop.duckdb"),
        "another process has the file open for writing"
    );
    // Worded otherwise, a message naming a process is still reduced.
    for other in [
        "IO Error: file is locked by /usr/bin/other (PID 4242)",
        "IO Error: held by user someone",
    ] {
        assert_eq!(
            reason(other, "/data/shop.duckdb"),
            "another process has the file open for writing"
        );
    }
    assert_eq!(
        reason(
            "IO Error: The file \"/data/shop.duckdb\" exists, but it is not a valid DuckDB database file!",
            "/data/shop.duckdb"
        ),
        "IO Error: The file \"<file>\" exists, but it is not a valid DuckDB database file!"
    );
}
