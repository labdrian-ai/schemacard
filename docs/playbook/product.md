# Product

## What and for whom

schemacard is for teams whose AI agents (and people) need to understand the organization's databases without being handed credentials or free SQL access.
It connects read-only to each registered database, records its structure, keeps the meaning people and agents add (descriptions, glossary, notes, sample queries), and serves that catalog through MCP tools.

## Limits that hold across works

- Agents never run SQL against a source database through schemacard, and no tool returns a connection string ([schemacard-v0-1-4](works/schemacard-v0-1/decisions.md)).
- Agent writes are limited to catalog metadata; a description an agent proposes becomes the description only after a person approves it ([schemacard-v0-1-5](works/schemacard-v0-1/decisions.md)).
- Connection strings are encrypted at rest, with the key in a separate file outside the store ([schemacard-v0-1-3](works/schemacard-v0-1/decisions.md)).
- PostgreSQL connections take libpq's TLS options (`sslmode`, `sslrootcert`, `sslcert`, `sslkey`) with libpq's meaning, refusing what libpq would guess ([postgres-tls-1](works/postgres-tls/decisions.md), [postgres-tls-6](works/postgres-tls/decisions.md), [postgres-tls-7](works/postgres-tls/decisions.md)). The default is `verify-full` with a root certificate and `prefer` otherwise ([postgres-tls-5](works/postgres-tls/decisions.md)); `prefer` never retries a failed handshake in plaintext ([postgres-tls-13](works/postgres-tls/decisions.md)).
- No certificate path, key or connection-string secret appears in an error, log or tool output, and TLS changes nothing about the read-only, per-transaction session ([postgres-tls-3](works/postgres-tls/decisions.md)).
- Code repositories (GitHub, Bitbucket Cloud, Git over HTTPS) are read only: tokens are sealed with the same key and never returned, clones are shallow, limited and kept beside the store, and agents read them only inside the clone, never `.git` ([repo-sources-2](works/repo-sources/decisions.md), [repo-sources-7](works/repo-sources/decisions.md)).
- Pull requests, issues and CI runs of GitHub and Bitbucket Cloud repositories are read through their REST APIs with the stored token, GET only, a capped page at a time; a repository's docs folder is checked on the branch and read only inside ([forge-apis-2](works/forge-apis/decisions.md), [forge-apis-3](works/forge-apis/decisions.md), [forge-apis-4](works/forge-apis/decisions.md)).
- dbt descriptions are imported as proposals citing their dbt node, never over a confirmed description, and `relationships` tests as inferred relations that join paths follow and mark until a person confirms or discards them ([dbt-import-5](works/dbt-import/decisions.md), [dbt-import-6](works/dbt-import/decisions.md)).
- Every agent link between code and a table or column cites evidence; links stay inferred until a person reviews them, a confirmed one is never overwritten, and a discarded link or rejected text comes back only with new evidence ([repo-sources-8](works/repo-sources/decisions.md), [repo-sources-10](works/repo-sources/decisions.md)).
- Re-syncing keeps meaning attached to objects that still exist and flags dropped ones instead of deleting them ([schemacard-v0-1-6](works/schemacard-v0-1/decisions.md)).
- schemacard installs without a Rust toolchain: each release ships prebuilt binaries for linux (static musl, x86_64 and aarch64), macOS (x86_64 and aarch64) and windows x86_64 with a `SHA256SUMS` file, a multi-arch container image at `ghcr.io/labdrian-ai/schemacard` that runs as a non-root user with one `/data` volume, and a formula in the tap `labdrian-ai/homebrew-tap`; the crate is ready for crates.io but not published there ([release-v0-2-1](works/release-v0-2/decisions.md), [release-v0-2-2](works/release-v0-2/decisions.md), [release-v0-2-3](works/release-v0-2/decisions.md), [release-v0-2-4](works/release-v0-2/decisions.md), [release-v0-2-5](works/release-v0-2/decisions.md)).
- A demo database, `examples/acme.db`, and a two-minute quickstart show the product ([release-v0-2-6](works/release-v0-2/decisions.md)).
- Sample data in code, docs and tests is generic and fictional (an "acme shop" with customers, orders and products) ([schemacard-v0-1-9](works/schemacard-v0-1/decisions.md)).
