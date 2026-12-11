# Spec: schemacard-v0-1

Type: New project (Define, Technology, Skills; no Design, there is no UI).

Status: accepted ([schemacard-v0-1-14](decisions.md)).

Delivery: commit directly to main for v0.1, one commit per unit.

## What and why

The first working release of schemacard, end to end: register a database, introspect it read-only, document it, search it, and serve it to agents over MCP on stdio and streamable HTTP.
Agents get the structure and meaning of the organization's databases without credentials or SQL access ([product.md](../../product.md)).

v0.1 holds:

- Drivers for PostgreSQL and SQLite behind one small interface ([schemacard-v0-1-7](decisions.md)), each connection read-only ([schemacard-v0-1-8](decisions.md)).
- Structure: schemas, tables, views, columns (type, nullability, default), primary keys, foreign keys, cheap row estimates (Postgres `reltuples`, SQLite `sqlite_stat1`).
- Meaning: descriptions of databases, tables and columns; a glossary of terms linked to objects; notes; sample queries.
- Its own SQLite store with FTS5 over names, approved descriptions, notes, sample query titles and the glossary ([schemacard-v0-1-2](decisions.md)).
- Idempotent re-sync ([schemacard-v0-1-6](decisions.md)).
- Encrypted connection strings with an external key file ([schemacard-v0-1-3](decisions.md)).
- MCP tools: `list_databases`, `search_catalog`, `describe_table`, `find_join_path`, `glossary_lookup`, `propose_description`, `record_note`, `add_sample_query` ([schemacard-v0-1-4](decisions.md), [schemacard-v0-1-5](decisions.md)).
- CLI `schemacard`: `init`, `source add|list|remove`, `sync`, `search`, `describe`, `join`, `annotate`, `note`, `glossary add|show`, `review list|approve|reject`, `serve --stdio|--http`.

Proposed by Claude, within the brief, not decided by the owner: `source add --dsn -` reads the DSN from stdin to keep it out of shell history; `serve --http` binds loopback for `:PORT`, keeps rmcp's Host allow-list, and takes a bearer token from `--token-file` or `SCHEMACARD_HTTP_TOKEN` (never a flag value), required off loopback unless `--insecure-no-auth`; a person's `annotate` writes an approved description directly; what an agent writes is attributed as `agent:<name>`; the Postgres driver needs PostgreSQL 12+, sets nothing on the session (pooler-safe) and shows partitions as their root table; a reference has at most 8 dot-separated parts.

## Out of scope

- Other drivers (MySQL, BigQuery, ...), and any tool that runs SQL on a source.
- TLS for Postgres connections. Open: v0.1 connects without TLS, so it fits a local or private-network database only.
- Tagging a release ([schemacard-v0-1-12](decisions.md)).

## Check that says it is done

- `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test` and `cargo build --release` pass locally and in CI, with the Postgres tests running in CI against a service container.
- Smoke test: a sample SQLite shop database goes through `source add`, `sync`, `search`, and every MCP tool answers over stdio; the HTTP transport answers a tool call.
- `trysm review check` clears the chain on main; the wiki check passes.

## Units

| Unit | What | Check | Status |
|------|------|-------|--------|
| U1 | Store and crypto: catalog schema, sync apply, resolver, meaning, FTS search; AES-256-GCM key file | Unit tests in `store` and `crypto` | Done |
| U2 | SQLite driver, driver interface, sync of a source | Unit tests in `drivers::sqlite`, `drivers`, `sync` | Done |
| U3 | Postgres driver | The live tests in `src/drivers/postgres.rs` against a real Postgres (`SCHEMACARD_TEST_PG_DSN`) | Done |
| U4 | Join paths over foreign keys | Unit tests in `joinpath` | Done |
| U5 | MCP server, stdio and streamable HTTP | `tests/mcp.rs` over an in-process transport; HTTP smoke test | Done |
| U6 | CLI | Unit tests in `cli`; the end-to-end tests in `tests/cli.rs` | Done |
| U7 | README, CONTRIBUTING, CI | CI green on main | Built; Done once CI is green on main |
