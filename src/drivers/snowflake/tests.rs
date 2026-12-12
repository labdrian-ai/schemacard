use std::sync::Arc;

use axum::http::{Method, StatusCode};
use serde_json::json;

use super::*;
use crate::snowflake::client::tests::{Mock, client, json_answer, key_dsn, result, start};

const TABLES: &[&str] = &[
    "TABLE_SCHEMA",
    "TABLE_NAME",
    "TABLE_TYPE",
    "ROW_COUNT",
    "BYTES",
    "CLUSTERING_KEY",
    "IS_TRANSIENT",
    "COMMENT",
];
const COLUMNS: &[&str] = &[
    "TABLE_SCHEMA",
    "TABLE_NAME",
    "COLUMN_NAME",
    "ORDINAL_POSITION",
    "COLUMN_DEFAULT",
    "IS_NULLABLE",
    "DATA_TYPE",
    "CHARACTER_MAXIMUM_LENGTH",
    "NUMERIC_PRECISION",
    "NUMERIC_SCALE",
    "IS_IDENTITY",
    "COMMENT",
];
const PRIMARY: &[&str] = &[
    "created_on",
    "database_name",
    "schema_name",
    "table_name",
    "column_name",
    "key_sequence",
    "comment",
    "constraint_name",
];
const IMPORTED: &[&str] = &[
    "created_on",
    "pk_database_name",
    "pk_schema_name",
    "pk_table_name",
    "pk_column_name",
    "fk_database_name",
    "fk_schema_name",
    "fk_table_name",
    "fk_column_name",
    "key_sequence",
    "update_rule",
    "delete_rule",
    "fk_name",
    "pk_name",
];

