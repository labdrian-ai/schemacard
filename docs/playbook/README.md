# schemacard wiki

schemacard is an open-source, self-hosted knowledge service for an organization's databases.
It documents their structure and meaning in its own store and serves that catalog to AI agents over MCP.

Owner: Adrian Labrador.

## Open work

- [pg-partition-locks](works/pg-partition-locks/spec.md): a PostgreSQL sync must take no lock on partitions (the CI deadlock). U1 built; review and close pending.

Closed: [snowflake-source](works/snowflake-source/spec.md), Snowflake accounts as sources over the SQL API v2 with a key-pair JWT or a programmatic access token (2026-12-12); [bigquery-source](works/bigquery-source/spec.md), BigQuery projects as sources over the REST API with a service-account key or an access token (2026-12-12); [duckdb-source](works/duckdb-source/spec.md), DuckDB files as sources behind the cargo feature `duckdb`, off in the release builds (2026-12-12); [mysql-source](works/mysql-source/spec.md), MySQL and MariaDB sources over a read-only `mysql://` URL with the MySQL client's TLS options (2026-12-12); [release-v0-3](works/release-v0-3/spec.md), v0.3.0 with repository sources, forge APIs, docs folders, dbt import and S3 (2026-12-11); [s3-source](works/s3-source/spec.md), Parquet and CSV files in S3-compatible storage as catalog tables (2026-12-11); [schemacard-v0-1](works/schemacard-v0-1/spec.md), the first release (2026-12-11); [postgres-tls](works/postgres-tls/spec.md), TLS for PostgreSQL connections (2026-12-11); [release-v0-2](works/release-v0-2/spec.md), v0.2.0 with prebuilt binaries, an image, a Homebrew tap and a demo (2026-12-11); [fix-broken-pipe](works/fix-broken-pipe/spec.md), a quiet exit when the output pipe closes (2026-12-11); [repo-sources](works/repo-sources/spec.md), code repositories, code study over MCP and evidence-backed links (2026-12-11); [forge-apis](works/forge-apis/spec.md), read-only pull requests, issues, CI runs and docs folders (2026-12-11); [dbt-import](works/dbt-import/spec.md), descriptions and join hints from dbt projects (2026-12-11).

## Pages

- [product.md](product.md): what schemacard is, for whom, and its limits.
- [technology.md](technology.md): the stack, delivery and versioning.
- [skills.md](skills.md): the skills this project uses.
- [works/schemacard-v0-1/spec.md](works/schemacard-v0-1/spec.md) and [decisions.md](works/schemacard-v0-1/decisions.md): the v0.1 work.
- [works/postgres-tls/spec.md](works/postgres-tls/spec.md) and [decisions.md](works/postgres-tls/decisions.md): TLS for PostgreSQL connections.
- [works/release-v0-2/spec.md](works/release-v0-2/spec.md) and [decisions.md](works/release-v0-2/decisions.md): the v0.2.0 release.
- [works/fix-broken-pipe/spec.md](works/fix-broken-pipe/spec.md) and [decisions.md](works/fix-broken-pipe/decisions.md): quiet exit on a closed pipe.
- [works/repo-sources/spec.md](works/repo-sources/spec.md) and [decisions.md](works/repo-sources/decisions.md): repository sources and code study.
- [works/forge-apis/spec.md](works/forge-apis/spec.md) and [decisions.md](works/forge-apis/decisions.md): forge APIs and docs folders.
- [works/dbt-import/spec.md](works/dbt-import/spec.md) and [decisions.md](works/dbt-import/decisions.md): the dbt importer.
- [works/s3-source/spec.md](works/s3-source/spec.md) and [decisions.md](works/s3-source/decisions.md): the S3 storage source.
- [works/release-v0-3/spec.md](works/release-v0-3/spec.md) and [decisions.md](works/release-v0-3/decisions.md): the v0.3.0 release.
- [works/mysql-source/spec.md](works/mysql-source/spec.md) and [decisions.md](works/mysql-source/decisions.md): MySQL and MariaDB sources.
- [works/duckdb-source/spec.md](works/duckdb-source/spec.md) and [decisions.md](works/duckdb-source/decisions.md): DuckDB file sources.
- [works/bigquery-source/spec.md](works/bigquery-source/spec.md) and [decisions.md](works/bigquery-source/decisions.md): BigQuery project sources.
- [works/snowflake-source/spec.md](works/snowflake-source/spec.md) and [decisions.md](works/snowflake-source/decisions.md): Snowflake account sources.
- [works/pg-partition-locks/spec.md](works/pg-partition-locks/spec.md) and [decisions.md](works/pg-partition-locks/decisions.md): lock-free partition reads in the PostgreSQL driver.
