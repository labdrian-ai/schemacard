# Changelog

All notable changes to schemacard are listed here. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow [Semantic Versioning](https://semver.org/).

## [Unreleased]

### Changed

- The store's schema moves to a new version the first time this version opens it; earlier versions then refuse the store. Back up the store file before upgrading if you may go back.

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

[Unreleased]: https://github.com/labdrian-ai/schemacard/compare/v0.2.0...HEAD
[0.2.0]: https://github.com/labdrian-ai/schemacard/compare/v0.1.0...v0.2.0
[0.1.0]: https://github.com/labdrian-ai/schemacard/releases/tag/v0.1.0
