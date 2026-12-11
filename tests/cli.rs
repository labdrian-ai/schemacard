//! End-to-end tests of the `schemacard` binary against a sample SQLite shop.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

struct Workspace {
    dir: tempfile::TempDir,
}

impl Workspace {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let shop = dir.path().join("shop.db");
        rusqlite::Connection::open(&shop)
            .unwrap()
            .execute_batch(
                "CREATE TABLE customers (id INTEGER PRIMARY KEY, email TEXT NOT NULL);
                 CREATE TABLE products (id INTEGER PRIMARY KEY, name TEXT NOT NULL);
                 CREATE TABLE orders (id INTEGER PRIMARY KEY,
                     customer_id INTEGER NOT NULL REFERENCES customers(id));
                 CREATE TABLE order_items (
                     order_id INTEGER NOT NULL REFERENCES orders(id),
                     product_id INTEGER NOT NULL REFERENCES products(id),
                     PRIMARY KEY (order_id, product_id));",
            )
            .unwrap();
        Self { dir }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn shop(&self) -> String {
        self.path("shop.db").to_string_lossy().into_owned()
    }

    fn run(&self, args: &[&str], stdin: Option<&str>) -> Output {
        self.run_with_key(args, stdin, &self.path("cfg/key"))
    }

    fn run_with_key(&self, args: &[&str], stdin: Option<&str>, key: &Path) -> Output {
        let mut child = Command::new(env!("CARGO_BIN_EXE_schemacard"))
            .args(args)
            .env("SCHEMACARD_DB", self.path("data/schemacard.db"))
            .env("SCHEMACARD_KEY_FILE", key)
            .env_remove("SCHEMACARD_HTTP_TOKEN")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        if let Some(text) = stdin {
            // A command that fails before reading stdin may already have
            // exited; its broken pipe is not the test's concern.
            let written = child.stdin.take().unwrap().write_all(text.as_bytes());
            if let Err(e) = written
                && e.kind() != std::io::ErrorKind::BrokenPipe
            {
                panic!("writing stdin: {e}");
            }
        }
        drop(child.stdin.take());
        child.wait_with_output().unwrap()
    }

