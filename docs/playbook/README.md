# schemacard wiki

schemacard is an open-source, self-hosted knowledge service for an organization's databases.
It documents their structure and meaning in its own store and serves that catalog to AI agents over MCP.

Owner: Adrian Labrador.

Last audit: 2026-12-14, after work pg-partition-locks. Contradictions: 1, 1.

## Open work

- [web-ui](works/web-ui/spec.md): a browser GUI under `serve --http` for one catalog steward. U1a, U1b, U2a, U2b, U3a, U3b, U4a, U4b, U4c, U5a, U5b and U6 are done; U4 is split in U4a, U4b, U4c ([web-ui-31](works/web-ui/decisions.md)). U5 is split in U5a (browse the glossary) and U5b (add a term) ([web-ui-40..42](works/web-ui/decisions.md)). Next: close the work with the playbook's `close`.
- find_join_path with dotted names: `find_join_path` (MCP and CLI) passes the joined `schema.table` text to `joinpath`, so tables such as (main, a.b) and (main.a, b) may be confused, as `describe_table` was before [web-ui-17](works/web-ui/decisions.md). Review finding F2 of 607bebf; not yet defined as a work.

Closed, newest first ([audit-2026-12-14-1](works/audit-2026-12-14/decisions.md)): [pg-partition-locks](works/pg-partition-locks/spec.md) (2026-12-14); [snowflake-source](works/snowflake-source/spec.md), [bigquery-source](works/bigquery-source/spec.md), [duckdb-source](works/duckdb-source/spec.md), [mysql-source](works/mysql-source/spec.md) (2026-12-12); [release-v0-3](works/release-v0-3/spec.md), [s3-source](works/s3-source/spec.md), [schemacard-v0-1](works/schemacard-v0-1/spec.md), [postgres-tls](works/postgres-tls/spec.md), [release-v0-2](works/release-v0-2/spec.md), [fix-broken-pipe](works/fix-broken-pipe/spec.md), [repo-sources](works/repo-sources/spec.md), [forge-apis](works/forge-apis/spec.md), [dbt-import](works/dbt-import/spec.md) (2026-12-11).

## Pages

- [product.md](product.md): what schemacard is, for whom, and its limits.
- [technology.md](technology.md): the stack, delivery and versioning.
- [design.md](design.md): the look and layout of the web GUI.
- [skills.md](skills.md): the skills this project uses.
- Each work has `works/<name>/spec.md` and `decisions.md`; the audits' decisions are in `works/audit-<date>/decisions.md`.
