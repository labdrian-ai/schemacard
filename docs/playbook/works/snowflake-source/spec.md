# Spec: snowflake-source

Type: Feature on the project's technology (Define): Snowflake's SQL API v2 over the `reqwest` client schemacard already has.

Status: accepted ([snowflake-source-1](decisions.md)); closed 2026-12-12.

Learned: 2026-12-15.

Delivery: commit directly to main, one commit per unit.

## What and why

Teams keep their warehouse in Snowflake. A source with the driver `snowflake` catalogs the databases of one Snowflake account, read through the SQL API v2 with no Snowflake driver or SDK, so agents find and describe its tables and views like those of any other source ([snowflake-source-2](decisions.md)).

- A source is a URL `snowflake://ACCOUNT?user=USER&...` with an optional list of databases, a warehouse and a role, and either an RSA private key (inline, or a key file that `source add` reads once and seals into the source) or a programmatic access token, given with `--dsn` or `--dsn -` and sealed like any connection string ([snowflake-source-2](decisions.md), [snowflake-source-3](decisions.md)).
- Auth: a key signs a JWT for each sync (key-pair authentication); a token is sent as it is ([snowflake-source-3](decisions.md)).
- Read-only: the driver sends only fixed `SELECT` statements on `INFORMATION_SCHEMA` and `SHOW` statements, one per request, and refuses to send any other statement ([snowflake-source-4](decisions.md)).
- Introspection: each database's schemas as `DATABASE.SCHEMA`; tables, views and their kinds; columns with type, nullability, default and comment; comments, row counts, bytes, clustering keys; primary and foreign keys Snowflake holds (declared, not enforced) as keys and relations ([snowflake-source-5](decisions.md)).
- Errors never quote the key, the token or the URL's secrets ([snowflake-source-8](decisions.md)).

## Out of scope

- Encrypted private keys, passwords, OAuth, external browser and MFA logins.
- Table data: samples, previews, statistics; `ACCOUNT_USAGE` views.
- Stages, pipes, streams, tasks, functions, procedures, sequences, tags, policies, dynamic and Iceberg specifics beyond their table type.
- Real Snowflake in CI: no credentials exist; the live test runs only where its environment variable names a source.

## Technology

| Need | Choice | Checked |
|------|--------|---------|
| Snowflake SQL API v2 | `POST /api/v2/statements` and `GET /api/v2/statements/{handle}` (status and result partitions) over `reqwest` as for BigQuery: no redirects, no proxies, HTTPS only, timeouts and a size cap on every answer ([snowflake-source-4](decisions.md), [snowflake-source-6](decisions.md)) | https://docs.snowflake.com/en/developer-guide/sql-api/reference, .../submitting-requests, 2026-12-12 |
| Key-pair JWT | RS256 signed by rustls's aws-lc-rs key (as for BigQuery); the public key's SubjectPublicKeyInfo fingerprint with `sha2`; `flate2` for gzip result partitions ([snowflake-source-3](decisions.md), [snowflake-source-7](decisions.md)) | https://docs.snowflake.com/en/developer-guide/sql-api/authenticating, 2026-12-12 |
| Catalog | `INFORMATION_SCHEMA.TABLES` and `COLUMNS` of each database, `SHOW DATABASES`, `SHOW PRIMARY KEYS`, `SHOW IMPORTED KEYS` ([snowflake-source-5](decisions.md)) | info-schema/tables, info-schema/columns, show-primary-keys, show-databases on docs.snowflake.com, 2026-12-12; the `SHOW IMPORTED KEYS` page was not found (404), its columns are recalled |
| Tests | A local HTTP mock (axum) of the SQL API; a live test gated by `SCHEMACARD_TEST_SNOWFLAKE_DSN` ([snowflake-source-8](decisions.md)) | |

## Skills

None new.

## Check that says it is done

- Unit tests against the mock, on an acme shop account: databases and the `databases` filter, tables, views and their kinds, columns with types, defaults, comments, identity, declared keys and relations, row counts and properties; result partitions (gzip too) and a statement still running (202) then done; the JWT's header, claims (`iss` with the fingerprint, `sub`) and signature checked against the key's public half; the token type header; only `SELECT` and `SHOW` statements sent, with `MULTI_STATEMENT_COUNT` 1, and anything else refused before a request; HTTP and SQL errors (401, 403, 422, 429, a redirect, a body over the cap) reported without the key, the token or the DSN; URL parsing and its refusals; a key file read at `source add` and sealed into the source.
- `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test`; existing CI jobs unchanged; `trysm review check --feature snowflake-source` clear; CI green; binary size and clean build time recorded.

## Units

| Unit | What | Check | Risk | Status |
|------|------|-------|------|--------|
| U1 | The `snowflake` URL, the key and the token, the JWT, the SQL API client (statements, polling, partitions) and its read-only guard and errors | Unit tests against the mock | 2,3 | Done |
| U2 | The driver: databases, tables, columns, keys and properties; the live test | Unit tests against the mock | 2,3 | Done |
| U3 | README "Snowflake", CHANGELOG, wiki, size and build-time delta | Reading; wiki check | none | Done |