    fn ok(&self, args: &[&str], stdin: Option<&str>) -> String {
        let out = self.run(args, stdin);
        assert!(
            out.status.success(),
            "{args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }

    fn add_shop(&self) {
        let line = format!("{}\n", self.shop());
        self.ok(
            &["source", "add", "shop", "--driver", "sqlite", "--dsn", "-"],
            Some(&line),
        );
        self.ok(&["sync"], None);
    }
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

#[test]
fn a_shop_goes_from_source_to_annotated_catalog() {
    let ws = Workspace::new();
    ws.ok(&["init"], None);
    ws.add_shop();

    let list = ws.ok(&["source", "list"], None);
    assert!(list.contains("shop") && list.contains("tables=4"), "{list}");
    assert!(
        !list.contains("shop.db"),
        "source list must not print the DSN"
    );

    let hits = ws.ok(&["search", "customer"], None);
    assert!(hits.contains("shop:main.customers"), "{hits}");

    ws.ok(
        &["annotate", "orders", "One row per completed checkout"],
        None,
    );
    let described = ws.ok(&["describe", "orders"], None);
    assert!(
        described.contains("One row per completed checkout"),
        "{described}"
    );

    let join = ws.ok(&["join", "customers", "products"], None);
    assert!(join.contains("3 hops"), "{join}");

    let store = std::fs::read(ws.path("data/schemacard.db")).unwrap();
    let needle = ws.shop();
    assert!(
        !store.windows(needle.len()).any(|w| w == needle.as_bytes()),
        "the DSN is stored in plain text"
    );
}

#[test]
fn source_add_checks_the_name_before_reading_the_secret() {
    let ws = Workspace::new();
    ws.add_shop();
    let out = ws.run(
        &["source", "add", "shop", "--driver", "sqlite", "--dsn", "-"],
        Some("postgres://u:hunter2-marker@db/x\n"),
    );
    assert!(!out.status.success());
    assert!(stderr(&out).contains("already exists"), "{}", stderr(&out));
    assert!(!stderr(&out).contains("hunter2-marker"));
}

#[test]
fn a_wrong_driver_never_echoes_the_connection_string() {
    let ws = Workspace::new();
    let out = ws.run(
        &["source", "add", "pg", "--driver", "sqlite", "--dsn", "-"],
        Some("postgres://shop:hunter2-marker@db.example/shop\n"),
    );
    assert!(!out.status.success());
    assert!(!stderr(&out).contains("hunter2-marker"), "{}", stderr(&out));
    for driver in ["postgres", "sqlite"] {
        let out = ws.run(
            &["source", "add", "pg", "--driver", driver, "--dsn", " "],
            None,
        );
        assert!(!out.status.success());
        assert!(
            stderr(&out).contains("connection string is empty"),
            "{}",
            stderr(&out)
        );
    }
}

#[test]
fn a_different_existing_key_is_refused_before_the_secret_is_read() {
    let ws = Workspace::new();
    ws.add_shop();
    let other_key = ws.path("other/key");
    std::fs::create_dir_all(other_key.parent().unwrap()).unwrap();
    std::fs::write(&other_key, "11".repeat(32)).unwrap();
    let out = ws.run_with_key(
        &["source", "add", "shop2", "--driver", "sqlite", "--dsn", "-"],
        Some(&format!("{}\n", ws.shop())),
        &other_key,
    );
    assert!(!out.status.success());
    assert!(stderr(&out).contains("did not seal"), "{}", stderr(&out));
    assert!(!ws.ok(&["source", "list"], None).contains("shop2"));
}

#[test]
fn a_missing_key_is_never_replaced_while_sources_exist() {
    let ws = Workspace::new();
    ws.add_shop();
    let other_key = ws.path("elsewhere/key");
    let line = format!("{}\n", ws.shop());
    for args in [
        &["sync"][..],
        &["source", "add", "shop2", "--driver", "sqlite", "--dsn", "-"][..],
    ] {
        let out = ws.run_with_key(args, Some(&line), &other_key);
        assert!(!out.status.success(), "{args:?}");
        assert!(stderr(&out).contains("not found"), "{}", stderr(&out));
    }
    assert!(!other_key.exists());
}

#[test]
fn an_exposed_bind_without_a_token_is_refused() {
    let ws = Workspace::new();
    ws.ok(&["init"], None);
    let out = ws.run(&["serve", "--http", "0.0.0.0:0"], None);
    assert!(!out.status.success());
    assert!(stderr(&out).contains("refusing"), "{}", stderr(&out));
}

/// `schemacard describe ... | head` must stop quietly: stdout is a pipe whose
/// reader is already gone, so the first write fails with a broken pipe.
#[test]
fn a_closed_output_pipe_ends_the_command_quietly() {
    let ws = Workspace::new();
    ws.ok(&["init"], None);
    ws.add_shop();
    for args in [
        &["describe", "orders"][..],
        &["search", "customer"][..],
        &["source", "list"][..],
    ] {
        let (reader, writer) = std::io::pipe().unwrap();
        drop(reader);
        let out = Command::new(env!("CARGO_BIN_EXE_schemacard"))
            .args(args)
            .env("SCHEMACARD_DB", ws.path("data/schemacard.db"))
            .env("SCHEMACARD_KEY_FILE", ws.path("cfg/key"))
            .stdin(Stdio::null())
            .stdout(writer)
            .stderr(Stdio::piped())
            .output()
            .unwrap();
        assert!(stderr(&out).is_empty(), "{args:?}: {}", stderr(&out));
        assert!(out.status.success(), "{args:?}: {:?}", out.status);
    }
}

/// A closed stdout neither stops `sync` nor hides a source that failed.
#[test]
fn sync_keeps_going_and_still_fails_when_stdout_is_closed() {
    let ws = Workspace::new();
    ws.ok(&["init"], None);
    let gone = ws.path("gone.db");
    rusqlite::Connection::open(&gone)
        .unwrap()
        .execute_batch("CREATE TABLE t (id INTEGER);")
        .unwrap();
    let line = format!("{}\n", gone.display());
    ws.ok(
        &[
            "source", "add", "a-gone", "--driver", "sqlite", "--dsn", "-",
        ],
        Some(&line),
    );
    std::fs::remove_file(&gone).unwrap();
    let line = format!("{}\n", ws.shop());
    ws.ok(
        &[
            "source", "add", "b-shop", "--driver", "sqlite", "--dsn", "-",
        ],
        Some(&line),
    );
    let line = format!("{}\n", ws.shop());
    ws.ok(
        &[
            "source", "add", "c-shop", "--driver", "sqlite", "--dsn", "-",
        ],
        Some(&line),
    );

    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    let out = Command::new(env!("CARGO_BIN_EXE_schemacard"))
        .arg("sync")
        .env("SCHEMACARD_DB", ws.path("data/schemacard.db"))
        .env("SCHEMACARD_KEY_FILE", ws.path("cfg/key"))
        .stdin(Stdio::null())
        .stdout(writer)
        .stderr(Stdio::piped())
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(
        stderr(&out).contains("1 source(s) failed"),
        "{}",
        stderr(&out)
    );
    let list = ws.ok(&["source", "list"], None);
    let synced = list.lines().filter(|l| l.contains("tables=4")).count();
    assert_eq!(synced, 2, "{list}");
}
