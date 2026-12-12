use std::sync::Arc;

use axum::http::{Method, StatusCode};
use serde_json::json;

use super::*;
use crate::bigquery::client::tests::{Mock, client, json as answer, key_dsn, start, with_token};

/// The acme shop project: datasets `shop` (two pages of tables) and
/// `staging`.
fn shop(target: &str) -> axum::response::Response {
    let path = target.split('?').next().unwrap();
    let path = path.trim_start_matches("/bigquery/v2/projects/acme-shop");
    let body = match path {
        "/datasets" => json!({"datasets": [
            {"datasetReference": {"projectId": "acme-shop", "datasetId": "shop"}},
            {"datasetReference": {"projectId": "acme-shop", "datasetId": "staging"}},
        ]}),
        "/datasets/shop/tables" if target.contains("pageToken=2") => json!({"tables": [
            {"tableReference": {"datasetId": "shop", "tableId": "order_summary"}, "type": "VIEW"},
        ]}),
        "/datasets/shop/tables" => json!({"tables": [
            {"tableReference": {"datasetId": "shop", "tableId": "customers"}, "type": "TABLE"},
            {"tableReference": {"datasetId": "shop", "tableId": "orders"}, "type": "TABLE"},
        ], "nextPageToken": "2"}),
        "/datasets/staging/tables" => json!({"tables": [
            {"tableReference": {"datasetId": "staging", "tableId": "raw_events"}, "type": "EXTERNAL"},
            {"tableReference": {"datasetId": "staging", "tableId": "daily_totals"}, "type": "MATERIALIZED_VIEW"},
            {"tableReference": {"datasetId": "staging", "tableId": "orders_snapshot"}, "type": "SNAPSHOT"},
        ]}),
        "/datasets/shop/tables/customers" => json!({
            "type": "TABLE",
            "description": "People who bought from the acme shop",
            "numRows": "1520",
            "numBytes": "98304",
            "labels": {"owner": "sales"},
            "timePartitioning": {"type": "DAY", "field": "signed_up", "expirationMs": "7776000000"},
            "requirePartitionFilter": true,
            "clustering": {"fields": ["country"]},
            "tableConstraints": {"primaryKey": {"columns": ["id"]}},
            "schema": {"fields": [
                {"name": "id", "type": "INTEGER", "mode": "REQUIRED"},
                {"name": "email", "type": "STRING", "maxLength": "320", "description": "Login and receipts"},
                {"name": "country", "type": "STRING", "defaultValueExpression": "'AR'"},
                {"name": "signed_up", "type": "DATE"},
            ]},
        }),
        "/datasets/shop/tables/orders" => json!({
            "type": "TABLE",
            "numRows": "48210",
            "rangePartitioning": {"field": "customer_id", "range": {"start": "0", "end": "100000", "interval": "1000"}},
            "tableConstraints": {
                "primaryKey": {"columns": ["id"]},
                "foreignKeys": [
                    {"name": "orders_customer", "referencedTable": {"projectId": "acme-shop", "datasetId": "shop", "tableId": "customers"},
                     "columnReferences": [{"referencingColumn": "customer_id", "referencedColumn": "id"}]},
                    {"referencedTable": {"projectId": "acme-billing", "datasetId": "billing", "tableId": "accounts"},
                     "columnReferences": [{"referencingColumn": "account_id", "referencedColumn": "id"}]},
                ],
            },
            "schema": {"fields": [
                {"name": "id", "type": "INT64", "mode": "REQUIRED"},
                {"name": "customer_id", "type": "INTEGER"},
                {"name": "account_id", "type": "INTEGER"},
                {"name": "total", "type": "NUMERIC", "precision": "10", "scale": "2"},
                {"name": "paid", "type": "BOOLEAN"},
                {"name": "items", "type": "RECORD", "mode": "REPEATED", "description": "Order lines", "fields": [
                    {"name": "sku", "type": "STRING", "mode": "REQUIRED"},
                    {"name": "qty", "type": "INTEGER"},
                    {"name": "discount", "type": "RECORD", "fields": [
                        {"name": "code", "type": "STRING", "description": "Promo code"},
                        {"name": "rate", "type": "FLOAT"},
                    ]},
                ]},
                {"name": "tags", "type": "STRING", "mode": "REPEATED"},
                {"name": "valid", "type": "RANGE", "rangeElementType": {"type": "DATE"}},
            ]},
        }),
        "/datasets/shop/tables/order_summary" => json!({
            "type": "VIEW",
            "description": "Totals per customer",
            "view": {"query": "SELECT customer_id, SUM(total) AS total FROM shop.orders GROUP BY 1", "useLegacySql": false},
            "schema": {"fields": [
                {"name": "customer_id", "type": "INTEGER"},
                {"name": "total", "type": "NUMERIC"},
            ]},
        }),
        "/datasets/staging/tables/daily_totals" => json!({
            "type": "MATERIALIZED_VIEW",
            "numRows": "365",
            "materializedView": {"query": "SELECT DATE(ordered_at) AS day, SUM(total) AS total FROM shop.orders GROUP BY 1"},
            "schema": {"fields": [{"name": "day", "type": "DATE", "mode": "nullable"}, {"name": "total", "type": "NUMERIC"}]},
        }),
        "/datasets/staging/tables/orders_snapshot" => json!({
            "type": "SNAPSHOT",
            "numRows": "48000",
            "schema": {"fields": [{"name": "id", "type": "INTEGER", "mode": "required"}, {"name": "lines", "type": "STRING", "mode": "repeated"}]},
        }),
        "/datasets/staging/tables/raw_events" => json!({
            "type": "EXTERNAL",
            "schema": {"fields": [{"name": "payload", "type": "JSON"}]},
        }),
        _ => {
            return answer(
                StatusCode::NOT_FOUND,
                json!({"error": {"code": 404, "message": "Not found", "errors": [{"reason": "notFound"}]}}),
            );
        }
    };
    answer(StatusCode::OK, body)
}

