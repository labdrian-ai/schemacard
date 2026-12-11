//! Live tests of the s3 driver against an S3-compatible server (MinIO in
//! CI). They run when SCHEMACARD_TEST_S3_ENDPOINT, _ACCESS_KEY and
//! _SECRET_KEY are set, and fail instead of skipping when
//! SCHEMACARD_TEST_S3_REQUIRED is set (as in CI).
//!
//! The driver only reads. To have something to read, each test makes its
//! own bucket and uploads the fixtures with a signed PUT (and removes one
//! with a signed DELETE) that lives here, in the test code alone. The
//! buckets (`sc-live-<nanoseconds>`) are left behind: CI's MinIO keeps its
//! data in memory; against a lasting server, remove them by hand.

use std::sync::{Arc, Mutex};

use rmcp::model::CallToolRequestParams;
use rmcp::service::RunningService;
use rmcp::{RoleClient, ServiceExt};
use schemacard::crypto::Cipher;
use schemacard::mcp::CatalogServer;
use schemacard::s3::sigv4::{self, Credentials, Request};
use schemacard::store::Store;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

struct Server {
    endpoint: String,
    creds: Credentials,
}

fn server() -> Option<Server> {
    let set = |name: &str| std::env::var(name).ok().filter(|v| !v.trim().is_empty());
    match (
        set("SCHEMACARD_TEST_S3_ENDPOINT"),
        set("SCHEMACARD_TEST_S3_ACCESS_KEY"),
        set("SCHEMACARD_TEST_S3_SECRET_KEY"),
    ) {
        (Some(endpoint), Some(id), Some(secret)) => Some(Server {
            endpoint: endpoint.trim_end_matches('/').to_string(),
            creds: Credentials {
                access_key_id: id,
                secret_access_key: secret,
                session_token: None,
            },
        }),
        _ if set("SCHEMACARD_TEST_S3_REQUIRED").is_some_and(|v| v != "0") => {
            panic!("SCHEMACARD_TEST_S3_ENDPOINT, _ACCESS_KEY and _SECRET_KEY must be set")
        }
        _ => {
            eprintln!(
                "skipped: SCHEMACARD_TEST_S3_ENDPOINT, _ACCESS_KEY or _SECRET_KEY is not set"
            );
            None
        }
    }
}

impl Server {
    /// A signed write, path-style, for test setup only.
    async fn send(&self, method: &str, path: &str, body: Vec<u8>) {
        let url = reqwest::Url::parse(&format!("{}{path}", self.endpoint)).unwrap();
        let host = match url.port() {
            Some(p) => format!("{}:{p}", url.host_str().unwrap()),
            None => url.host_str().unwrap().to_string(),
        };
        let hash = sigv4::hex(&Sha256::digest(&body));
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let signed = sigv4::sign(
            Request {
                method,
                canonical_uri: url.path(),
                query: &[],
                headers: vec![
                    ("host".into(), host),
                    ("x-amz-content-sha256".into(), hash.clone()),
                ],
                payload_hash: &hash,
            },
            &self.creds,
            "us-east-1",
            "s3",
            &sigv4::amz_date(now),
        );
        let mut req = reqwest::Client::new()
            .request(method.parse().unwrap(), url)
            .header("x-amz-content-sha256", hash)
            .body(body);
        for (k, v) in signed {
            req = req.header(k, v);
        }
        let resp = req.send().await.unwrap();
        let status = resp.status();
        assert!(
            status.is_success(),
            "{method} {path}: {status} {}",
            resp.text().await.unwrap_or_default()
        );
    }

    async fn put(&self, bucket: &str, key: &str, body: Vec<u8>) {
        let path = format!("/{bucket}/{}", sigv4::uri_encode(key, false));
        self.send("PUT", &path, body).await;
    }

    /// A fresh bucket with the acme shop files under `shop/`.
    async fn shop_bucket(&self) -> String {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let bucket = format!("sc-live-{nanos}");
        self.send("PUT", &format!("/{bucket}"), Vec::new()).await;
        self.put(&bucket, "shop/order_items.parquet", order_items())
            .await;
        self.put(
            &bucket,
            "shop/customers.csv",
            b"id,email,signed_up\n1,ana@acme.test,2026-01-05\n2,,2026-03-09\n".to_vec(),
        )
        .await;
        self.put(&bucket, "shop/archive/2025/orders.csv.gz", orders_gz())
            .await;
        self.put(
            &bucket,
            "shop/products.tsv",
            b"sku\tprice\nA-1\t9.5\n".to_vec(),
        )
        .await;
        self.put(
            &bucket,
            "shop/gift cards.csv",
            b"code;amount\nX1;25\n".to_vec(),
        )
        .await;
        self.put(&bucket, "shop/readme.txt", b"not a table".to_vec())
            .await;
        self.put(&bucket, "other/elsewhere.csv", b"a\n1\n".to_vec())
            .await;
        bucket
    }

