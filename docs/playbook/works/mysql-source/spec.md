# Spec: mysql-source

Type: Feature that adds a technology (Define, Technology, Skills): a MySQL client.

Status: accepted ([mysql-source-1](decisions.md)); closed 2026-12-12.

Learned: 2026-12-15.

Delivery: commit directly to main, one commit per unit.

## What and why

Many teams keep their data in MySQL or MariaDB. A source with the driver `mysql` catalogs a MySQL or MariaDB server like a PostgreSQL one, so agents find and describe its tables ([mysql-source-2](decisions.md)).

- A source is one `mysql://` URL (or `mariadb://`), sealed with the key file like any connection string, given with `--dsn` or `--dsn -` ([mysql-source-3](decisions.md)).
- TLS options follow the MySQL client's `--ssl-mode`: `disabled`, `preferred`, `required`, `verify-ca`, `verify-identity`, with `ssl-ca` (a file, or `system`), `ssl-cert` and `ssl-key`. A failed handshake is never retried in plaintext ([mysql-source-4](decisions.md), [mysql-source-5](decisions.md)).
- Read-only: every catalog query runs inside one `START TRANSACTION READ ONLY`, which ends with a rollback; nothing is set on the session; only `information_schema` and `SELECT VERSION()` are read ([mysql-source-6](decisions.md)).
- Introspection from `information_schema`: schemas, tables, views, columns (type as `COLUMN_TYPE`, nullability, default, generated expression), primary keys, row estimates (`TABLE_ROWS`, for base tables), and foreign keys as relations, like PostgreSQL's. Table and column comments become the property `comment` ([mysql-source-7](decisions.md)).
- Errors never echo the URL, the password or a file path's contents.

## Out of scope

- Unix-socket connections, named pipes and shared memory.
- MySQL's `ssl-cipher`, `tls-version`, `ssl-crl` and `ssl-fips-mode` options; RSA key-file options for `caching_sha2_password` over plaintext (the client asks the server for its key).
- Triggers, routines, events, indexes other than the primary key, check constraints, partition details.
- Running any statement other than catalog reads.

## Technology

| Need | Choice | Checked |
|------|--------|---------|
| MySQL protocol | `mysql_async` 0.37 from upstream git at 0b8442eb35 (0.37.1 plus the `verify-ca` fix), without default features, with `default-rustls` (rustls on aws-lc-rs, flate2's pure-Rust backend, no OpenSSL, no native-tls) ([mysql-source-10](decisions.md)) | `cargo info mysql_async`, 0.37.1, and its source (`src/io/tls/rustls_io.rs`, `src/conn/mod.rs`), 2026-12-12 |
| URL parsing | `url` 2, already built for `reqwest` | `cargo tree`, 2026-12-12 |
| Live tests | MySQL 8.4 and MariaDB 11.4 in a CI job `mysql`, images pinned by digest; MySQL's auto-generated certificates test the TLS modes ([mysql-source-9](decisions.md)) | docker locally, 2026-12-12 |

## Skills

None new.

## Check that says it is done

- Unit tests: URL and TLS option parsing, invalid values, URL-encoded values, refusals, no secret in errors; a fake server that offers TLS and breaks the handshake gets no plaintext retry; a fake server without TLS refuses `required` and gets plaintext under `preferred`.
- Live tests in `src/drivers/mysql/tests.rs` (skipped unless `SCHEMACARD_TEST_MYSQL_DSN` is set; `SCHEMACARD_TEST_MYSQL_CA` adds the TLS checks) against MySQL 8.4 and MariaDB 11.4: introspect an acme shop schema (tables, view, columns, defaults, generated column, comments, keys, foreign keys, estimates); writes refused inside the read transaction; bad password not echoed. TLS against MySQL: `required` and `verify-ca` with the server's CA connect; `verify-identity` fails on the auto-generated certificate's name; a wrong CA fails.
- The checks pass; a CI job `mysql` runs the live tests; existing jobs unchanged; the static musl build still works; `trysm review check --feature mysql-source` clear; CI green; binary size and clean build time before and after recorded.

## Units

| Unit | What | Check | Risk | Status |
|------|------|-------|------|--------|
| U1 | `mysql` driver: URL and TLS parsing, connect without plaintext fallback, read-only introspection | Unit tests; live tests locally against MySQL and MariaDB in docker | 2,3 | Done |
| U2 | CI job `mysql` (MySQL 8.4 with TLS, MariaDB 11.4), pinned by digest | CI green | 5 | Done |
| U3 | README "MySQL and MariaDB", CHANGELOG, wiki, size and build-time delta | Reading; wiki check | none | Done |
