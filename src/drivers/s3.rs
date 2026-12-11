//! The `s3` driver: Parquet and CSV files in S3-compatible storage as
//! tables.
//!
//! A sync lists the objects under the source's bucket and prefix and makes
//! one table per `.parquet`, `.csv`, `.csv.gz` or `.tsv` file. The schema
//! is the bucket name and the table name is the object key relative to the
//! prefix, unchanged. Parquet columns come from the file's footer; CSV
//! columns from the first [`csv::MAX_HEAD`] bytes. A file that cannot be
//! read stays a table, with no columns and its error as a property.

use std::sync::Arc;

use anyhow::{Result, anyhow, bail};
use serde_json::json;
use tokio::sync::Semaphore;
use tokio::task::JoinSet;

use super::{BoxFuture, Driver};
use crate::model::{Column, Properties, Snapshot, Table, TableKind};
use crate::s3::{ObjectInfo, S3Client, S3Config, csv, parquet};

/// The most objects listed under a prefix.
pub const MAX_OBJECTS: usize = 10_000;
/// The most files catalogued as tables.
pub const MAX_TABLES: usize = 1_000;
/// The most columns read from one file.
pub const MAX_COLUMNS: usize = 1_000;
/// Files read at the same time.
const PARALLEL_READS: usize = 8;

pub struct S3Driver;

impl Driver for S3Driver {
    fn name(&self) -> &'static str {
        "s3"
    }

    fn introspect<'a>(&'a self, dsn: &'a str) -> BoxFuture<'a, Result<Snapshot>> {
        Box::pin(async move {
            let client = S3Client::new(S3Config::parse(dsn)?)?;
            snapshot(Arc::new(client)).await
        })
    }

    /// Checks the URL before it is stored; it is kept as written.
    fn normalize_dsn(&self, dsn: &str) -> Result<String> {
        S3Config::parse(dsn)?;
        Ok(dsn.trim().to_string())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Parquet,
    Csv,
    CsvGz,
    Tsv,
}

impl Format {
    /// The format of a key, from its extension (any case).
    pub fn of(key: &str) -> Option<Format> {
        let key = key.to_ascii_lowercase();
        if key.ends_with(".parquet") {
            Some(Format::Parquet)
        } else if key.ends_with(".csv.gz") {
            Some(Format::CsvGz)
        } else if key.ends_with(".csv") {
            Some(Format::Csv)
        } else if key.ends_with(".tsv") {
            Some(Format::Tsv)
        } else {
            None
        }
    }

    fn name(self) -> &'static str {
        match self {
            Format::Parquet => "parquet",
            Format::Csv => "csv",
            Format::CsvGz => "csv.gz",
            Format::Tsv => "tsv",
        }
    }
}

/// Lists the prefix and reads every file of a known format.
pub async fn snapshot(client: Arc<S3Client>) -> Result<Snapshot> {
    let prefix = client.config().prefix.clone();
    let objects = client.list(MAX_OBJECTS).await?;
    let files: Vec<(ObjectInfo, Format)> = objects
        .into_iter()
        .filter(|o| !o.key.ends_with('/'))
        .filter_map(|o| Format::of(&o.key).map(|f| (o, f)))
        .collect();
    if files.len() > MAX_TABLES {
        bail!(
            "{} holds {} Parquet and CSV files, more than the {MAX_TABLES} catalogued; register a narrower prefix",
            client.location(),
            files.len()
        );
    }

    struct AbortOnDrop(tokio::task::AbortHandle);
    impl Drop for AbortOnDrop {
        fn drop(&mut self) {
            self.0.abort();
        }
    }

    let permits = Arc::new(Semaphore::new(PARALLEL_READS));
    let mut reads = JoinSet::new();
    for (object, format) in files {
        let client = Arc::clone(&client);
        let permits = Arc::clone(&permits);
        reads.spawn(async move {
            let _permit = permits.acquire_owned().await;
            // A read of its own, so a panic (in the Parquet decoder, say)
            // marks this file unreadable instead of failing the sync.
            // The guard aborts it when this task is aborted (a cancelled
            // sync drops the JoinSet), so no read outlives the sync.
            let one = object.clone();
            let inner = tokio::spawn(async move { read_file(&client, &one, format).await });
            let _abort = AbortOnDrop(inner.abort_handle());
            let read = match inner.await {
                Ok(read) => read,
                Err(e) if e.is_panic() => Err(anyhow!(
                    "the file could not be read: the reader failed on it"
                )),
                Err(e) => Err(anyhow!("the file could not be read: {e}")),
            };
            (object, format, read)
        });
    }
    let bucket = client.config().bucket.clone();
    let mut tables = Vec::new();
    while let Some(done) = reads.join_next().await {
        let (object, format, read) = done?;
        let name = object
            .key
            .strip_prefix(&prefix)
            .unwrap_or(&object.key)
            .to_string();
        let mut properties = Properties::new();
        properties.insert("object_key".into(), json!(object.key));
        properties.insert("format".into(), json!(format.name()));
        properties.insert("size".into(), json!(object.size));
        if !object.last_modified.is_empty() {
            properties.insert("last_modified".into(), json!(object.last_modified));
        }
        if !object.etag.is_empty() {
            properties.insert("etag".into(), json!(object.etag));
        }
        let (columns, row_estimate) = match read {
            Ok(file) => {
                properties.extend(file.properties);
                (file.columns, file.row_count)
            }
            // A request that failed (network, throttling, credentials, a
            // file changed or gone) says nothing about the file: recording
            // it would drop the table's columns, so the sync fails instead.
            Err(e) if e.downcast_ref::<Fetch>().is_some() => {
                return Err(e.context(format!("reading {:?}", object.key)));
            }
            Err(e) => {
                tracing::warn!("{}: {e:#}", object.key);
                properties.insert("error".into(), json!(format!("{e:#}")));
                (Vec::new(), None)
            }
        };
        tables.push(Table {
            schema: bucket.clone(),
            name,
            kind: TableKind::Table,
            columns,
            primary_key: Vec::new(),
            row_estimate,
            properties,
        });
    }
    tables.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(Snapshot {
        tables,
        foreign_keys: Vec::new(),
    })
}