    fn dsn(&self, bucket: &str, prefix: &str, secret: Option<&str>) -> String {
        let http = if self.endpoint.starts_with("http://") {
            "&allow_http=true"
        } else {
            ""
        };
        let secret = secret.unwrap_or(&self.creds.secret_access_key);
        format!(
            "s3://{bucket}/{prefix}?endpoint={}{http}&access_key_id={}&secret_access_key={}",
            self.endpoint,
            self.creds.access_key_id,
            sigv4::uri_encode(secret, true)
        )
    }
}

fn order_items() -> Vec<u8> {
    use parquet::data_type::{ByteArray, ByteArrayType, Int64Type};
    use parquet::file::properties::WriterProperties;
    use parquet::file::writer::SerializedFileWriter;
    use parquet::schema::parser::parse_message_type;

    let schema = parse_message_type(
        "message order_items { required int64 order_id; optional binary sku (STRING); }",
    )
    .unwrap();
    let mut out = Vec::new();
    let mut writer = SerializedFileWriter::new(
        &mut out,
        Arc::new(schema),
        Arc::new(WriterProperties::builder().build()),
    )
    .unwrap();
    let mut rg = writer.next_row_group().unwrap();
    let mut col = rg.next_column().unwrap().unwrap();
    col.typed::<Int64Type>()
        .write_batch(&[10, 11, 12], None, None)
        .unwrap();
    col.close().unwrap();
    let mut col = rg.next_column().unwrap().unwrap();
    col.typed::<ByteArrayType>()
        .write_batch(
            &[ByteArray::from("A-1"), ByteArray::from("B-2")],
            Some(&[1, 0, 1]),
            None,
        )
        .unwrap();
    col.close().unwrap();
    rg.close().unwrap();
    writer.close().unwrap();
    out
}

fn orders_gz() -> Vec<u8> {
    use std::io::Write;
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    gz.write_all(b"id,customer_id,placed_at\n1,1,2025-06-01T10:00:00\n2,2,2025-06-02T11:00:00\n")
        .unwrap();
    gz.finish().unwrap()
}

async fn store_with(dsn: &str) -> (Arc<Mutex<Store>>, Cipher) {
    let cipher = Cipher::from_key(&[7u8; 32]);
    let mut store = Store::open_in_memory().unwrap();
    let sealed = cipher.seal("lake", dsn.as_bytes()).unwrap();
    store.add_source("lake", "s3", &sealed).unwrap();
    (Arc::new(Mutex::new(store)), cipher)
}

async fn connect(store: Arc<Mutex<Store>>) -> RunningService<RoleClient, ()> {
    let (server_io, client_io) = tokio::io::duplex(64 * 1024);
    tokio::spawn(async move {
        let server = CatalogServer::new(store).serve(server_io).await.unwrap();
        let _ = server.waiting().await;
    });
    ().serve(client_io).await.unwrap()
}

async fn call(client: &RunningService<RoleClient, ()>, name: &'static str, args: Value) -> Value {
    let params = CallToolRequestParams::new(name).with_arguments(args.as_object().unwrap().clone());
    let result = client.call_tool(params).await.unwrap();
    let text = result.content[0].as_text().unwrap().text.clone();
    assert!(!result.is_error.unwrap_or(false), "{name}: {text}");
    serde_json::from_str(&text).unwrap()
}

