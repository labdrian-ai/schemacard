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
| dbt `schema.yml` files | `serde-saphyr` 3 with only the `deserialize` feature; its default budget bounds each parse ([dbt-import-7](works/dbt-import/decisions.md)) | `cargo info serde-saphyr`, 3.0.0, 2026-12-11 |
| Forge REST APIs | `reqwest` 0.13 without default features, with `rustls` (aws-lc-rs), `http2`, `json`, `query`; no redirects, no proxies, HTTPS only ([forge-apis-5](works/forge-apis/decisions.md)) | `cargo info reqwest`, 0.13.5, 2026-12-11 |
| Code repositories | The system `git` (2.x), run isolated from all configuration and credentials, HTTPS only, in a process group of its own; `libc` 0.2 on Unix for the group kill and signal checks ([repo-sources](works/repo-sources/decisions.md)) | git 2.43 on the dev box; `libc` on crates.io, 2026-12-11 |
| CI | GitHub Actions with `dtolnay/rust-toolchain` and `Swatinem/rust-cache`; fmt, clippy `-D warnings`, test, release build; the live driver tests against PostgreSQL 13 and 17 service containers ([schemacard-v0-1-10](works/schemacard-v0-1/decisions.md)), and a `tls` job running the live TLS tests against PostgreSQL 17 with a CA made in the job by `scripts/pg-tls.sh` ([postgres-tls-4](works/postgres-tls/decisions.md)) | https://github.com/dtolnay/rust-toolchain, https://github.com/Swatinem/rust-cache, recalled, not checked; green on main, runs 48712348297 and 48812692298, 2026-12-11 |
| MSRV | `rust-version = "1.89"` in Cargo.toml (the highest among the dependencies), checked by the `msrv` CI job on Linux and Windows ([release-v0-2-3](works/release-v0-2/decisions.md)) | `cargo +1.89 check`, 2026-12-11; green in CI run 48844859980 |
| Release | `.github/workflows/release.yml`: a pushed tag `v*` builds on native GitHub runners (`ubuntu-24.04`, `ubuntu-24.04-arm`, `macos-latest`, `windows-latest`; macOS x86_64 cross-built), packages archives with `SHA256SUMS` and notes from `CHANGELOG.md`, pushes the smoke-tested image per architecture, and publishes a draft release last; `workflow_dispatch` builds and tests the same and publishes nothing ([release-v0-2-2](works/release-v0-2/decisions.md), [release-v0-2-8](works/release-v0-2/decisions.md), [release-v0-2-10](works/release-v0-2/decisions.md), [release-v0-2-11](works/release-v0-2/decisions.md)) | docker/build-push-action@v7, setup-buildx-action@v4, login-action@v4 per their docs, 2026-12-11; dispatch run 48844858922 and tag run 48845985571 green |
| Container image | Multi-stage `Dockerfile`, `rust:1-alpine` to `alpine:3`, user 10001, `/data` volume, `STOPSIGNAL SIGINT`; checked by `scripts/image-smoke.sh` ([release-v0-2-4](works/release-v0-2/decisions.md), [release-v0-2-11](works/release-v0-2/decisions.md)) | docker 29.3.1 locally, 2026-12-11 |
| Homebrew | Formula `schemacard` in the public repository `labdrian-ai/homebrew-tap`, installing the release binaries with the sha256 of `SHA256SUMS` ([release-v0-2-5](works/release-v0-2/decisions.md)) | `brew audit --strict --online`, `brew install`, `brew test` on Linux, 2026-12-11 |

Delivery default: commit directly to main, one commit per unit.

Versioning: version in Cargo.toml and `CHANGELOG.md`; an annotated tag `vX.Y.Z` on a commit with green CI, made when the owner asks, publishes the release through `release.yml` after a `workflow_dispatch` run of it passes ([release-v0-2-1](works/release-v0-2/decisions.md), [release-v0-2-8](works/release-v0-2/decisions.md)). The Homebrew formula is updated by hand from the new `SHA256SUMS`.

The Rust toolchain lives in `~/.cargo/bin`, which is not on `PATH` by default: prefix commands with `export PATH=$HOME/.cargo/bin:$PATH;`.