/// The acme shop account: databases `SHOP` and `STAGING` (and Snowflake's
/// own `SNOWFLAKE`, which is left out).
fn shop(statement: &str) -> axum::response::Response {
    if statement == "SHOW DATABASES" {
        return result(
            &["created_on", "name", "kind"],
            json!([
                ["t", "SHOP", "STANDARD"],
                ["t", "SNOWFLAKE", "APPLICATION"],
                ["t", "STAGING", "STANDARD"]
            ]),
        );
    }
    if statement.contains("\"GONE\"") {
        return json_answer(
            StatusCode::UNPROCESSABLE_ENTITY,
            json!({"code": "002003", "sqlState": "02000", "message": "does not exist or not authorized"}),
        );
    }
    let shop = statement.contains("\"SHOP\"");
    if statement.contains("INFORMATION_SCHEMA.TABLES") {
        return result(
            TABLES,
            if shop {
                json!([
                    [
                        "PUBLIC",
                        "CUSTOMERS",
                        "BASE TABLE",
                        "1520",
                        "98304",
                        "LINEAR(COUNTRY)",
                        "NO",
                        "People who bought from the acme shop"
                    ],
                    [
                        "PUBLIC",
                        "ORDERS",
                        "BASE TABLE",
                        "48210",
                        "1048576",
                        null,
                        "NO",
                        null
                    ],
                    [
                        "PUBLIC",
                        "ORDER_SUMMARY",
                        "VIEW",
                        null,
                        null,
                        null,
                        "NO",
                        "Totals per customer"
                    ],
                ])
            } else {
                json!([
                    [
                        "RAW",
                        "DAILY_TOTALS",
                        "MATERIALIZED VIEW",
                        "365",
                        "4096",
                        null,
                        "NO",
                        null
                    ],
                    [
                        "RAW",
                        "EVENTS",
                        "EXTERNAL TABLE",
                        null,
                        null,
                        null,
                        "NO",
                        null
                    ],
                    ["RAW", "LOAD_TMP", "BASE TABLE", "0", "0", null, "YES", ""],
                ])
            },
        );
    }
    if statement.contains("INFORMATION_SCHEMA.COLUMNS") {
        return result(
            COLUMNS,
            if shop {
                json!([
                    [
                        "PUBLIC",
                        "CUSTOMERS",
                        "ID",
                        "1",
                        null,
                        "NO",
                        "NUMBER",
                        null,
                        "38",
                        "0",
                        "YES",
                        null
                    ],
                    [
                        "PUBLIC",
                        "CUSTOMERS",
                        "EMAIL",
                        "2",
                        null,
                        "YES",
                        "TEXT",
                        "320",
                        null,
                        null,
                        "NO",
                        "Login and receipts"
                    ],
                    [
                        "PUBLIC",
                        "CUSTOMERS",
                        "COUNTRY",
                        "3",
                        "'AR'",
                        "YES",
                        "TEXT",
                        "2",
                        null,
                        null,
                        "NO",
                        null
                    ],
                    [
                        "PUBLIC", "ORDERS", "TOTAL", "3", null, "YES", "NUMBER", null, "10", "2",
                        "NO", null
                    ],
                    [
                        "PUBLIC", "ORDERS", "ID", "1", null, "NO", "NUMBER", null, "38", "0", "NO",
                        null
                    ],
                    [
                        "PUBLIC",
                        "ORDERS",
                        "CUSTOMER_ID",
                        "2",
                        null,
                        "NO",
                        "NUMBER",
                        null,
                        "38",
                        "0",
                        "NO",
                        null
                    ],
                    [
                        "PUBLIC",
                        "ORDERS",
                        "PLACED_AT",
                        "4",
                        "CURRENT_TIMESTAMP()",
                        "YES",
                        "TIMESTAMP_NTZ",
                        null,
                        null,
                        null,
                        "NO",
                        null
                    ],
                    [
                        "PUBLIC",
                        "ORDER_SUMMARY",
                        "CUSTOMER_ID",
                        "1",
                        null,
                        "YES",
                        "NUMBER",
                        null,
                        "38",
                        "0",
                        "NO",
                        null
                    ],
                    [
                        "PUBLIC", "GONE", "X", "1", null, "YES", "TEXT", "1", null, null, "NO",
                        null
                    ],
                ])
            } else {
                json!([[
                    "RAW", "EVENTS", "PAYLOAD", "1", null, "YES", "VARIANT", null, null, null,
                    "NO", null
                ]])
            },
        );
    }
    if statement.starts_with("SHOW PRIMARY KEYS") {
        return result(
            PRIMARY,
            if shop {
                json!([
                    [
                        "t",
                        "SHOP",
                        "PUBLIC",
                        "CUSTOMERS",
                        "ID",
                        "1",
                        null,
                        "PK_CUSTOMERS"
                    ],
                    [
                        "t",
                        "SHOP",
                        "PUBLIC",
                        "ORDERS",
                        "CUSTOMER_ID",
                        "2",
                        null,
                        "PK_ORDERS"
                    ],
                    [
                        "t",
                        "SHOP",
                        "PUBLIC",
                        "ORDERS",
                        "ID",
                        "1",
                        null,
                        "PK_ORDERS"
                    ],
                ])
            } else {
                json!([])
            },
        );
    }
    if statement.starts_with("SHOW IMPORTED KEYS") {
        if !shop {
            // Columns the driver does not know: its keys are left out.
            return result(&["created_on", "something"], json!([["t", "x"]]));
        }
        return result(
            IMPORTED,
            json!([
                [
                    "t",
                    "SHOP",
                    "PUBLIC",
                    "CUSTOMERS",
                    "ID",
                    "SHOP",
                    "PUBLIC",
                    "ORDERS",
                    "CUSTOMER_ID",
                    "1",
                    "NO ACTION",
                    "NO ACTION",
                    "ORDERS_CUSTOMER",
                    "PK_CUSTOMERS"
                ],
                [
                    "t",
                    "ARCHIVE",
                    "OLD",
                    "ACCOUNTS",
                    "ID",
                    "SHOP",
                    "PUBLIC",
                    "ORDERS",
                    "ID",
                    "1",
                    "NO ACTION",
                    "NO ACTION",
                    "ORDERS_ARCHIVE",
                    "PK_ACCOUNTS"
                ],
            ]),
        );
    }
    json_answer(
        StatusCode::UNPROCESSABLE_ENTITY,
        json!({"code": "002003", "sqlState": "02000", "message": "does not exist or not authorized"}),
    )
}

async fn shop_mock() -> Mock {
    start(Arc::new(|_, _, statement| shop(statement))).await
}

