//! Drives the MCP tools through a real client over an in-process transport.

use std::sync::{Arc, Mutex};

use rmcp::model::CallToolRequestParams;
use rmcp::service::RunningService;
use rmcp::{RoleClient, ServiceExt};
use schemacard::crypto::Cipher;
use schemacard::mcp::CatalogServer;
use schemacard::store::Store;
use serde_json::{Value, json};

/// A sqlite "acme shop" database, registered and synced into a fresh store.
async fn shop() -> (tempfile::TempDir, Arc<Mutex<Store>>) {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("shop.db");
    let conn = rusqlite::Connection::open(&db).unwrap();
    conn.execute_batch(
        "CREATE TABLE customers (id INTEGER PRIMARY KEY, email TEXT NOT NULL);
         CREATE TABLE products (id INTEGER PRIMARY KEY, name TEXT NOT NULL, price_cents INTEGER);
         CREATE TABLE orders (id INTEGER PRIMARY KEY,
                              customer_id INTEGER NOT NULL REFERENCES customers(id),
                              placed_at TEXT);
         CREATE TABLE order_items (order_id INTEGER NOT NULL REFERENCES orders(id),
                                   product_id INTEGER NOT NULL REFERENCES products(id),
                                   quantity INTEGER NOT NULL DEFAULT 1,
                                   PRIMARY KEY (order_id, product_id));",
    )
    .unwrap();
    drop(conn);

    let cipher = Cipher::from_key(&[4u8; 32]);
    let mut store = Store::open_in_memory().unwrap();
    // The connection string is the file's path; tests check no tool returns it.
    let sealed = cipher
        .seal("shop", db.to_str().unwrap().as_bytes())
        .unwrap();
    store.add_source("shop", "sqlite", &sealed).unwrap();
    let store = Arc::new(Mutex::new(store));
    schemacard::sync::sync_source(&store, &cipher, "shop")
        .await
        .unwrap();
    (dir, store)
}

async fn connect(store: Arc<Mutex<Store>>) -> RunningService<RoleClient, ()> {
    let (server_io, client_io) = tokio::io::duplex(64 * 1024);
    tokio::spawn(async move {
        let server = CatalogServer::new(store).serve(server_io).await.unwrap();
        let _ = server.waiting().await;
    });
    ().serve(client_io).await.unwrap()
}

/// Calls a tool and returns (is_error, parsed JSON or raw text).
async fn call(
    client: &RunningService<RoleClient, ()>,
    name: &'static str,
    args: Value,
) -> (bool, Value) {
    let params = CallToolRequestParams::new(name).with_arguments(args.as_object().unwrap().clone());
    let result = client.call_tool(params).await.unwrap();
    let text = result.content[0].as_text().unwrap().text.clone();
    let parsed = serde_json::from_str(&text).unwrap_or(Value::String(text));
    (result.is_error.unwrap_or(false), parsed)
}

#[tokio::test]
async fn tools_are_listed_with_their_names() {
    let (_dir, store) = shop().await;
    let client = connect(store).await;
    let mut names: Vec<String> = client
        .list_tools(None)
        .await
        .unwrap()
        .tools
        .into_iter()
        .map(|t| t.name.to_string())
        .collect();
    names.sort();
    assert_eq!(
        names,
        [
            "add_sample_query",
            "clone_repo",
            "describe_table",
            "find_join_path",
            "glossary_lookup",
            "link_code",
            "list_ci_runs",
            "list_databases",
            "list_docs",
            "list_issues",
            "list_pull_requests",
            "list_repo_folder",
            "list_repos",
            "mark_repo_studied",
            "propose_description",
            "read_ci_run",
            "read_doc",
            "read_issue",
            "read_pull_request",
            "read_repo_file",
            "record_note",
            "search_catalog",
            "search_repo_code",
            "set_docs_folder"
        ]
    );
}

