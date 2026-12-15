# Spec: postgres-tls

Type: Feature that adds a technology (Define, Technology, Skills).

Status: accepted ([postgres-tls-9](decisions.md)).

Learned: 2026-12-15.

Delivery: commit directly to main, one commit per unit.

## What and why

v0.1 connects to PostgreSQL in plaintext, so it fits only a database on a trusted network. This work encrypts the connection and verifies the server the way libpq users already know ([postgres-tls-1](decisions.md)), with pure-Rust TLS so the one-binary story holds ([postgres-tls-2](decisions.md)).

- `sslmode` `disable`, `prefer`, `require`, `verify-ca`, `verify-full`; `sslrootcert` (a PEM file, or `system`); `sslcert` and `sslkey` for a client certificate. They are read from the registered connection string, key=value or URL (percent-encoded parameters included), and checked at `source add`.
- The default and what each mode verifies follow [postgres-tls-5](decisions.md) and [postgres-tls-6](decisions.md); what is refused follows [postgres-tls-7](decisions.md).
- Nothing changes about the read-only transaction, the session or the encrypted DSN; no certificate path or key content reaches logs, errors shown to agents, or MCP output ([postgres-tls-3](decisions.md)).

## Out of scope

- libpq environment variables (`PGSSLMODE`, ...) and service files: schemacard reads only the registered connection string, as in v0.1.
- Certificate revocation lists, encrypted private keys (`sslpassword`), and TLS for the HTTP server (a reverse proxy stays the answer there).
- Tagging or releasing a version: the owner decides v0.2.0 later.

## Technology

Checked with `cargo search`, `cargo info` and the published crate source on 2026-12-11 ([postgres-tls-10](decisions.md), which replaces postgres-tls-8):

| Need | Choice | Checked |
|------|--------|---------|
| TLS for tokio-postgres | `tokio-postgres-rustls` 0.14 (`MakeRustlsConnect::new(ClientConfig)`, channel binding included) | https://crates.io/crates/tokio-postgres-rustls, source 0.14.0 |
| TLS library | `rustls` 0.23 with `aws_lc_rs` (post-quantum hybrid key exchange preferred), `std`, `tls12`, `logging`; `rcgen` 0.14 for test certificates only | https://crates.io/crates/rustls, source 0.23.48 (`WebPkiServerVerifier::builder_with_provider`, `CertificateError::NotValidForName[Context]`) |
| Platform roots for `sslrootcert=system` | `rustls-native-certs` 0.8 | https://crates.io/crates/rustls-native-certs |
| PEM files | `rustls-pki-types` 1.16 `PemObject` | https://crates.io/crates/rustls-pki-types, source 1.16.0 |

tokio-postgres 0.7.19 itself understands only `sslmode` `disable`/`prefer`/`require` and rejects any other TLS option, so schemacard takes the TLS options out of the connection string, keeps the rest for tokio-postgres, and enforces verification in the rustls configuration.

## Skills

None new: the work uses the skills listed in [skills.md](../../skills.md).

## Check that says it is done

- `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test` and `cargo build --release` pass locally and in CI; the PostgreSQL 13 and 17 jobs stay green, and a TLS job passes the live TLS tests ([postgres-tls-4](decisions.md)).
- The README explains each mode with an example, the default and its trade-off, `sslrootcert` and the client certificate, and no page still lists TLS as missing.
- `trysm review check --feature postgres-tls` is clear before each push; the wiki check passes.

## Units

| Unit | What | Check | Risk | Status |
|------|------|-------|------|--------|
| U1 | The project `CLAUDE.md` line on multi-line replacements | Reading it; exempt from review | none | Done |
| U2 | TLS options: take `sslmode`, `sslrootcert`, `sslcert`, `sslkey` out of key=value and URL connection strings; defaults, refusals, errors that never quote the input | Unit tests, including invalid values, percent-encoded parameters and quoting | 2 | Done |
| U3 | rustls connector: verifiers for each mode, roots and client certificate, used by `connect` and checked at `source add` | Unit tests of the configuration built for each mode and of certificate loading errors; the existing live tests | 2 | Done |
| U4 | Live TLS tests and the CI TLS job, with a script that makes the CA and certificates and starts PostgreSQL with `ssl=on` | require, verify-full, verify-full on a wrong host name, verify-ca and verify-full with an untrusted CA, client certificate; green in CI | 2,5 | Done |
| U5 | README and wiki: TLS configuration, the default, no "no TLS" gap | Reading against the code; exempt from review | none | Done |
