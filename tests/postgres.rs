//! PostgreSQL driver tests. They run only when SCHEMACARD_TEST_PG_DSN names a
//! database the test may create a schema in (CI uses a service container).

use schemacard::drivers::{self, postgres};
use schemacard::model::TableKind;

fn dsn() -> Option<String> {
    std::env::var("SCHEMACARD_TEST_PG_DSN")
        .ok()
        .filter(|d| !d.is_empty())
}

async fn admin(dsn: &str) -> tokio_postgres::Client {
    let (client, conn) = tokio_postgres::connect(dsn, tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(conn);
    client
}

#[tokio::test]
async fn introspects_a_shop_schema_read_only() {
    let Some(dsn) = dsn() else {
        eprintln!("skipped: SCHEMACARD_TEST_PG_DSN is not set");
        return;
    };
    let setup = admin(&dsn).await;
    setup
        .batch_execute(
            "DROP SCHEMA IF EXISTS sc_test CASCADE;
             CREATE SCHEMA sc_test;
             CREATE TABLE sc_test.customers (id bigint PRIMARY KEY, email text NOT NULL);
             CREATE TABLE sc_test.orders (
                 id bigint PRIMARY KEY,
                 customer_id bigint NOT NULL REFERENCES sc_test.customers(id),
                 total numeric(12,2) NOT NULL DEFAULT 0
             );
             CREATE TABLE sc_test.order_lines (
                 order_id bigint REFERENCES sc_test.orders(id),
                 line_no int,
                 PRIMARY KEY (order_id, line_no)
             );
             CREATE VIEW sc_test.big_orders AS SELECT * FROM sc_test.orders WHERE total > 100;
             ANALYZE sc_test.customers;",
        )
        .await
        .unwrap();

    let driver = drivers::by_name("postgres").unwrap();
    let snapshot = driver.introspect(&dsn).await.unwrap();
    let ours: Vec<_> = snapshot
        .tables
        .iter()
        .filter(|t| t.schema == "sc_test")
        .collect();
    let names: Vec<_> = ours.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names, ["big_orders", "customers", "order_lines", "orders"]);
    assert_eq!(ours[0].kind, TableKind::View);

    let orders = ours[3];
    assert_eq!(orders.primary_key, ["id"]);
    let total = orders.columns.iter().find(|c| c.name == "total").unwrap();
    assert_eq!(total.data_type, "numeric(12,2)");
    assert!(!total.nullable);
    assert_eq!(total.default.as_deref(), Some("0"));
    assert_eq!(ours[2].primary_key, ["order_id", "line_no"]);

    let fk = snapshot
        .foreign_keys
        .iter()
        .find(|fk| fk.from_schema == "sc_test" && fk.from_table == "orders")
        .unwrap();
    assert_eq!(
        (fk.to_table.as_str(), fk.to_columns.as_slice()),
        ("customers", &["id".to_string()][..])
    );

    // The driver's session refuses writes.
    let ro = postgres::connect_read_only(&dsn).await.unwrap();
    assert!(
        ro.batch_execute("CREATE TABLE sc_test.nope (id int)")
            .await
            .is_err()
    );
    assert!(
        ro.batch_execute("INSERT INTO sc_test.customers VALUES (1, 'a@example.com')")
            .await
            .is_err()
    );

    setup
        .batch_execute("DROP SCHEMA sc_test CASCADE")
        .await
        .unwrap();
}

#[tokio::test]
async fn bad_credentials_do_not_leak_the_password() {
    let Some(dsn) = dsn() else {
        eprintln!("skipped: SCHEMACARD_TEST_PG_DSN is not set");
        return;
    };
    let mut config: tokio_postgres::Config = dsn.parse().unwrap();
    config.password("wrong-password-marker");
    config.user("no_such_user_marker");
    let bad = format!(
        "host={} port={} user=no_such_user_marker password=wrong-password-marker dbname=postgres",
        match &config.get_hosts()[0] {
            tokio_postgres::config::Host::Tcp(h) => h.clone(),
            #[allow(unreachable_patterns)]
            _ => "localhost".to_string(),
        },
        config.get_ports().first().copied().unwrap_or(5432)
    );
    let err = postgres::connect_read_only(&bad).await.unwrap_err();
    assert!(!format!("{err:#}").contains("wrong-password-marker"));
}