/// A read error that came from the request, not from the file's bytes. It
/// shows as the error it wraps.
#[derive(Debug)]
struct Fetch(anyhow::Error);

impl std::fmt::Display for Fetch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:#}", self.0)
    }
}

impl std::error::Error for Fetch {}

fn fetch(e: anyhow::Error) -> anyhow::Error {
    anyhow::Error::new(Fetch(e))
}

fn changed() -> anyhow::Error {
    fetch(anyhow!("the object changed while it was read; sync again"))
}

#[derive(Debug)]
struct FileRead {
    columns: Vec<Column>,
    row_count: Option<i64>,
    properties: Properties,
}

async fn read_file(client: &S3Client, object: &ObjectInfo, format: Format) -> Result<FileRead> {
    // The client refuses such a key every time (an HTTP client would
    // resolve the segments into another object): a fact of the file, so it
    // is checked here, outside the request errors that fail the sync.
    if object.key.split('/').any(|s| s == "." || s == "..") {
        bail!("the object key has '.' or '..' segments, which cannot be requested as written");
    }
    match format {
        Format::Parquet => read_parquet(client, object, parquet::FIRST_READ).await,
        _ => read_csv(client, object, format).await,
    }
}

async fn read_parquet(
    client: &S3Client,
    object: &ObjectInfo,
    first_read: usize,
) -> Result<FileRead> {
    // PAR1, the metadata, its length and PAR1 again.
    let size = object.size;
    if size < 12 {
        bail!("the file is too small to be Parquet ({size} bytes)");
    }
    let first = first_read.min(size as usize);
    let end = client
        .get_range(&object.key, size - first as u64, first)
        .await
        .map_err(fetch)?;
    if end.len() != first {
        return Err(changed());
    }
    let len = parquet::metadata_len(&end)?;
    if len as u64 + parquet::TAIL as u64 + 4 > size {
        bail!("the Parquet footer length is larger than the file");
    }
    let metadata = if len + parquet::TAIL <= end.len() {
        end[end.len() - parquet::TAIL - len..end.len() - parquet::TAIL].to_vec()
    } else {
        let start = size - (len + parquet::TAIL) as u64;
        let bytes = client
            .get_range(&object.key, start, len)
            .await
            .map_err(fetch)?;
        if bytes.len() != len {
            return Err(changed());
        }
        bytes
    };
    let file = parquet::read_metadata(&metadata, MAX_COLUMNS)?;
    let mut properties = Properties::new();
    properties.insert("row_count".into(), json!(file.row_count));
    properties.insert("row_groups".into(), json!(file.row_groups));
    if let Some(by) = file.created_by {
        properties.insert("created_by".into(), json!(by));
    }
    properties.insert(
        "stats".into(),
        json!("row count and column statistics from the Parquet footer"),
    );
    Ok(FileRead {
        columns: file.columns,
        row_count: Some(file.row_count),
        properties,
    })
}