#[tokio::test]
async fn catalogs_databases_tables_views_columns_keys_and_properties() {
    let mock = shop_mock().await;
    let c = client(&key_dsn(&mock.base, "&warehouse=WH"));
    let snap = snapshot(&c, MAX_TABLES).await.unwrap();
    let names: Vec<(&str, &str, TableKind)> = snap
        .tables
        .iter()
        .map(|t| (t.schema.as_str(), t.name.as_str(), t.kind))
        .collect();
    assert_eq!(
        names,
        [
            ("SHOP.PUBLIC", "CUSTOMERS", TableKind::Table),
            ("SHOP.PUBLIC", "ORDERS", TableKind::Table),
            ("SHOP.PUBLIC", "ORDER_SUMMARY", TableKind::View),
            ("STAGING.RAW", "DAILY_TOTALS", TableKind::View),
            ("STAGING.RAW", "EVENTS", TableKind::Table),
            ("STAGING.RAW", "LOAD_TMP", TableKind::Table),
        ]
    );

    let customers = &snap.tables[0];
    assert_eq!(customers.row_estimate, Some(1520));
    assert_eq!(customers.primary_key, ["ID"]);
    assert_eq!(
        serde_json::Value::Object(customers.properties.clone()),
        json!({
            "table_type": "BASE TABLE",
            "comment": "People who bought from the acme shop",
            "bytes": 98304,
            "clustering_key": "LINEAR(COUNTRY)",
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
            ("ID", "NUMBER(38,0)", false, None, 1),
            ("EMAIL", "VARCHAR(320)", true, None, 2),
            ("COUNTRY", "VARCHAR(2)", true, Some("'AR'"), 3),
        ]
    );
    assert_eq!(customers.columns[0].properties["identity"], json!(true));
    assert_eq!(
        customers.columns[1].properties["comment"],
        json!("Login and receipts")
    );

    // Columns in ordinal order, a composite key in key order.
    let orders = &snap.tables[1];
    let cols: Vec<&str> = orders.columns.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(cols, ["ID", "CUSTOMER_ID", "TOTAL", "PLACED_AT"]);
    assert_eq!(orders.columns[2].data_type, "NUMBER(10,2)");
    assert_eq!(orders.columns[3].data_type, "TIMESTAMP_NTZ");
    assert_eq!(orders.primary_key, ["ID", "CUSTOMER_ID"]);
    assert!(!orders.properties.contains_key("comment"));

    let summary = &snap.tables[2];
    assert_eq!(summary.row_estimate, None);
    assert_eq!(summary.properties["comment"], json!("Totals per customer"));

    let daily = &snap.tables[3];
    assert_eq!(daily.properties["table_type"], json!("MATERIALIZED VIEW"));
    assert_eq!(daily.row_estimate, Some(365));
    assert_eq!(snap.tables[4].columns[0].data_type, "VARIANT");
    assert_eq!(
        snap.tables[4].properties["table_type"],
        json!("EXTERNAL TABLE")
    );
    assert_eq!(snap.tables[5].properties["is_transient"], json!(true));
    assert!(!snap.tables[5].properties.contains_key("comment"));

    // The key into ARCHIVE, which is not read, is left out; STAGING's
    // unknown columns give no keys.
    assert_eq!(
        snap.foreign_keys,
        [ForeignKey {
            name: "ORDERS_CUSTOMER".into(),
            from_schema: "SHOP.PUBLIC".into(),
            from_table: "ORDERS".into(),
            from_columns: vec!["CUSTOMER_ID".into()],
            to_schema: "SHOP.PUBLIC".into(),
            to_table: "CUSTOMERS".into(),
            to_columns: vec!["ID".into()],
        }]
    );

    // Only SELECT and SHOW statements, each a POST with the warehouse.
    let hits = mock.hits.lock().unwrap().clone();
    assert_eq!(hits.len(), 9);
    for (method, target, _, body) in &hits {
        assert_eq!(
            (method, target.as_str()),
            (&Method::POST, "/api/v2/statements?async=true")
        );
        let s = body["statement"].as_str().unwrap();
        assert!(s.starts_with("SELECT ") || s.starts_with("SHOW "), "{s}");
        assert_eq!(body["warehouse"], json!("WH"));
    }
}

#[tokio::test]
async fn the_databases_parameter_reads_only_those_and_quotes_them() {
    let mock = start(Arc::new(|_, _, statement| {
        if statement.contains("\"Odd \"\"Name\"\"\"") {
            return result(TABLES, json!([]));
        }
        shop(statement)
    }))
    .await;
    let c = client(&key_dsn(&mock.base, "&databases=STAGING,Odd%20%22Name%22"));
    let snap = snapshot(&c, MAX_TABLES).await.unwrap();
    assert!(snap.tables.iter().all(|t| t.schema == "STAGING.RAW"));
    let hits = mock.hits.lock().unwrap().clone();
    assert!(hits.iter().all(|h| h.3["statement"] != "SHOW DATABASES"));
    assert!(hits.iter().any(|h| {
        h.3["statement"]
            .as_str()
            .unwrap()
            .contains("FROM \"Odd \"\"Name\"\"\".INFORMATION_SCHEMA.TABLES")
    }));
}

#[tokio::test]
async fn more_tables_than_the_bound_and_failed_statements_fail_the_sync() {
    let mock = shop_mock().await;
    let c = client(&key_dsn(&mock.base, ""));
    let err = snapshot(&c, 5).await.unwrap_err().to_string();
    assert_eq!(
        err,
        "the account holds more than the 5 tables catalogued per source; list fewer databases with databases=A,B"
    );
    assert_eq!(snapshot(&c, 6).await.unwrap().tables.len(), 6);

    let c = client(&key_dsn(&mock.base, "&databases=GONE"));
    let err = snapshot(&c, MAX_TABLES).await.unwrap_err().to_string();
    assert!(
        err.starts_with(
            "Snowflake could not run the statement for the tables of database GONE (HTTP 422"
        ),
        "{err}"
    );
}

#[tokio::test]
async fn one_database_over_the_bound_gets_the_same_advice() {
    let mock = shop_mock().await;
    let c = client(&key_dsn(&mock.base, "&databases=SHOP"));
    let err = snapshot(&c, 1).await.unwrap_err().to_string();
    assert_eq!(
        err,
        "the account holds more than the 1 tables catalogued per source; list fewer databases with databases=A,B"
    );
}

/// The acme shop with keys that cannot be kept whole: a composite foreign
/// key with a row missing a value, an unnamed key, a key to a table not
/// catalogued, and a primary key with a row missing its position.
fn broken_keys(statement: &str) -> axum::response::Response {
    let in_shop = statement.contains("\"SHOP\"");
    if in_shop && statement.starts_with("SHOW IMPORTED KEYS") {
        return result(
            IMPORTED,
            json!([
                [
                    "t",
                    "SHOP",
                    "PUBLIC",
                    "CUSTOMERS",
                    "ID",
                    "SHOP",
                    "PUBLIC",
                    "ORDERS",
                    "CUSTOMER_ID",
                    "1",
                    "NO ACTION",
                    "NO ACTION",
                    "ORDERS_CUSTOMER",
                    "PK_CUSTOMERS"
                ],
                [
                    "t",
                    "SHOP",
                    "PUBLIC",
                    "CUSTOMERS",
                    null,
                    "SHOP",
                    "PUBLIC",
                    "ORDERS",
                    "TOTAL",
                    "2",
                    "NO ACTION",
                    "NO ACTION",
                    "ORDERS_CUSTOMER",
                    "PK_CUSTOMERS"
                ],
                [
                    "t",
                    "SHOP",
                    "PUBLIC",
                    "CUSTOMERS",
                    "ID",
                    "SHOP",
                    "PUBLIC",
                    "ORDER_SUMMARY",
                    "CUSTOMER_ID",
                    "1",
                    "NO ACTION",
                    "NO ACTION",
                    "",
                    "PK_CUSTOMERS"
                ],
                [
                    "t",
                    "SHOP",
                    "PUBLIC",
                    "HIDDEN",
                    "ID",
                    "SHOP",
                    "PUBLIC",
                    "ORDERS",
                    "ID",
                    "1",
                    "NO ACTION",
                    "NO ACTION",
                    "ORDERS_HIDDEN",
                    "PK_HIDDEN"
                ],
                [
                    "t",
                    "SHOP",
                    "PUBLIC",
                    "ORDERS",
                    "ID",
                    "SHOP",
                    "PUBLIC",
                    "ORDERS",
                    "ID",
                    "1",
                    "NO ACTION",
                    "NO ACTION",
                    "ORDERS_SELF",
                    "PK_ORDERS"
                ],
            ]),
        );
    }
    if in_shop && statement.starts_with("SHOW PRIMARY KEYS") {
        return result(
            PRIMARY,
            json!([
                [
                    "t",
                    "SHOP",
                    "PUBLIC",
                    "CUSTOMERS",
                    "ID",
                    "1",
                    null,
                    "PK_CUSTOMERS"
                ],
                [
                    "t",
                    "SHOP",
                    "PUBLIC",
                    "ORDERS",
                    "ID",
                    "1",
                    null,
                    "PK_ORDERS"
                ],
                [
                    "t",
                    "SHOP",
                    "PUBLIC",
                    "ORDERS",
                    "CUSTOMER_ID",
                    "two",
                    null,
                    "PK_ORDERS"
                ],
            ]),
        );
    }
    shop(statement)
}

#[tokio::test]
async fn keys_that_cannot_be_kept_whole_are_left_out_whole() {
    let mock = start(Arc::new(|_, _, statement| broken_keys(statement))).await;
    let c = client(&key_dsn(&mock.base, "&databases=SHOP"));
    let snap = snapshot(&c, MAX_TABLES).await.unwrap();
    assert_eq!(snap.tables[0].primary_key, ["ID"]);
    assert!(snap.tables[1].primary_key.is_empty(), "a partial key");
    let names: Vec<&str> = snap.foreign_keys.iter().map(|f| f.name.as_str()).collect();
    assert_eq!(names, ["ORDERS_SELF"]);
}

#[tokio::test]
async fn names_that_collide_through_a_dot_fail_the_sync() {
    let mock = start(Arc::new(|_, _, statement| {
        if statement.contains("INFORMATION_SCHEMA.TABLES") {
            // Database "A" with schema "B.C" and database "A.B" with schema "C".
            let schema = if statement.contains("\"A.B\"") {
                "C"
            } else {
                "B.C"
            };
            return result(
                TABLES,
                json!([[schema, "T", "BASE TABLE", null, null, null, "NO", null]]),
            );
        }
        if statement.contains("INFORMATION_SCHEMA.COLUMNS") {
            return result(COLUMNS, json!([]));
        }
        result(PRIMARY, json!([]))
    }))
    .await;
    let c = client(&key_dsn(&mock.base, "&databases=A,A.B"));
    let err = snapshot(&c, MAX_TABLES).await.unwrap_err().to_string();
    assert!(
        err.starts_with("two tables are both named A.B.C.T"),
        "{err}"
    );
}

#[test]
fn types() {
    assert_eq!(
        sql_type("TEXT", Some("16777216"), None, None),
        "VARCHAR(16777216)"
    );
    assert_eq!(sql_type("BINARY", Some("8"), None, None), "BINARY(8)");
    assert_eq!(sql_type("NUMBER", None, Some("10"), None), "NUMBER(10)");
    assert_eq!(sql_type("FLOAT", None, Some("53"), None), "FLOAT");
    assert_eq!(sql_type("ARRAY", None, None, None), "ARRAY");
}

#[test]
fn the_driver_is_listed_and_checks_its_url() {
    let driver = crate::drivers::by_name("snowflake").unwrap();
    assert_eq!(driver.name(), "snowflake");
    assert_eq!(
        driver
            .normalize_dsn(" snowflake://acme?user=u&token=t ")
            .unwrap(),
        "snowflake://acme?user=u&token=t"
    );
    assert!(driver.normalize_dsn("snowflake://acme?user=u").is_err());
}

/// Runs against real Snowflake when `SCHEMACARD_TEST_SNOWFLAKE_DSN` names a
/// source; otherwise it passes without doing anything.
#[tokio::test]
async fn live_snowflake_when_a_source_is_given() {
    let Ok(dsn) = std::env::var("SCHEMACARD_TEST_SNOWFLAKE_DSN") else {
        return;
    };
    let snap = SnowflakeDriver.introspect(&dsn).await.unwrap();
    for t in &snap.tables {
        assert!(t.schema.contains('.') && !t.name.is_empty());
        assert!(t.properties.contains_key("table_type"));
    }
    eprintln!(
        "live Snowflake: {} tables and views, {} foreign keys",
        snap.tables.len(),
        snap.foreign_keys.len()
    );
}