async fn shop_mock() -> Mock {
    start(with_token(shop)).await
}

async fn sync(mock: &Mock, rest: &str, max: usize) -> Result<Snapshot> {
    let c = client(mock, &key_dsn(&mock.base, rest)).await?;
    snapshot(Arc::new(c), max).await
}

#[tokio::test]
async fn catalogs_datasets_tables_views_columns_keys_and_properties() {
    let mock = shop_mock().await;
    let snap = sync(&mock, "", MAX_TABLES).await.unwrap();
    let names: Vec<(&str, &str, TableKind)> = snap
        .tables
        .iter()
        .map(|t| (t.schema.as_str(), t.name.as_str(), t.kind))
        .collect();
    assert_eq!(
        names,
        [
            ("shop", "customers", TableKind::Table),
            ("shop", "order_summary", TableKind::View),
            ("shop", "orders", TableKind::Table),
            ("staging", "daily_totals", TableKind::View),
            ("staging", "orders_snapshot", TableKind::Table),
            ("staging", "raw_events", TableKind::Table),
        ]
    );

    // A materialized view is a view with its query and row count; modes
    // are read in any case.
    let daily = &snap.tables[3];
    assert_eq!(daily.properties["table_type"], json!("MATERIALIZED_VIEW"));
    assert!(
        daily.properties["query"]
            .as_str()
            .unwrap()
            .starts_with("SELECT DATE")
    );
    assert_eq!(daily.row_estimate, Some(365));
    assert!(daily.columns[0].nullable);
    let snapshot = &snap.tables[4];
    assert_eq!(snapshot.properties["table_type"], json!("SNAPSHOT"));
    let cols: Vec<(&str, bool)> = snapshot
        .columns
        .iter()
        .map(|c| (c.data_type.as_str(), c.nullable))
        .collect();
    assert_eq!(cols, [("INT64", false), ("ARRAY<STRING>", false)]);

    let customers = &snap.tables[0];
    assert_eq!(customers.row_estimate, Some(1520));
    assert_eq!(customers.primary_key, ["id"]);
    assert_eq!(
        serde_json::Value::Object(customers.properties.clone()),
        json!({
            "table_type": "TABLE",
            "comment": "People who bought from the acme shop",
            "num_bytes": 98304,
            "labels": {"owner": "sales"},
            "partitioning": {"type": "DAY", "field": "signed_up", "expiration_ms": 7776000000i64, "require_partition_filter": true},
            "clustering": ["country"],
        })
    );
    let cols: Vec<(&str, &str, bool, Option<&str>, i64)> = customers
        .columns
        .iter()
        .map(|c| {
            (
                c.name.as_str(),
                c.data_type.as_str(),
                c.nullable,
                c.default.as_deref(),
                c.ordinal,
            )
        })
        .collect();
    assert_eq!(
        cols,
        [
            ("id", "INT64", false, None, 1),
            ("email", "STRING(320)", true, None, 2),
            ("country", "STRING", true, Some("'AR'"), 3),
            ("signed_up", "DATE", true, None, 4),
        ]
    );
    assert_eq!(
        customers.columns[1].properties["comment"],
        json!("Login and receipts")
    );

    let orders = &snap.tables[2];
    let types: Vec<(&str, &str, bool)> = orders
        .columns
        .iter()
        .map(|c| (c.name.as_str(), c.data_type.as_str(), c.nullable))
        .collect();
    assert_eq!(
        types,
        [
            ("id", "INT64", false),
            ("customer_id", "INT64", true),
            ("account_id", "INT64", true),
            ("total", "NUMERIC(10, 2)", true),
            ("paid", "BOOL", true),
            (
                "items",
                "ARRAY<STRUCT<sku STRING, qty INT64, discount STRUCT<code STRING, rate FLOAT64>>>",
                false
            ),
            ("tags", "ARRAY<STRING>", false),
            ("valid", "RANGE<DATE>", true),
        ]
    );
    let items = &orders.columns[5].properties;
    assert_eq!(items["comment"], json!("Order lines"));
    assert_eq!(
        items["fields"],
        json!([
            {"name": "sku", "type": "STRING", "mode": "REQUIRED"},
            {"name": "qty", "type": "INT64", "mode": "NULLABLE"},
            {"name": "discount", "type": "STRUCT<code STRING, rate FLOAT64>", "mode": "NULLABLE", "fields": [
                {"name": "code", "type": "STRING", "mode": "NULLABLE", "description": "Promo code"},
                {"name": "rate", "type": "FLOAT64", "mode": "NULLABLE"},
            ]},
        ])
    );
    assert_eq!(
        orders.properties["partitioning"],
        json!({"type": "RANGE", "field": "customer_id", "start": 0, "end": 100000, "interval": 1000, "require_partition_filter": false})
    );
    assert_eq!(orders.row_estimate, Some(48210));

    // The foreign key to another project is left out.
    assert_eq!(
        snap.foreign_keys,
        [ForeignKey {
            name: "orders_customer".into(),
            from_schema: "shop".into(),
            from_table: "orders".into(),
            from_columns: vec!["customer_id".into()],
            to_schema: "shop".into(),
            to_table: "customers".into(),
            to_columns: vec!["id".into()],
        }]
    );

    let summary = &snap.tables[1];
    assert_eq!(summary.row_estimate, None);
    assert_eq!(summary.properties["table_type"], json!("VIEW"));
    assert_eq!(summary.properties["comment"], json!("Totals per customer"));
    assert!(
        summary.properties["query"]
            .as_str()
            .unwrap()
            .starts_with("SELECT customer_id")
    );

    let raw = &snap.tables[5];
    assert_eq!(raw.properties["table_type"], json!("EXTERNAL"));
    assert_eq!(raw.columns[0].data_type, "JSON");

    // Only GETs, after the one token request.
    let hits = mock.hits.lock().unwrap().clone();
    assert_eq!(hits[0].0, Method::POST);
    assert!(hits[1..].iter().all(|h| h.0 == Method::GET));
    assert_eq!(hits.iter().filter(|h| h.0 == Method::POST).count(), 1);
}