async fn read_csv(client: &S3Client, object: &ObjectInfo, format: Format) -> Result<FileRead> {
    let want = csv::MAX_HEAD.min(object.size as usize);
    let head = client
        .get_range(&object.key, 0, want)
        .await
        .map_err(fetch)?;
    let cut = (head.len() as u64) < object.size;
    let file = csv::infer(
        &head,
        cut,
        format == Format::CsvGz,
        format == Format::Tsv,
        MAX_COLUMNS,
    )?;
    let mut properties = Properties::new();
    properties.insert("delimiter".into(), json!(file.delimiter.to_string()));
    properties.insert("header".into(), json!(file.header));
    properties.insert("sampled_rows".into(), json!(file.sampled_rows));
    properties.insert(
        "stats".into(),
        json!(if file.whole_file {
            format!(
                "column types and statistics from a sample: the whole file, {} rows",
                file.sampled_rows
            )
        } else {
            format!(
                "column types and statistics from a sample: the first {} rows only, not the whole file",
                file.sampled_rows
            )
        }),
    );
    Ok(FileRead {
        columns: file.columns,
        row_count: file.whole_file.then_some(file.sampled_rows as i64),
        properties,
    })
}

#[cfg(test)]
pub mod tests {
    use std::collections::BTreeMap;
    use std::sync::Mutex;

    use axum::http::{HeaderMap, StatusCode, Uri};
    use axum::response::{IntoResponse, Response};

    use super::*;

    /// A tiny S3 for tests: one bucket `lake`, path-style, a single page
    /// of listing, ranged GETs. Objects can be changed while it runs.
    #[derive(Clone, Default)]
    pub struct Bucket(pub Arc<Mutex<BTreeMap<String, Vec<u8>>>>);

    async fn serve(bucket: Bucket, uri: Uri, headers: HeaderMap) -> Response {
        let path = uri
            .path()
            .trim_start_matches("/lake")
            .trim_start_matches('/');
        let objects = bucket.0.lock().unwrap().clone();
        if path.is_empty() {
            let prefix = uri
                .query()
                .unwrap_or("")
                .split('&')
                .find_map(|p| p.strip_prefix("prefix="))
                .unwrap_or("")
                .replace("%2F", "/");
            let contents: String = objects
                .iter()
                .filter(|(k, _)| k.starts_with(&prefix))
                .map(|(k, v)| {
                    format!(
                        "<Contents><Key>{k}</Key><LastModified>2026-12-01T10:00:00.000Z</LastModified><ETag>\"e{}\"</ETag><Size>{}</Size></Contents>",
                        v.len(),
                        v.len()
                    )
                })
                .collect();
            return format!(
                "<ListBucketResult>{contents}<IsTruncated>false</IsTruncated></ListBucketResult>"
            )
            .into_response();
        }
        let key = path.replace("%20", " ");
        // A key with "denied" in it can be listed but not read.
        if key.contains("denied") {
            return (
                StatusCode::FORBIDDEN,
                "<Error><Code>AccessDenied</Code></Error>",
            )
                .into_response();
        }
        let Some(data) = objects.get(&key) else {
            return (
                StatusCode::NOT_FOUND,
                "<Error><Code>NoSuchKey</Code></Error>",
            )
                .into_response();
        };
        let range = headers["range"]
            .to_str()
            .unwrap()
            .trim_start_matches("bytes=");
        let (a, b) = range.split_once('-').unwrap();
        let a: usize = a.parse().unwrap();
        let b = b.parse::<usize>().unwrap().min(data.len() - 1);
        let mut r = (StatusCode::PARTIAL_CONTENT, data[a..=b].to_vec()).into_response();
        r.headers_mut().insert(
            "content-range",
            format!("bytes {a}-{b}/{}", data.len()).parse().unwrap(),
        );
        r
    }

