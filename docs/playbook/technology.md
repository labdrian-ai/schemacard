# Technology

Decided by the owner in the written brief ([schemacard-v0-1-2](works/schemacard-v0-1/decisions.md)); versions checked with `cargo search` on 2026-12-11.

| Need | Choice | Checked |
|------|--------|---------|
| Language and build | Rust, edition 2024, one binary `schemacard`, cargo | rustc 1.100.1 on the dev box |
| MCP server, stdio and streamable HTTP | `rmcp` 3.13 (official Rust SDK), features server, transport-io, transport-streamable-http-server, macros; HTTP served by `axum` 0.8 | https://crates.io/crates/rmcp, https://github.com/modelcontextprotocol/rust-sdk, 2026-12-11 |
| Catalog store with full-text search | `rusqlite` 0.44 with `bundled` (SQLite with FTS5, no system library) | https://crates.io/crates/rusqlite, 2026-12-11 |
| PostgreSQL driver | `tokio-postgres` 0.7; TLS through `tokio-postgres-rustls` and `rustls` ([postgres-tls-2](works/postgres-tls/decisions.md), [postgres-tls-10](works/postgres-tls/decisions.md)) | https://crates.io/crates/tokio-postgres, 2026-12-11 |
| Credential encryption | `aes-gcm` 0.11, AES-256-GCM | https://crates.io/crates/aes-gcm, 2026-12-11 |
| CLI | `clap` 4 (derive, env) | https://crates.io/crates/clap, 2026-12-11 |
| CI | GitHub Actions with `dtolnay/rust-toolchain` and `Swatinem/rust-cache`; fmt, clippy `-D warnings`, test, release build; the live driver tests against PostgreSQL 13 and 17 service containers ([schemacard-v0-1-10](works/schemacard-v0-1/decisions.md)), and a `tls` job running the live TLS tests against PostgreSQL 17 with a CA made in the job by `scripts/pg-tls.sh` ([postgres-tls-4](works/postgres-tls/decisions.md)) | https://github.com/dtolnay/rust-toolchain, https://github.com/Swatinem/rust-cache, recalled, not checked; green on main, runs 48712348297 and 48812692298, 2026-12-11 |

Delivery default: commit directly to main, one commit per unit.

Versioning: version in Cargo.toml; tag v0.1.0 only when the owner asks.

The Rust toolchain lives in `~/.cargo/bin`, which is not on `PATH` by default: prefix commands with `export PATH=$HOME/.cargo/bin:$PATH;`.
