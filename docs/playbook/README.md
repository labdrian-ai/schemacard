# schemacard wiki

schemacard is an open-source, self-hosted knowledge service for an organization's databases.
It documents their structure and meaning in its own store and serves that catalog to AI agents over MCP.

Owner: Adrian Labrador.

Last audit: 2026-12-14, after work pg-partition-locks. Contradictions: 1, 1.

## Open work

- [web-ui](works/web-ui/spec.md): a browser GUI under `serve --http` for one catalog steward. U1a and U1b are done. Next: U2 (browse and read: the sources column, the table view, search), through the trysm chain. Open: ask the owner whether GUI sessions keep living until logout or restart ([web-ui-2](works/web-ui/decisions.md)) or get an idle timeout (review finding F2 of 54cf124); the recommendation is to keep them.

Closed, newest first ([audit-2026-12-14-1](works/audit-2026-12-14/decisions.md)): [pg-partition-locks](works/pg-partition-locks/spec.md) (2026-12-14); [snowflake-source](works/snowflake-source/spec.md), [bigquery-source](works/bigquery-source/spec.md), [duckdb-source](works/duckdb-source/spec.md), [mysql-source](works/mysql-source/spec.md) (2026-12-12); [release-v0-3](works/release-v0-3/spec.md), [s3-source](works/s3-source/spec.md), [schemacard-v0-1](works/schemacard-v0-1/spec.md), [postgres-tls](works/postgres-tls/spec.md), [release-v0-2](works/release-v0-2/spec.md), [fix-broken-pipe](works/fix-broken-pipe/spec.md), [repo-sources](works/repo-sources/spec.md), [forge-apis](works/forge-apis/spec.md), [dbt-import](works/dbt-import/spec.md) (2026-12-11).

## Pages

- [product.md](product.md): what schemacard is, for whom, and its limits.
- [technology.md](technology.md): the stack, delivery and versioning.
- [skills.md](skills.md): the skills this project uses.
- Each work has `works/<name>/spec.md` and `decisions.md`; the audits' decisions are in `works/audit-<date>/decisions.md`.
