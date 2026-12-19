//! End-to-end tests of the `schemacard` binary against a sample SQLite shop.

mod common;

use std::process::{Command, Stdio};

use common::{Workspace, stderr};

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
    // The SQL quotes every name in the source's dialect (sqlite: `"`).
    assert!(
        join.contains("FROM \"main\".\"customers\"\nJOIN \"main\".\"orders\" ON"),
        "{join}"
    );

    let store = std::fs::read(ws.path("data/schemacard.db")).unwrap();
    let needle = ws.shop();
    assert!(
        !store.windows(needle.len()).any(|w| w == needle.as_bytes()),
        "the DSN is stored in plain text"
    );
}

#[test]
fn dbt_import_proposes_descriptions_for_review() {
    let ws = Workspace::new();
    ws.add_shop();
    let project = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/dbt/acme_shop");
    let out = ws.ok(
        &["dbt", "import", "--source", "shop", "--path", project],
        None,
    );
    assert!(
        out.contains("matched   model.orders -> shop:main.orders"),
        "{out}"
    );
    assert!(
        out.contains("unmatched model.refunds: no table refunds in source shop"),
        "{out}"
    );
    assert!(out.contains("skipped   models/staging/broken.yml"), "{out}");
    let pending = ws.ok(&["review", "list"], None);
    assert!(
        pending.contains("People who bought from the acme shop."),
        "{pending}"
    );
    assert!(pending.contains("dbt"), "{pending}");

    let again = ws.ok(
        &[
            "dbt", "import", "--source", "shop", "--path", project, "--json",
        ],
        None,
    );
    let report: serde_json::Value = serde_json::from_str(&again).unwrap();
    assert_eq!(report["proposed"], 0, "{again}");
    assert_eq!(report["input"], "yaml");
}

#[test]
fn review_takes_proposal_and_link_ids() {
    let ws = Workspace::new();
    ws.add_shop();
    assert!(
        ws.ok(&["review", "list"], None)
            .contains("nothing to review")
    );
    let out = ws.run(&["review", "approve", "L7"], None);
    assert!(
        stderr(&out).contains("no link with id L7"),
        "{}",
        stderr(&out)
    );
    let out = ws.run(&["review", "reject", "#7"], None);
    assert!(
        stderr(&out).contains("no proposal with id 7"),
        "{}",
        stderr(&out)
    );
    let out = ws.run(&["review", "approve", "x7"], None);
    assert!(stderr(&out).contains("not a review id"), "{}", stderr(&out));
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

/// A driver this build left out is refused before the connection string is
/// read: an empty one would otherwise be reported first.
#[cfg(not(feature = "duckdb"))]
#[test]
fn a_driver_left_out_of_the_build_is_refused_before_the_secret_is_read() {
    let ws = Workspace::new();
    let out = ws.run(
        &["source", "add", "lake", "--driver", "duckdb", "--dsn", " "],
        None,
    );
    assert!(!out.status.success());
    assert!(
        stderr(&out).contains("--features duckdb"),
        "{}",
        stderr(&out)
    );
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
