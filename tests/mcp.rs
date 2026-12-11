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
            "describe_table",
            "find_join_path",
            "glossary_lookup",
            "list_databases",
            "propose_description",
            "record_note",
            "search_catalog"
        ]
    );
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
        "main.order_items.product_id = main.products.id"
    );

    let (err, message) = call(&client, "describe_table", json!({"table": "nope"})).await;
    assert!(err);
    assert!(
        message
            .as_str()
            .unwrap()
            .contains("nothing in the catalog matches")
    );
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
