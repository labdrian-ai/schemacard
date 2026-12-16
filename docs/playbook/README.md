# schemacard wiki

schemacard is an open-source, self-hosted knowledge service for an organization's databases.
It documents their structure and meaning in its own store and serves that catalog to AI agents over MCP.

Owner: Adrian Labrador.

Last audit: 2026-12-15, after work web-ui. Contradictions: 4, 4.

## Open work

- find_join_path with dotted names: `find_join_path` (MCP and CLI) passes the joined `schema.table` text to `joinpath`, so tables such as (main, a.b) and (main.a, b) may be confused, as `describe_table` was before [web-ui-17](works/web-ui/decisions.md). Review finding F2 of 607bebf; not yet defined as a work. Next: define it with the skill `define` (the owner chose it on 2026-12-16).

Closed, newest first ([audit-2026-12-14-1](works/audit-2026-12-14/decisions.md)): [release-v0-4](works/release-v0-4/spec.md) (2026-12-16); [web-ui](works/web-ui/spec.md) (2026-12-15); [pg-partition-locks](works/pg-partition-locks/spec.md) (2026-12-14); [snowflake-source](works/snowflake-source/spec.md), [bigquery-source](works/bigquery-source/spec.md), [duckdb-source](works/duckdb-source/spec.md), [mysql-source](works/mysql-source/spec.md) (2026-12-12); [release-v0-3](works/release-v0-3/spec.md), [s3-source](works/s3-source/spec.md), [schemacard-v0-1](works/schemacard-v0-1/spec.md), [postgres-tls](works/postgres-tls/spec.md), [release-v0-2](works/release-v0-2/spec.md), [fix-broken-pipe](works/fix-broken-pipe/spec.md), [repo-sources](works/repo-sources/spec.md), [forge-apis](works/forge-apis/spec.md), [dbt-import](works/dbt-import/spec.md) (2026-12-11).

## Pages

- [product.md](product.md): what schemacard is, for whom, and its limits.
- [technology.md](technology.md): the stack, delivery and versioning.
- [design.md](design.md): the look and layout of the web GUI.
- [skills.md](skills.md): the skills this project uses.
- Each work has `works/<name>/spec.md` and `decisions.md`; the audits' decisions are in `works/audit-<date>/decisions.md`.
