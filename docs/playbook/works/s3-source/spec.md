# Spec: s3-source

Type: Feature that adds a technology (Define, Technology, Skills): an S3 client with its own SigV4 signer, and a Parquet footer reader.

Status: accepted ([s3-source-1](decisions.md)); closed 2026-12-11.

Learned: 2026-12-15.

Delivery: commit directly to main, one commit per unit.

## What and why

Teams keep data as Parquet and CSV files in object storage. A source with the driver `s3` catalogs the files under a bucket and an optional prefix on any S3-compatible endpoint (AWS S3, MinIO, Cloudflare R2), so agents find and describe them like database tables ([s3-source-2](decisions.md)).

- A source is one S3 URL, sealed with the key file like any connection string: bucket, prefix, endpoint, region, addressing, credentials or anonymous access, and an explicit flag for plain HTTP ([s3-source-3](decisions.md), [s3-source-4](decisions.md)).
- Strictly read-only: the driver sends only GET requests (list, and ranged object reads), signed with SigV4 or unsigned for anonymous access; TLS goes through rustls ([s3-source-2](decisions.md), [s3-source-5](decisions.md)).
- Sync lists the objects under the prefix (paginated, capped) and makes one table per `.parquet`, `.csv`, `.csv.gz` or `.tsv` file; the schema is the bucket and the table is the key relative to the prefix ([s3-source-6](decisions.md)).
- Parquet: only the footer is read, through range requests: columns, types mapped from the logical types, row count, row groups, and null counts and min/max from the statistics where the file has them ([s3-source-7](decisions.md)).
- CSV: a bounded head is read; delimiter and header are detected; types are inferred conservatively; null count, distinct count and min/max come from that sample and say so ([s3-source-8](decisions.md)).
- Object metadata (key, format, size, last modified, ETag, row count when known) and the column stats are stored as properties of the table and columns (store schema 5); `describe_table` and `describe` show them, with the sample caveat for CSV ([s3-source-9](decisions.md)).
- Re-sync is idempotent and keeps descriptions; an object that disappears is flagged dropped. An object that cannot be read stays as a table with the error as a property; a cap that is reached fails the sync with a clear error, so no object is wrongly flagged dropped ([s3-source-10](decisions.md)).

## Out of scope

- Grouping several files of one schema into one partitioned dataset; each file is its own table ([s3-source-6](decisions.md)).
- Nested Parquet columns beyond their top-level field; JSON, Avro, ORC or Delta/Iceberg tables; reading data beyond the footer or the CSV head; any write to the bucket.
- AWS credential chains (profiles, instance roles, environment variables): credentials are given in the source URL.

## Technology

| Need | Choice | Checked |
|------|--------|---------|
| S3 requests (ListObjectsV2, ranged GET) | `reqwest` already in the build (rustls, no proxies, no redirects) and a small SigV4 signer on `hmac` and `sha2`, which the build already compiles; no AWS SDK ([s3-source-5](decisions.md)) | `cargo tree`: hmac 0.13, sha2 0.11, 2026-12-11 |
| ListObjectsV2 XML | `quick-xml` 0.42 with `serialize` | `cargo info quick-xml`, 0.42.0, MSRV 1.86, 2026-12-11 |
| Parquet footer | `parquet` 60 with no default features (no Arrow, no codecs) ([s3-source-7](decisions.md)) | `cargo info parquet`, 60.2.0, MSRV 1.88, 2026-12-11 |
| CSV parsing | `csv` 1.4 | `cargo info csv`, 1.4.0, 2026-12-11 |
| `.csv.gz` | `flate2` 1 with its default pure-Rust backend | `cargo info flate2`, 1.1.11, 2026-12-11 |
| Live tests | MinIO in the CI job `s3` (`cgr.dev/chainguard/minio` pinned by digest, fixed test credentials), which also builds the static musl binary; the tests make the bucket and upload the fixtures with a test-only signed PUT ([s3-source-11](decisions.md), [s3-source-12](decisions.md)) | MinIO RELEASE.2026-12-10 locally in docker, 2026-12-11 |

## Skills

None new.

## Check that says it is done

- Unit tests: SigV4 against AWS's published examples; URL parsing and refusals; CSV inference; Parquet type mapping from fixture files written in the test; a mocked S3 server for path and virtual-hosted addressing, pagination, caps and error mapping.
- Live tests against MinIO (skipped unless `SCHEMACARD_TEST_S3_ENDPOINT` is set): sync a bucket of Parquet, CSV, gzip CSV and TSV files; describe and search them over MCP; re-sync idempotently; a removed object flagged dropped.
- The checks pass; a new CI job runs the MinIO tests; existing jobs unchanged; `trysm review check --feature s3-source` clear; CI green; binary size and build time before and after reported.

## Units

| Unit | What | Check | Risk | Status |
|------|------|-------|------|--------|
| U1 | S3 client: source URL, SigV4 signer, ListObjectsV2 with pagination, ranged GET, error mapping, GET only | Signer vectors, URL tests, mocked-server tests | 2,3 | Done |
| U2 | Store schema 5 (properties); Parquet footer and CSV inference; the `s3` driver and sync; `describe_table`/`describe` show properties | Fixture and mocked-server tests; idempotent re-sync | 1,3 | Done |
| U3 | MinIO CI job and live tests | Live tests locally against MinIO in docker; CI green | 5 | Done |
| U4 | README "S3 and compatible storage", CHANGELOG, wiki | Reading; wiki check | none | Done |
