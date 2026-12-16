# Spec: join-path-dotted

Type: Feature on the project's technology (Define); a bug fix.

Status: accepted ([join-path-dotted-2](decisions.md)); closed 2026-12-16.

Learned: 2026-12-16

Delivery: commit directly to main, one commit per unit.

## What and why

`find_join_path` (MCP) and `schemacard join` (CLI) pass each table to the join-path search as the joined text `schema.table`, and the search builds its graph nodes from the same joined text of each key's ends. Two different tables whose names join to the same text, such as (main, a.b) and (main.a, b), are then one node: a path may start, end or pass through the wrong table, and a key of one table is followed from the other. This is review finding F2 of 607bebf, and the same flaw [web-ui-17](../web-ui/decisions.md) removed from `describe_table`.

The search identifies a table by its separate schema and table values, never by the joined text, as [web-ui-45](../web-ui/decisions.md) requires. The callers pass the resolved tables' schema and table, not `qualified_table()`.

## Out of scope

- The text of the result is unchanged: the step `from`/`to`, the conditions and the SQL still write `schema.table`, unquoted. For a dotted name that SQL is ambiguous and not valid as written; quoting identifiers per source dialect is left as open work ([join-path-dotted-1](decisions.md)).

## Check that says it is done

- A regression test with tables (main, a.b) and (main.a, b), each with its own key to a different table: a path from each reaches only its own key's table, and no path from one starts at or passes through the other. It fails on the base commit.
- The existing join-path tests (`src/joinpath.rs`, `src/dbt.rs`) pass unchanged in what they assert.
- The checks pass: `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test`.

## Units

| Unit | What | Check | Risk | Status |
|------|------|-------|------|--------|
| U1 | Join-path search keyed by (schema, table); MCP and CLI callers pass the separate values; the regression test | The checks above | 3 | Done |