#[tokio::test]
async fn the_datasets_parameter_reads_only_those() {
    let mock = shop_mock().await;
    let snap = sync(&mock, "&datasets=staging", MAX_TABLES).await.unwrap();
    assert_eq!(snap.tables.len(), 3);
    assert!(snap.tables.iter().all(|t| t.schema == "staging"));
    let hits = mock.hits.lock().unwrap().clone();
    assert!(
        hits.iter()
            .all(|h| !h.1.starts_with("/bigquery/v2/projects/acme-shop/datasets?")),
        "{hits:?}"
    );
}

#[tokio::test]
async fn more_tables_than_the_bound_fail_the_sync() {
    let mock = shop_mock().await;
    let err = sync(&mock, "", 5).await.unwrap_err().to_string();
    assert_eq!(
        err,
        "project acme-shop holds more than the 5 tables catalogued; register fewer datasets with datasets=A,B"
    );
    // Exactly at the bound is fine.
    assert_eq!(sync(&mock, "", 6).await.unwrap().tables.len(), 6);
}

#[tokio::test]
async fn a_failed_table_read_fails_the_sync() {
    let mock = start(with_token(|target| {
        if target.ends_with("/tables/orders") {
            answer(
                StatusCode::FORBIDDEN,
                json!({"error": {"code": 403, "message": "Access Denied", "errors": [{"reason": "accessDenied"}]}}),
            )
        } else {
            shop(target)
        }
    }))
    .await;
    let err = sync(&mock, "", MAX_TABLES).await.unwrap_err().to_string();
    assert!(
        err.starts_with("access denied to table shop.orders (HTTP 403, accessDenied)"),
        "{err}"
    );
    // A dataset that is gone.
    let err = sync(&shop_mock().await, "&datasets=archive", MAX_TABLES)
        .await
        .unwrap_err()
        .to_string();
    assert!(err.starts_with("dataset archive does not exist"), "{err}");
}