/// The forge tools read a GitHub repository's pull requests with its sealed
/// token from a local stand-in for the API; the token is never in a reply,
/// and a generic Git repository is refused.
#[tokio::test]
async fn forge_tools_read_with_the_sealed_token() {
    use axum::http::{HeaderMap, StatusCode};
    use axum::response::IntoResponse;
    use schemacard::repos::forge::Forge;
    use schemacard::repos::git::Git;
    use schemacard::repos::service::Repos;
    use schemacard::repos::{Location, Provider, token_context};
    use schemacard::store::NewRepo;

    const TOKEN: &str = "acme-sealed-token";
    let app = axum::Router::new().route(
        "/repos/acme/shop-app/pulls",
        axum::routing::get(|headers: HeaderMap| async move {
            if headers.get("authorization").and_then(|v| v.to_str().ok())
                != Some(&format!("Bearer {TOKEN}"))
            {
                return StatusCode::UNAUTHORIZED.into_response();
            }
            axum::Json(json!([{"number": 1, "title": "Add orders view", "state": "open",
                "user": {"login": "dev-a"}, "head": {"ref": "orders", "sha": "a"}, "base": {"ref": "main"}}]))
            .into_response()
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let dir = tempfile::tempdir().unwrap();
    let (_shop, store) = shop().await;
    let cipher = Arc::new(Cipher::from_key(&[7; 32]));
    let github = Location::github("acme/shop-app").unwrap();
    let sealed = cipher
        .seal(&token_context("shop-app"), TOKEN.as_bytes())
        .unwrap();
    {
        let mut s = store.lock().unwrap();
        s.add_repo(&NewRepo {
            name: "shop-app",
            provider: github.provider,
            url: &github.url,
            username: &github.username,
            branch: "main",
            token_sealed: Some(&sealed),
        })
        .unwrap();
        s.add_repo(&NewRepo {
            name: "plain",
            provider: Provider::Git,
            url: "https://git.acme.test/plain.git",
            username: "",
            branch: "main",
            token_sealed: None,
        })
        .unwrap();
    }
    let clones = dir.path().join("clones");
    let repos = Repos::new(
        store.clone(),
        Some(cipher),
        Git::new(&clones.join(".git-config")),
        clones,
    )
    .with_forge(
        Forge::with_bases(&format!("http://{addr}"), &format!("http://{addr}/bb")).unwrap(),
    );
    let (server_io, client_io) = tokio::io::duplex(64 * 1024);
    let server = CatalogServer::new(store).with_repos(Arc::new(repos));
    tokio::spawn(async move {
        let server = server.serve(server_io).await.unwrap();
        let _ = server.waiting().await;
    });
    let client = ().serve(client_io).await.unwrap();

    let (err, page) = call(&client, "list_pull_requests", json!({"repo": "shop-app"})).await;
    assert!(!err, "{page}");
    assert_eq!(page["items"][0]["title"], "Add orders view");
    assert_eq!(page["has_more"], false);
    assert!(!page.to_string().contains(TOKEN));

    let (err, text) = call(&client, "list_issues", json!({"repo": "plain"})).await;
    assert!(err);
    assert!(text.as_str().unwrap().contains("no forge API"), "{text}");
    let (err, text) = call(
        &client,
        "list_pull_requests",
        json!({"repo": "shop-app", "per_page": 51}),
    )
    .await;
    assert!(err);
    assert!(text.as_str().unwrap().contains("per_page"), "{text}");
}

/// A bare "acme shop" repository on disk, its file URL and its commit.
fn shop_repository(dir: &std::path::Path) -> (String, String) {
    let git = |cwd: &std::path::Path, args: &[&str]| {
        let out = std::process::Command::new("git")
            .current_dir(cwd)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    let work = dir.join("work");
    std::fs::create_dir_all(work.join("models")).unwrap();
    std::fs::write(
        work.join("models/orders.sql"),
        "select id, customer_id\nfrom orders\n",
    )
    .unwrap();
    std::fs::write(work.join("README.md"), "Acme shop models\n").unwrap();
    git(dir, &["init", "-q", "--bare", "-b", "main", "shop.git"]);
    git(&work, &["init", "-q", "-b", "main"]);
    git(&work, &["add", "."]);
    git(
        &work,
        &[
            "-c",
            "user.name=acme",
            "-c",
            "user.email=dev@acme.test",
            "commit",
            "-q",
            "-m",
            "init",
        ],
    );
    let bare = dir.join("shop.git");
    git(&work, &["push", "-q", bare.to_str().unwrap(), "main"]);
    let commit = git(&work, &["rev-parse", "HEAD"]);
    (format!("file://{}", bare.display()), commit)
}

#[tokio::test]
async fn repository_tools_clone_read_search_and_mark_studied() {
    use schemacard::repos::Provider;
    use schemacard::repos::git::Git;
    use schemacard::repos::service::Repos;
    use schemacard::store::NewRepo;

    let dir = tempfile::tempdir().unwrap();
    let (url, commit) = shop_repository(dir.path());
    let (_shop, store) = shop().await;
    store
        .lock()
        .unwrap()
        .add_repo(&NewRepo {
            name: "models",
            provider: Provider::Git,
            url: &url,
            username: "",
            branch: "main",
            token_sealed: None,
        })
        .unwrap();
    let clones = dir.path().join("clones");
    let repos = Repos::new(
        store.clone(),
        None,
        Git::new(&clones.join(".git-config")).allow_local_transports(),
        clones.clone(),
    );
    let (server_io, client_io) = tokio::io::duplex(64 * 1024);
    let server = CatalogServer::new(store).with_repos(Arc::new(repos));
    tokio::spawn(async move {
        let server = server.serve(server_io).await.unwrap();
        let _ = server.waiting().await;
    });
    let client = ().serve(client_io).await.unwrap();

    let (err, listed) = call(&client, "list_repos", json!({})).await;
    assert!(!err);
    assert_eq!(listed[0]["name"], "models");
    assert_eq!(listed[0]["needs_study"], true);

    // Reading before a clone says what to do.
    let (err, text) = call(
        &client,
        "read_repo_file",
        json!({"repo": "models", "path": "README.md"}),
    )
    .await;
    assert!(err);
    assert!(text.as_str().unwrap().contains("clone_repo"), "{text}");

    let (err, cloned) = call(&client, "clone_repo", json!({"repo": "models"})).await;
    assert!(!err, "{cloned}");
    assert_eq!(cloned["commit"], commit);
    assert!(cloned.get("path").is_none(), "no server path is shown");

    let (err, folder) = call(&client, "list_repo_folder", json!({"repo": "models"})).await;
    assert!(!err, "{folder}");
    let paths: Vec<_> = folder["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["path"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(paths, ["models", "README.md"]);
    assert_eq!(folder["commit"], commit);

    let (err, file) = call(
        &client,
        "read_repo_file",
        json!({"repo": "models", "path": "models/orders.sql"}),
    )
    .await;
    assert!(!err, "{file}");
    assert_eq!(file["text"], "select id, customer_id\nfrom orders\n");

    let (err, found) = call(
        &client,
        "search_repo_code",
        json!({"repo": "models", "query": "CUSTOMER_ID"}),
    )
    .await;
    assert!(!err, "{found}");
    assert_eq!(found["matches"][0]["path"], "models/orders.sql");
    assert_eq!(found["matches"][0]["line"], 1);

    let (err, _) = call(
        &client,
        "read_repo_file",
        json!({"repo": "models", "path": "../shop.git/config"}),
    )
    .await;
    assert!(err, "a path outside the clone");
    let (err, _) = call(
        &client,
        "list_repo_folder",
        json!({"repo": "models", "path": ".git"}),
    )
    .await;
    assert!(err, ".git is not readable");

    let (err, marked) = call(&client, "mark_repo_studied", json!({"repo": "models"})).await;
    assert!(!err, "{marked}");
    assert_eq!(marked["studied_commit"], commit);
    let (_, listed) = call(&client, "list_repos", json!({})).await;
    assert_eq!(listed[0]["studied_commit"], commit);

    // The docs folder: refused until set, set only when it exists on the
    // branch, and read only inside.
    let (err, text) = call(&client, "list_docs", json!({"repo": "models"})).await;
    assert!(err);
    assert!(text.as_str().unwrap().contains("set_docs_folder"), "{text}");
    let (err, _) = call(
        &client,
        "set_docs_folder",
        json!({"repo": "models", "folder": "handbook"}),
    )
    .await;
    assert!(err);
    let (err, set) = call(
        &client,
        "set_docs_folder",
        json!({"repo": "models", "folder": "models"}),
    )
    .await;
    assert!(!err, "{set}");
    assert_eq!(set["docs_folder"], "models");
    let (err, docs) = call(&client, "list_docs", json!({"repo": "models"})).await;
    assert!(!err, "{docs}");
    assert_eq!(docs["entries"][0]["path"], "orders.sql");
    let (err, doc) = call(
        &client,
        "read_doc",
        json!({"repo": "models", "path": "orders.sql"}),
    )
    .await;
    assert!(!err, "{doc}");
    assert_eq!(doc["commit"], commit);
    assert!(doc["text"].as_str().unwrap().starts_with("select id"));
    let (err, _) = call(
        &client,
        "read_doc",
        json!({"repo": "models", "path": "../README.md"}),
    )
    .await;
    assert!(err, "a doc read never leaves the docs folder");

    // Links: evidence is required, and a code line must exist in the clone.
    let link = |evidence: Value| {
        json!({"repo": "models", "path": "models/orders.sql", "table": "orders",
               "column": "customer_id", "explanation": "selects the buyer",
               "author": "tester", "evidence": evidence})
    };
    let (err, text) = call(&client, "link_code", link(json!([]))).await;
    assert!(
        err && text.as_str().unwrap().contains("evidence is required"),
        "{text}"
    );
    let (err, text) = call(
        &client,
        "link_code",
        link(json!([{"repo": "models", "path": "models/orders.sql", "line": 9}])),
    )
    .await;
    assert!(err && text.as_str().unwrap().contains("2 lines"), "{text}");
    let (err, linked) = call(&client, "link_code", link(json!([{"repo": "models", "path": "models/orders.sql", "line": 1}, {"table": "customers"}]))).await;
    assert!(!err, "{linked}");
    assert_eq!(linked["result"], "created");
    let (_, described) = call(&client, "describe_table", json!({"table": "orders"})).await;
    let links = &described["code_links"];
    assert_eq!(links[0]["ref"], "shop:main.orders.customer_id");
    assert_eq!(links[0]["status"], "inferred");
    assert_eq!(links[0]["evidence"][0]["commit"], commit);
    assert_eq!(links[0]["evidence"][1]["table"], "shop:main.customers");
    // A description may carry evidence too.
    let (err, proposed) = call(&client, "propose_description", json!({"table": "orders", "description": "Orders placed by customers", "author": "tester", "evidence": [{"note": "read in models/orders.sql"}]})).await;
    assert!(!err, "{proposed}");

    let long = "x".repeat(201);
    let (err, text) = call(
        &client,
        "search_repo_code",
        json!({"repo": "models", "query": long}),
    )
    .await;
    assert!(err && text.as_str().unwrap().contains("200"), "{text}");
    let (err, _) = call(
        &client,
        "read_repo_file",
        json!({"repo": "models", "path": ".GIT/config"}),
    )
    .await;
    assert!(err, ".git in another case is not readable");

    let (err, refreshed) = call(
        &client,
        "clone_repo",
        json!({"repo": "models", "refresh": true}),
    )
    .await;
    assert!(!err, "{refreshed}");
    assert_eq!(refreshed["fresh"], true);

    // An error that names the server's folders shows them as <repos folder>.
    std::fs::remove_dir_all(clones.join("1")).unwrap();
    std::fs::write(clones.join("1"), "in the way").unwrap();
    let (err, text) = call(
        &client,
        "clone_repo",
        json!({"repo": "models", "refresh": true}),
    )
    .await;
    let text = text.as_str().unwrap().to_string();
    assert!(err, "{text}");
    assert!(text.contains("<repos folder>"), "{text}");
    assert!(!text.contains(dir.path().to_str().unwrap()), "{text}");
}

#[tokio::test]
async fn repository_tools_say_when_no_repositories_are_served() {
    let (_dir, store) = shop().await;
    let client = connect(store).await;
    let (err, text) = call(&client, "clone_repo", json!({"repo": "x"})).await;
    assert!(err);
    assert!(text.as_str().unwrap().contains("not available"), "{text}");
}

#[tokio::test]
async fn read_tools_answer_from_the_catalog() {
    let (dir, store) = shop().await;
    let client = connect(store.clone()).await;

    let (err, dbs) = call(&client, "list_databases", json!({})).await;
    assert!(!err);
    assert_eq!(dbs[0]["name"], "shop");
    assert_eq!(dbs[0]["tables"], 4);
    assert!(dbs[0].get("dsn").is_none());
    let path = dir.path().to_string_lossy().to_string();
    assert!(
        !dbs.to_string().contains(&path),
        "no tool returns the connection string"
    );

    let (_, hits) = call(&client, "search_catalog", json!({"query": "customer"})).await;
    assert_eq!(hits[0]["ref"], "shop:main.customers");
    assert!(hits[0]["id"].as_i64().is_some_and(|id| id > 0), "{hits}");

    let (_, table) = call(&client, "describe_table", json!({"table": "orders"})).await;
    assert_eq!(table["primary_key"], json!(["id"]));
    assert_eq!(table["foreign_keys_out"][0]["to"], "main.customers");
    assert_eq!(table["foreign_keys_in"][0]["from"], "main.order_items");

    let (_, paths) = call(
        &client,
        "find_join_path",
        json!({"from_table": "customers", "to_table": "products"}),
    )
    .await;
    let path = &paths["paths"][0];
    assert_eq!(path["hops"], 3);
    assert_eq!(
        path["steps"][2]["condition"],
        r#""main"."order_items"."product_id" = "main"."products"."id""#
    );
    assert!(
        path["sql"]
            .as_str()
            .unwrap()
            .starts_with("FROM \"main\".\"customers\"\nJOIN \"main\".\"orders\" ON"),
        "{path}"
    );
    assert_eq!(path["steps"][2]["to"], "main.products");

    let (err, message) = call(&client, "describe_table", json!({"table": "nope"})).await;
    assert!(err);
    assert!(
        message
            .as_str()
            .unwrap()
            .contains("nothing in the catalog matches")
    );
}

fn plain_table(schema: &str, name: &str, columns: &[&str]) -> schemacard::model::Table {
    schemacard::model::Table {
        schema: schema.into(),
        name: name.into(),
        kind: schemacard::model::TableKind::Table,
        columns: columns
            .iter()
            .enumerate()
            .map(|(i, c)| schemacard::model::Column {
                name: (*c).into(),
                data_type: "INTEGER".into(),
                nullable: true,
                default: None,
                ordinal: i as i64 + 1,
                properties: Default::default(),
            })
            .collect(),
        primary_key: vec!["id".into()],
        row_estimate: None,
        properties: Default::default(),
    }
}

#[tokio::test]
async fn find_join_path_quotes_names_in_the_dialect_of_the_source_driver() {
    let mut store = Store::open_in_memory().unwrap();
    for (source, driver) in [
        ("my", "mysql"),
        ("bq", "bigquery"),
        ("lite", "sqlite"),
        ("snow", "snowflake"),
    ] {
        let id = store.add_source(source, driver, b"sealed").unwrap();
        let generation = store.source(source).unwrap().unwrap().sync_generation;
        let schema = if driver == "snowflake" {
            "SHOP.PUBLIC"
        } else {
            "main"
        };
        let snapshot = schemacard::model::Snapshot {
            tables: vec![
                plain_table(schema, "customers", &["id"]),
                plain_table(schema, "orders", &["id", "customer_id"]),
            ],
            foreign_keys: vec![schemacard::model::ForeignKey {
                name: "orders_customer".into(),
                from_schema: schema.into(),
                from_table: "orders".into(),
                from_columns: vec!["customer_id".into()],
                to_schema: schema.into(),
                to_table: "customers".into(),
                to_columns: vec!["id".into()],
            }],
        };
        store.apply_snapshot(id, generation, &snapshot).unwrap();
    }
    let client = connect(Arc::new(Mutex::new(store))).await;
    // (source, quoted schema, quote character)
    for (source, schema, q) in [
        ("my", "`main`", "`"),
        ("bq", "`main`", "`"),
        ("lite", "\"main\"", "\""),
        ("snow", "\"SHOP\".\"PUBLIC\"", "\""),
    ] {
        let (err, paths) = call(
            &client,
            "find_join_path",
            json!({"source": source, "from_table": "orders", "to_table": "customers"}),
        )
        .await;
        assert!(!err, "{paths}");
        let step = &paths["paths"][0]["steps"][0];
        let condition =
            format!("{schema}.{q}orders{q}.{q}customer_id{q} = {schema}.{q}customers{q}.{q}id{q}");
        assert_eq!(step["condition"], condition, "{source}");
        let sql = paths["paths"][0]["sql"].as_str().unwrap();
        assert_eq!(
            sql,
            format!("FROM {schema}.{q}orders{q}\nJOIN {schema}.{q}customers{q} ON {condition}"),
            "{source}"
        );
        // The display fields stay unquoted.
        assert!(
            !step["from"].as_str().unwrap().contains(['"', '`']),
            "{step}"
        );
        assert!(!step["to"].as_str().unwrap().contains(['"', '`']), "{step}");
    }
}

#[tokio::test]
async fn agent_writes_stay_in_the_catalog() {
    let (_dir, store) = shop().await;
    let client = connect(store.clone()).await;

    let (err, written) = call(
        &client,
        "propose_description",
        json!({"table": "orders", "column": "placed_at", "description": "When checkout completed (UTC)", "author": "test-agent"}),
    )
    .await;
    assert!(!err, "{written}");
    assert_eq!(written["status"], "proposed");
    assert_eq!(written["ref"], "shop:main.orders.placed_at");

    let (err, _) = call(
        &client,
        "record_note",
        json!({"table": "orders", "note": "Test orders have id < 100"}),
    )
    .await;
    assert!(!err);
    let (err, _) = call(
        &client,
        "add_sample_query",
        json!({"table": "orders", "title": "Orders per day", "sql": "SELECT date(placed_at), count(*) FROM orders GROUP BY 1"}),
    )
    .await;
    assert!(!err);

    let (_, table) = call(
        &client,
        "describe_table",
        json!({"table": "shop:main.orders"}),
    )
    .await;
    assert_eq!(table["pending_proposals"][0]["author"], "agent:test-agent");
    assert!(
        table["columns"][2].get("description").is_none(),
        "a proposal is not the description"
    );
    assert_eq!(table["notes"][0]["author"], "agent");
    assert_eq!(table["sample_queries"][0]["verified"], false);

    let (_, hits) = call(&client, "search_catalog", json!({"query": "test orders"})).await;
    assert_eq!(hits[0]["ref"], "shop:main.orders");

    // Glossary written by a person, read by the agent.
    {
        let mut s = store.lock().unwrap();
        let orders = s.resolve(None, "orders").unwrap();
        s.glossary_upsert(
            "Basket size",
            "Average items per order",
            "ada",
            &[orders.id],
        )
        .unwrap();
    }
    let (_, terms) = call(&client, "glossary_lookup", json!({"term": "basket"})).await;
    assert_eq!(terms[0]["term"], "Basket size");
    assert_eq!(terms[0]["linked_objects"], json!(["shop:main.orders"]));

    let (err, message) = call(
        &client,
        "propose_description",
        json!({"table": "orders", "description": " ", "author": "x"}),
    )
    .await;
    assert!(err, "{message}");

    // An agent cannot pass itself off as a person.
    let (_, _) = call(
        &client,
        "record_note",
        json!({"table": "customers", "note": "Emails are unique", "author": "ada"}),
    )
    .await;
    let (_, customers) = call(&client, "describe_table", json!({"table": "customers"})).await;
    assert_eq!(customers["notes"][0]["author"], "agent:ada");
}

#[tokio::test]
async fn bad_requests_are_errors_not_empty_answers() {
    let (_dir, store) = shop().await;
    let client = connect(store).await;
    for args in [
        json!({"query": "customer", "source": "elsewhere"}),
        json!({"query": "  "}),
        json!({"query": "*()"}),
    ] {
        let (err, message) = call(&client, "search_catalog", args.clone()).await;
        assert!(err, "{args}: {message}");
    }
    let (err, message) = call(
        &client,
        "describe_table",
        json!({"table": &".".repeat(10_000)}),
    )
    .await;
    assert!(err, "{message}");
}

#[tokio::test]
async fn no_tool_returns_the_connection_string() {
    let (dir, store) = shop().await;
    let client = connect(store).await;
    let secret = dir.path().join("shop.db").to_string_lossy().into_owned();
    let calls = [
        ("list_databases", json!({})),
        ("search_catalog", json!({"query": "shop"})),
        ("describe_table", json!({"table": "orders"})),
        (
            "find_join_path",
            json!({"from_table": "customers", "to_table": "products"}),
        ),
        ("glossary_lookup", json!({"term": "shop"})),
        (
            "propose_description",
            json!({"table": "orders", "description": "Orders", "author": "a"}),
        ),
        (
            "record_note",
            json!({"source": "shop", "note": "Sample shop"}),
        ),
        (
            "add_sample_query",
            json!({"table": "orders", "title": "All", "sql": "SELECT * FROM orders"}),
        ),
        ("describe_table", json!({"table": "nope"})),
    ];
    for (name, args) in calls {
        let (_, reply) = call(&client, name, args).await;
        assert!(
            !reply.to_string().contains(&secret),
            "{name} returned the DSN"
        );
    }
}
