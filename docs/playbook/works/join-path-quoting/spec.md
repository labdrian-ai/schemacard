# Spec: join-path-quoting

Type: Feature on the project's technology (Define).

Status: accepted ([join-path-quoting-3](decisions.md)); closed 2026-12-20.

Delivery: commit directly to main, one commit per unit.

## What and why

`find_join_path` (MCP) and `schemacard join` (CLI) return each path as a ready-to-adapt `FROM ... JOIN ... ON ...` clause, and each step carries its `condition`. Both write names unquoted as `schema.table` and `schema.table.column`. For a name holding a dot, a capital letter the database folds, or a reserved word, that SQL is ambiguous or not valid as written ([join-path-dotted-1](../join-path-dotted/decisions.md)).

The path's `sql` and each step's `condition` quote every schema, table and column part in the source's dialect, always ([join-path-quoting-1](decisions.md)):

| Driver | Quote | A quote inside a name |
|--------|-------|-----------------------|
| postgres, sqlite, duckdb, snowflake, s3 | `"` | doubled: `""` (recalled, not checked) |
| mysql, mariadb | `` ` `` | doubled: ``` `` ``` (recalled, not checked) |
| bigquery | `` ` `` | escaped as in a string literal: `` \` ``, and `\` as `\\` ([GoogleSQL lexical structure](https://docs.cloud.google.com/bigquery/docs/reference/standard-sql/lexical), checked 2026-12-19) |

Snowflake stores a schema as `DATABASE.SCHEMA`. It is split at its first `.` and written `"DATABASE"."SCHEMA"` ([join-path-quoting-2](decisions.md)).

Example, postgres: `FROM "public"."customers"` then `JOIN "public"."orders" ON "public"."customers"."id" = "public"."orders"."customer_id"`.

## Out of scope

- The display fields stay unquoted: the result's `from`/`to`, each step's `from`/`to`, `describe_table` relations, and the CLI messages. They name tables for people and are not SQL.
- Quoting only when needed (bare plain identifiers, per-dialect case folding and keyword lists) was the other option ([join-path-quoting-1](decisions.md)).
- Known limit: a Snowflake database name holding a `.` is split at the wrong place and gives wrong SQL ([join-path-quoting-2](decisions.md)).
- BigQuery: the project is not added, so the SQL runs against the job's default project, as today.
- `docs/quickstart.cast` is a recording of an earlier version and is not re-recorded.

## Check that says it is done

- Unit tests of the quoting: one per quote style; a name holding the quote character (doubled for `"` and MySQL, escaped for BigQuery); a dotted table name such as (main, a.b) gives `"main"."a.b"`; a Snowflake schema `SHOP.PUBLIC` gives `"SHOP"."PUBLIC"`.
- A join-path test on a mysql or bigquery source shows backticks in `sql` and in `condition`; a sqlite one shows `"`.
- The existing join-path tests (`src/joinpath.rs`, `src/dbt.rs`, `src/drivers/duckdb/tests.rs`, `tests/`) are updated to the quoted text and pass.
- The MCP tool description of `find_join_path` says names are quoted in the source's dialect.
- The checks pass: `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test`.

## Units

| Unit | What | Check | Risk | Status |
|------|------|-------|------|--------|
| U1 | Dialect quoting of `sql` and `condition`, chosen from the source's driver; MCP and CLI callers pass it; tests and the tool description | The checks above | 3 | Done (012a8f5, 04e4e6d) |
