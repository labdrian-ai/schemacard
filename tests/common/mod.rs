//! The test workspace shared by the end-to-end tests: a temporary store,
//! key and sample SQLite shop, and a way to run the binary against them.

#![allow(dead_code)]

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

pub struct Workspace {
    pub dir: tempfile::TempDir,
}

impl Workspace {
    pub fn new() -> Self {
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

    pub fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    pub fn shop(&self) -> String {
        self.path("shop.db").to_string_lossy().into_owned()
    }

    pub fn run(&self, args: &[&str], stdin: Option<&str>) -> Output {
        self.run_with_key(args, stdin, &self.path("cfg/key"))
    }

    pub fn run_with_key(&self, args: &[&str], stdin: Option<&str>, key: &Path) -> Output {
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

    pub fn ok(&self, args: &[&str], stdin: Option<&str>) -> String {
        let out = self.run(args, stdin);
        assert!(
            out.status.success(),
            "{args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }

    pub fn add_shop(&self) {
        let line = format!("{}\n", self.shop());
        self.ok(
            &["source", "add", "shop", "--driver", "sqlite", "--dsn", "-"],
            Some(&line),
        );
        self.ok(&["sync"], None);
    }
}

pub fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}