#[tokio::test]
async fn syncs_a_bucket_and_serves_it_over_mcp() {
    let Some(s3) = server() else { return };
    let bucket = s3.shop_bucket().await;
    let dsn = s3.dsn(&bucket, "shop", None);
    let (store, cipher) = store_with(&dsn).await;

    let first = schemacard::sync::sync_source(&store, &cipher, "lake")
        .await
        .unwrap();
    assert_eq!((first.tables, first.unreadable), (5, 0), "{first:?}");
    let again = schemacard::sync::sync_source(&store, &cipher, "lake")
        .await
        .unwrap();
    assert_eq!((again.added, again.dropped, again.restored), (0, 0, 0));

    let client = connect(store.clone()).await;
    let dbs = call(&client, "list_databases", json!({})).await;
    assert_eq!(dbs[0]["driver"], "s3");
    assert_eq!(dbs[0]["tables"], 5);

    let items = call(
        &client,
        "describe_table",
        json!({"table": "order_items.parquet"}),
    )
    .await;
    assert_eq!(items["ref"], format!("lake:{bucket}.order_items.parquet"));
    assert_eq!(items["row_estimate"], 3);
    assert_eq!(
        items["properties"]["object_key"],
        "shop/order_items.parquet"
    );
    assert_eq!(items["properties"]["format"], "parquet");
    assert!(items["properties"]["size"].as_u64().unwrap() > 0);
    assert_eq!(items["columns"][0]["data_type"], "bigint");
    assert_eq!(items["columns"][0]["properties"]["min"], 10);
    assert_eq!(items["columns"][1]["properties"]["null_count"], 1);

    let customers = call(&client, "describe_table", json!({"table": "customers.csv"})).await;
    assert_eq!(customers["columns"][2]["data_type"], "date");
    assert!(
        customers["properties"]["stats"]
            .as_str()
            .unwrap()
            .contains("sample")
    );

    let orders = call(
        &client,
        "describe_table",
        json!({"table": "archive/2025/orders.csv.gz"}),
    )
    .await;
    assert_eq!(orders["properties"]["format"], "csv.gz");
    assert_eq!(orders["columns"][2]["data_type"], "timestamp");

    let gift = call(
        &client,
        "describe_table",
        json!({"table": "gift cards.csv"}),
    )
    .await;
    assert_eq!(gift["columns"][1]["data_type"], "integer");
    assert_eq!(gift["properties"]["delimiter"], ";");

    let products = call(&client, "describe_table", json!({"table": "products.tsv"})).await;
    assert_eq!(products["properties"]["format"], "tsv");
    assert_eq!(products["properties"]["delimiter"], "\t");
    assert_eq!(products["columns"][0]["name"], "sku");
    assert_eq!(products["columns"][1]["data_type"], "float");

    let hits = call(&client, "search_catalog", json!({"query": "order_items"})).await;
    assert!(
        hits.as_array()
            .unwrap()
            .iter()
            .any(|h| h["ref"] == format!("lake:{bucket}.order_items.parquet")),
        "{hits}"
    );
    let everything = format!("{dbs}{items}{customers}{orders}{gift}{hits}");
    assert!(!everything.contains(&s3.creds.secret_access_key));

    // A file removed from the bucket is flagged dropped at the next sync.
    s3.send(
        "DELETE",
        &format!("/{bucket}/shop/products.tsv"),
        Vec::new(),
    )
    .await;
    let third = schemacard::sync::sync_source(&store, &cipher, "lake")
        .await
        .unwrap();
    assert_eq!((third.tables, third.dropped), (4, 3));
    let gone = call(&client, "describe_table", json!({"table": "products.tsv"})).await;
    assert_eq!(gone["dropped"], true);
    let kept = call(&client, "describe_table", json!({"table": "customers.csv"})).await;
    assert!(kept.get("dropped").is_none_or(|d| d == false));
}

#[tokio::test]
async fn wrong_credentials_and_missing_buckets_say_so() {
    let Some(s3) = server() else { return };
    let bucket = s3.shop_bucket().await;

    let (store, cipher) = store_with(&s3.dsn(&bucket, "", Some("not-the-secret"))).await;
    let err = schemacard::sync::sync_source(&store, &cipher, "lake")
        .await
        .unwrap_err();
    let err = format!("{err:#}");
    assert!(err.contains("rejected the credentials"), "{err}");
    assert!(!err.contains("not-the-secret"));

    let (store, cipher) = store_with(&s3.dsn("sc-live-missing", "", None)).await;
    let err = schemacard::sync::sync_source(&store, &cipher, "lake")
        .await
        .unwrap_err();
    assert!(format!("{err:#}").contains("does not exist"), "{err:#}");

    // Anonymous access to a private bucket is denied.
    let http = if s3.endpoint.starts_with("http://") {
        "&allow_http=true"
    } else {
        ""
    };
    let anon = format!(
        "s3://{bucket}?endpoint={}{http}&anonymous=true",
        s3.endpoint
    );
    let (store, cipher) = store_with(&anon).await;
    let err = schemacard::sync::sync_source(&store, &cipher, "lake")
        .await
        .unwrap_err();
    assert!(format!("{err:#}").contains("access denied"), "{err:#}");
}
