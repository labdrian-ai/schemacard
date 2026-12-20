# Changelog

All notable changes to schemacard are listed here. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow [Semantic Versioning](https://semver.org/).

## [Unreleased]

## [0.5.0] - 2026-12-20

### Changed

- Join paths (`find_join_path` and `schemacard join`) quote every schema, table and column name in their SQL and in each step's `condition`, in the source's dialect: `"` for PostgreSQL, SQLite, DuckDB, Snowflake and S3, a backtick for MySQL, MariaDB and BigQuery. A quote inside a name is doubled (`""`, ``` `` ```), or escaped for BigQuery (`` \` `` and `\\`). For example, PostgreSQL gives `FROM "public"."customers"` then `JOIN "public"."orders" ON "public"."customers"."id" = "public"."orders"."customer_id"`. A name holding a dot, a capital letter or a reserved word is now valid as written. A Snowflake schema `DATABASE.SCHEMA` is split at its first dot into `"DATABASE"."SCHEMA"`. The steps' and the result's `from` and `to` stay plain `schema.table`. Anything that parses the old unquoted text must follow.

### Known limits

- A Snowflake database name holding a dot is split at the wrong place.
- BigQuery conditions qualify each column with its dataset (`` `dataset`.`table`.`column` ``), which GoogleSQL likely rejects; adapt the `ON` clause to the table name or an alias. This is not checked against BigQuery, and it was already the case before this version.

## [0.4.1] - 2026-12-16

### Fixed

- Join paths (`find_join_path` and `schemacard join`) identify each table by its separate schema and table, not by the joined text `schema.table`. Two tables whose names join to the same text, such as table `a.b` in schema `main` and table `b` in schema `main.a`, are no longer one node of the search, so a path never starts at, ends at or passes through the wrong one, and never follows the other table's keys. The returned steps and SQL still write `schema.table` unquoted, which stays ambiguous for such names.

## [0.4.0] - 2026-12-15

### Added

- MySQL and MariaDB sources: `schemacard source add NAME --driver mysql --dsn mysql://USER:PASSWORD@HOST[:PORT][/DATABASE]?…` catalogs tables, views, columns (full type, nullability, defaults, generated expressions), primary keys, foreign keys, row estimates and comments from `information_schema`, inside one read-only transaction. TLS takes the MySQL client's options (`ssl-mode` disabled, preferred, required, verify-ca or verify-identity; `ssl-ca` as a file or `system`; `ssl-cert` with `ssl-key`), with `verify-identity` the default when `ssl-ca` is given; a failed handshake is never retried in plaintext. Pure Rust (rustls); the release binary grows by about 3.4 MiB.
- DuckDB sources, in a binary built with the cargo feature `duckdb` (`cargo build --release --features duckdb`): `schemacard source add NAME --driver duckdb --dsn /path/to/file.duckdb` catalogs every schema's tables, views, columns (DuckDB types, nullability, defaults, generated expressions), primary keys, foreign keys, row estimates and comments. The file is opened read-only with external access and extensions off and the configuration locked. The feature compiles DuckDB 2.0.1 into the binary (about 94 MB instead of 30 MB, and minutes of build time), so the prebuilt binaries, the image and the Homebrew formula leave it out; a binary without it says how to build it.
- BigQuery sources: `schemacard source add NAME --driver bigquery --dsn bigquery://PROJECT?…` catalogs a project's datasets through the REST API (no Google SDK): tables and views of every kind, columns with GoogleSQL types including nested `RECORD` and `REPEATED` fields, descriptions, partitioning, clustering, labels, sizes, row counts and declared primary and foreign keys. Auth is a service-account key (inline in base64, or a key file read once and sealed into the store), exchanged for a token with only the `bigquery.readonly` scope, or a given access token. Only metadata `GET` requests: no query, no job, no table data.
- Snowflake sources: `schemacard source add NAME --driver snowflake --dsn snowflake://ACCOUNT?user=…` catalogs an account's databases through the SQL API v2 (no Snowflake driver): schemas as `DATABASE.SCHEMA`, tables of every type, views and materialized views, columns with types, defaults, comments and identity, row counts, bytes, clustering keys, and declared primary and foreign keys. Auth is key-pair (a JWT signed with an RSA key given inline in base64 or as a file read once and sealed into the store) or a programmatic access token. Only one plain `SELECT`, `SHOW` or `DESCRIBE` statement per request passes the client's guard; no table data is read.
- A web GUI at `/ui` under `schemacard serve --http`, beside `/mcp`, for one person who keeps the catalog: browse sources, schemas and tables and read a table; search; edit table and column descriptions and add notes (written as `annotate` and `note` write them); the review queue for description proposals, code links `L<id>` and inferred relations `R<id>`; the glossary list, term pages and adding a term. Pages are server-rendered with askama 0.16 and one embedded stylesheet, with no JavaScript, in a terminal-like look (dark, light under `prefers-color-scheme`). With a token, `/ui` asks for it in a login form and keeps a session cookie (`HttpOnly`, `SameSite=Strict`, session ids in memory); `Authorization: Bearer` stays for `/mcp` only. Every request checks `Host`, every write checks `Origin`, responses carry a Content-Security-Policy with no scripts, and a write on a page that has since changed is a 409 with nothing written. No form takes a secret, and sources, repositories and syncs stay in the CLI. Each search hit now carries its object `id`, a new field in the MCP and CLI JSON output. `describe_table` matches foreign keys by exact schema and table, so a dotted name never takes another table's keys.

### Fixed

- A PostgreSQL sync no longer locks partitions: the row estimate of a partitioned table is read by walking `pg_inherits` instead of calling `pg_partition_tree`, which held a share lock on every partition until the catalog read ended. Such a lock blocked DDL on those partitions while the sync ran, and a sync and a `DROP` could deadlock. A sync still waits while DDL holds a table with a default or a generated column, since rendering the expression takes a share lock briefly, but it holds none.

## [0.3.0] - 2026-12-11

### Added

- Code repositories: `schemacard repo add|list|test|check|clone|remove` for GitHub, Bitbucket Cloud and any Git server over HTTPS. Tokens are sealed with the existing key and never printed. `repo test` and `repo check` read the branch head without cloning; `repo check` is meant for cron and marks repositories whose branch moved as needing study. Clones are shallow, made on demand, limited to about 5 minutes and 1 GiB, swapped in only on success, and removed after 24 hours idle. Requires `git`.
- MCP tools to study code: `list_repos`, `clone_repo`, `list_repo_folder`, `read_repo_file`, `search_repo_code` and `mark_repo_studied`, with paths kept inside the clone and `.git` never read.
- Evidence-backed links: `link_code` links a file or folder to a table or column and requires evidence (a line of the current clone, a catalog table, or a note). Links are inferred until reviewed; confirmed links are never overwritten; discarded links and rejected texts come back only with new evidence. `propose_description` accepts evidence, `describe_table` lists code links, and `review` handles links by `L<id>`.
- Forge APIs, read-only: `list_pull_requests`, `read_pull_request`, `list_issues`, `read_issue`, `list_ci_runs` and `read_ci_run` for GitHub and Bitbucket Cloud repositories, with the stored token, a page of 1-50 at a time, texts cut at 16 KiB, no redirects or proxies.
- Docs folders: `schemacard repo docs NAME FOLDER` and the `set_docs_folder` tool set a folder checked on the branch; `list_docs` and `read_doc` read inside it only.
- dbt import: `schemacard dbt import --source NAME (--path DIR | --repo NAME [--folder DIR])` proposes model and column descriptions from `target/manifest.json` or the project's YAML, citing the dbt node, and stores `relationships` tests as inferred relations (store schema 4). `find_join_path` and `join` follow them and mark inferred hops; `review` confirms or discards them by `R<id>`.
- S3 sources: `schemacard source add NAME --driver s3 --dsn s3://BUCKET/PREFIX?…` catalogs the Parquet and CSV files (`.parquet`, `.csv`, `.csv.gz`, `.tsv`) under a prefix on AWS S3, MinIO, Cloudflare R2 or another S3-compatible endpoint, one table per file. Requests are GET only, signed with SigV4 (or anonymous), over HTTPS unless `allow_http=true`. Parquet schemas, row counts and statistics come from the footer alone; CSV columns, types and statistics from the first MiB, marked as a sample. Object key, format, size, last modified and ETag are stored as properties (store schema 5) that `describe` and `describe_table` show.

### Changed

- **Back up the store before upgrading.** The first time 0.3.0 opens a store, it moves the store's schema to version 5 (repositories and links, dbt relations, object properties); 0.2.0 and older versions then refuse that store. Copy the store file (and keep the key file) first if you may go back.

### Fixed

- A command whose output is cut short, such as `schemacard describe orders | head -1`, now exits quietly with status 0 instead of panicking on the broken pipe.

## [0.2.0] - 2026-12-11

### Added

- TLS for PostgreSQL connections with pure-Rust rustls: libpq's `sslmode` (`disable`, `prefer`, `require`, `verify-ca`, `verify-full`), `sslrootcert` (a PEM file or `system`), and a client certificate with `sslcert` and `sslkey`, read from key=value and URL connection strings and checked at `source add`. With `sslrootcert` and no `sslmode`, the mode is `verify-full`.
- Prebuilt binaries for linux (x86_64, aarch64), macOS (x86_64, aarch64) and windows (x86_64), with a `SHA256SUMS` file, on every GitHub release.
- A container image at `ghcr.io/labdrian-ai/schemacard` (amd64 and arm64), running as a non-root user with one volume for the store and the key.
- A Homebrew tap: `brew install labdrian-ai/tap/schemacard`.
- A demo database under `examples/` (a fictional acme shop) and a two-minute quickstart in the README.
- For contributors: a Claude Code hook that refuses multi-line `sd` replacements.

### Changed

- The crate metadata is ready for `cargo install --git` and crates.io; the package holds only the sources, the lock file, the README, the license and this changelog.

### Security

- Under `sslmode=prefer`, a failed TLS handshake is an error, never a plaintext retry; plaintext is used only when the server answers that it has no TLS. This differs from libpq on purpose.
- A client key (`sslkey`) must be a regular file; on Unix it must grant no permission to group or others (group read is allowed when root owns it), as libpq asks. Windows checks only that it is a regular file.

## [0.1.0] - 2026-12-11

### Added

- First release: a catalog of PostgreSQL and SQLite databases kept in its own SQLite store with full-text search.
- Read-only introspection of schemas, tables, views, columns, keys and foreign keys, with idempotent re-sync that keeps descriptions and flags dropped objects.
- Descriptions, a glossary, notes and sample queries; proposed descriptions reviewed by a person.
- Connection strings encrypted at rest with AES-256-GCM, with the key kept outside the store.
- MCP tools over stdio and streamable HTTP: `list_databases`, `search_catalog`, `describe_table`, `find_join_path`, `glossary_lookup`, `propose_description`, `record_note`, `add_sample_query`.

[Unreleased]: https://github.com/labdrian-ai/schemacard/compare/v0.5.0...HEAD
[0.5.0]: https://github.com/labdrian-ai/schemacard/compare/v0.4.1...v0.5.0
[0.4.1]: https://github.com/labdrian-ai/schemacard/compare/v0.4.0...v0.4.1
[0.4.0]: https://github.com/labdrian-ai/schemacard/compare/v0.3.0...v0.4.0
[0.3.0]: https://github.com/labdrian-ai/schemacard/compare/v0.2.0...v0.3.0
[0.2.0]: https://github.com/labdrian-ai/schemacard/compare/v0.1.0...v0.2.0
[0.1.0]: https://github.com/labdrian-ai/schemacard/releases/tag/v0.1.0
