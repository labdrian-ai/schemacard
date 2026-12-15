---
paths:
  - "src/drivers/**"
  - "src/s3/**"
  - "src/bigquery/**"
  - "src/snowflake/**"
---

# Source drivers

Every source driver so far got the same answers; a new one starts from them and asks only what differs ([audit-2026-12-15-9](../../docs/playbook/works/audit-2026-12-15/decisions.md)).

- Read-only: only metadata reads and bounded sample reads; refuse writes; a read-only session or transaction where the engine has one (bigquery-source-4, mysql-source-6, duckdb-source-3, snowflake-source-4, s3-source-2).
- A secret is never printed, logged, returned over MCP or echoed in an error: no key, token, JWT or URL value (schemacard-v0-1-3, repo-sources-3, s3-source-3, duckdb-source-8, bigquery-source-8, snowflake-source-8).
- Key, certificate and credential files are read once and checked at `source add`, and their content is sealed in the store (bigquery-source-3, snowflake-source-3, mysql-source-4, postgres-tls-14).
- The source URL: values are percent-decoded; an unknown parameter is refused; where a client library would guess, schemacard refuses; plain http only with `allow_http=true` (postgres-tls-7, mysql-source-3, s3-source-3, s3-source-4, snowflake-source-2).
- HTTP APIs: no vendor SDK; 10 s connect and 30 s request timeouts, no redirects, no proxy from the environment; a cap reached fails the sync and asks for a narrower scope, never a shortened catalog (bigquery-source-6, bigquery-source-7, snowflake-source-6, snowflake-source-7, s3-source-5, s3-source-10).
- TLS is pure Rust on rustls, no OpenSSL or C dependency (the static musl build must keep working); no plaintext fallback after a failed handshake (postgres-tls-2, postgres-tls-13, mysql-source-5, mysql-source-8, s3-source-2).
- A table or column comment is kept as the property `comment` (mysql-source-7, bigquery-source-5, duckdb-source-4, snowflake-source-5).
- A new driver records, in its work's decisions, the clean `cargo build --release --locked` time and binary size before and after (duckdb-source-9, bigquery-source-9, mysql-source-14, snowflake-source-9).