#[test]
fn types_and_odd_answers() {
    let t = |v: serde_json::Value| sql_type(&v, 0).unwrap();
    assert_eq!(
        t(json!({"type": "BIGNUMERIC", "precision": "40"})),
        "BIGNUMERIC(40)"
    );
    assert_eq!(
        t(json!({"type": "BYTES", "maxLength": "16", "mode": "REPEATED"})),
        "ARRAY<BYTES(16)>"
    );
    assert_eq!(t(json!({"type": "GEOGRAPHY"})), "GEOGRAPHY");
    assert_eq!(t(json!({"type": "RECORD", "fields": []})), "STRUCT<>");

    // Deeper nesting than any BigQuery table is refused, not a stack overflow.
    let mut deep = json!({"name": "leaf", "type": "STRING"});
    for _ in 0..40 {
        deep = json!({"name": "n", "type": "RECORD", "fields": [deep]});
    }
    let table = json!({"schema": {"fields": [deep]}});
    let err = table_from("acme-shop", "shop", "deep", &table)
        .unwrap_err()
        .to_string();
    assert!(err.contains("deeper than 32"), "{err}");

    // A column without a name, and a key with no columns or no table.
    let err = table_from(
        "acme-shop",
        "shop",
        "x",
        &json!({"schema": {"fields": [{"type": "STRING"}]}}),
    )
    .unwrap_err()
    .to_string();
    assert_eq!(err, "table shop.x: column 1 has no name");
    let (table, fks) = table_from(
        "acme-shop",
        "shop",
        "x",
        &json!({"tableConstraints": {"foreignKeys": [
            {"referencedTable": {"datasetId": "shop", "tableId": "y"}},
            {"columnReferences": [{"referencingColumn": "a", "referencedColumn": "b"}]},
            {"referencedTable": {"datasetId": "shop", "tableId": "y"},
             "columnReferences": [{"referencingColumn": "a", "referencedColumn": "b"}]},
            // One pair incomplete: the whole key is left out, not shortened.
            {"referencedTable": {"datasetId": "shop", "tableId": "y"},
             "columnReferences": [{"referencingColumn": "a", "referencedColumn": "b"}, {"referencingColumn": "c"}]},
        ]}}),
    )
    .unwrap();
    assert!(table.columns.is_empty());
    assert_eq!(table.properties["table_type"], json!("TABLE"));
    assert_eq!(fks.len(), 1);
    assert_eq!(fks[0].name, "fk_x_3");

    // Missing values are refused or left out, never invented.
    let err = |v: serde_json::Value| {
        table_from(
            "acme-shop",
            "shop",
            "x",
            &json!({"schema": {"fields": [v]}}),
        )
        .unwrap_err()
        .to_string()
    };
    assert_eq!(
        err(json!({"name": "a"})),
        "table shop.x: field a has no type"
    );
    assert_eq!(
        err(json!({"name": "a", "type": "RECORD", "fields": [{"type": "STRING"}]})),
        "table shop.x: a nested field has no name"
    );
    assert_eq!(t(json!({"type": "RANGE"})), "RANGE");
    let (table, _) = table_from(
        "acme-shop",
        "shop",
        "x",
        &json!({"rangePartitioning": {"range": {"start": "0"}}}),
    )
    .unwrap();
    assert_eq!(
        table.properties["partitioning"],
        json!({"type": "RANGE", "start": 0, "require_partition_filter": false})
    );
}

#[test]
fn the_driver_is_listed_and_checks_its_url() {
    let driver = crate::drivers::by_name("bigquery").unwrap();
    assert_eq!(driver.name(), "bigquery");
    assert_eq!(
        driver
            .normalize_dsn(" bigquery://acme-shop?access_token=t ")
            .unwrap(),
        "bigquery://acme-shop?access_token=t"
    );
    assert!(driver.normalize_dsn("bigquery://acme-shop").is_err());
}

/// Runs against real BigQuery when `SCHEMACARD_TEST_BQ_DSN` names a
/// source; otherwise it passes without doing anything.
#[tokio::test]
async fn live_bigquery_when_a_source_is_given() {
    let Ok(dsn) = std::env::var("SCHEMACARD_TEST_BQ_DSN") else {
        return;
    };
    let snap = BigQueryDriver.introspect(&dsn).await.unwrap();
    for t in &snap.tables {
        assert!(!t.schema.is_empty() && !t.name.is_empty());
        assert!(t.properties.contains_key("table_type"));
    }
    eprintln!(
        "live BigQuery: {} tables and views, {} foreign keys",
        snap.tables.len(),
        snap.foreign_keys.len()
    );
}