    /// Starts the test S3 and returns its source URL with `prefix`.
    pub async fn start(bucket: Bucket, prefix: &str) -> String {
        let app = axum::Router::new().fallback(move |u: Uri, h: HeaderMap| {
            let b = bucket.clone();
            async move { serve(b, u, h).await }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        format!(
            "s3://lake/{prefix}?endpoint=http://127.0.0.1:{}&allow_http=true&access_key_id=AKID&secret_access_key=SECRET",
            addr.port()
        )
    }

    pub fn shop_bucket() -> Bucket {
        let bucket = Bucket::default();
        let mut objects = bucket.0.lock().unwrap();
        objects.insert(
            "shop/order_items.parquet".into(),
            parquet::tests::order_items(),
        );
        objects.insert(
            "shop/customers.csv".into(),
            b"id,email,signed_up\n1,ana@acme.test,2026-01-05\n2,,2026-03-09\n".to_vec(),
        );
        objects.insert(
            "shop/products.tsv".into(),
            b"sku\tprice\nA-1\t9.5\n".to_vec(),
        );
        objects.insert("shop/broken.parquet".into(), b"not parquet at all".to_vec());
        objects.insert("shop/readme.txt".into(), b"hello".to_vec());
        objects.insert("shop/archive/".into(), Vec::new());
        objects.insert("other/elsewhere.csv".into(), b"a\n1\n".to_vec());
        drop(objects);
        bucket
    }

    #[tokio::test]
    async fn catalogs_each_file_under_the_prefix() {
        let dsn = start(shop_bucket(), "shop").await;
        let snap = S3Driver.introspect(&dsn).await.unwrap();
        let names: Vec<&str> = snap.tables.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "broken.parquet",
                "customers.csv",
                "order_items.parquet",
                "products.tsv"
            ]
        );
        assert!(snap.tables.iter().all(|t| t.schema == "lake"));

        let items = &snap.tables[2];
        assert_eq!(items.row_estimate, Some(3));
        assert_eq!(items.columns.len(), 12);
        assert_eq!(
            items.properties["object_key"],
            json!("shop/order_items.parquet")
        );
        assert_eq!(items.properties["format"], json!("parquet"));
        assert_eq!(items.properties["row_groups"], json!(2));
        assert!(items.properties["etag"].as_str().unwrap().starts_with('e'));

        let customers = &snap.tables[1];
        assert_eq!(customers.columns[2].data_type, "date");
        assert_eq!(customers.row_estimate, Some(2));
        assert!(
            customers.properties["stats"]
                .as_str()
                .unwrap()
                .contains("sample")
        );
        assert_eq!(customers.columns[1].properties["null_count"], json!(1));

        assert_eq!(snap.tables[3].columns[1].data_type, "float");

        let broken = &snap.tables[0];
        assert!(broken.columns.is_empty());
        assert!(
            broken.properties["error"]
                .as_str()
                .unwrap()
                .contains("not a Parquet file")
        );
    }

    #[tokio::test]
    async fn a_failed_request_fails_the_sync_instead_of_dropping_columns() {
        let bucket = shop_bucket();
        bucket
            .0
            .lock()
            .unwrap()
            .insert("shop/denied.csv".into(), b"a\n1\n".to_vec());
        bucket
            .0
            .lock()
            .unwrap()
            .insert("shop/a/../dots.csv".into(), b"a\n1\n".to_vec());
        let dsn = start(bucket.clone(), "shop").await;
        let err = S3Driver.introspect(&dsn).await.unwrap_err();
        let err = format!("{err:#}");
        assert!(
            err.contains("denied.csv") && err.contains("access denied"),
            "{err}"
        );

        // A key the client can never request is that file's error only.
        bucket.0.lock().unwrap().remove("shop/denied.csv");
        let snap = S3Driver.introspect(&dsn).await.unwrap();
        let dots = snap
            .tables
            .iter()
            .find(|t| t.name == "a/../dots.csv")
            .unwrap();
        assert!(dots.columns.is_empty());
        assert!(
            dots.properties["error"]
                .as_str()
                .unwrap()
                .contains("segments")
        );
    }

    #[tokio::test]
    async fn a_footer_longer_than_the_first_read_takes_a_second() {
        let bucket = Bucket::default();
        let file = parquet::tests::order_items();
        let size = file.len() as u64;
        bucket.0.lock().unwrap().insert("big.parquet".into(), file);
        let dsn = start(bucket, "").await;
        let client = S3Client::new(S3Config::parse(&dsn).unwrap()).unwrap();
        let object = ObjectInfo {
            key: "big.parquet".into(),
            size,
            last_modified: String::new(),
            etag: String::new(),
        };
        for first_read in [16, parquet::FIRST_READ] {
            let read = read_parquet(&client, &object, first_read).await.unwrap();
            assert_eq!(read.row_count, Some(3));
            assert_eq!(read.columns.len(), 12);
        }
        // A listing that says the object is larger than it is.
        let longer = ObjectInfo {
            size: size + 3,
            ..object
        };
        let err = read_parquet(&client, &longer, 64)
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("changed"), "{err}");
    }

    #[test]
    fn formats_and_urls() {
        assert_eq!(Format::of("a/B.PARQUET"), Some(Format::Parquet));
        assert_eq!(Format::of("x.csv.gz"), Some(Format::CsvGz));
        assert_eq!(Format::of("x.tsv"), Some(Format::Tsv));
        assert_eq!(Format::of("x.json"), None);
        assert_eq!(
            S3Driver
                .normalize_dsn(" s3://lake?anonymous=true ")
                .unwrap(),
            "s3://lake?anonymous=true"
        );
        assert!(S3Driver.normalize_dsn("s3://lake").is_err());
    }
}
