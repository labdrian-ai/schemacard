# Spec: release-v0-4

Type: Feature on the project's technology (Define); it releases what is on main with the release tooling of [release-v0-2](../release-v0-2/spec.md), which does not change.

Status: accepted ([release-v0-4-1](decisions.md)); closed 2026-12-16, v0.4.0 released.

Learned: 2026-12-16

Delivery: commit directly to main, one commit per unit.

## What and why

MySQL, DuckDB (behind the `duckdb` feature), BigQuery and Snowflake sources, the web GUI and the PostgreSQL partition-lock fix are on main but only as source. This work releases them as v0.4.0, the same way v0.3.0 was released: prebuilt binaries for every platform with `SHA256SUMS`, the multi-arch image on ghcr, and the Homebrew formula ([release-v0-4-1](decisions.md), [release-v0-3-1](../release-v0-3/decisions.md)).

- Version 0.4.0 in `Cargo.toml` and `Cargo.lock`; the README's download names say v0.4.0.
- The CHANGELOG's Unreleased section becomes `## [0.4.0] - 2026-12-15`, under an empty Unreleased heading. The store schema does not change since 0.3.0, so the notes carry no upgrade step.
- The tap's `Formula/schemacard.rb` moves to 0.4.0 with the sums of the v0.4.0 `SHA256SUMS`.

## Out of scope

- Publishing to crates.io ([release-v0-2-3](../release-v0-2/decisions.md)).
- Changes to the release workflow, the image or the program, except U1b ([release-v0-4-2](decisions.md)); the prebuilt binaries keep the `duckdb` feature off.

## Technology

None new; the release tooling is in [technology.md](../../technology.md).

## Skills

None new.

## Check that says it is done

- `trysm review check --feature release-v0-4` is clear before each push; CI is green on the commit that is tagged; a `workflow_dispatch` run of `release.yml` on it passes before the tag ([release-v0-2-8](../release-v0-2/decisions.md)).
- The GitHub release v0.4.0 is marked Latest and lists the five archives and `SHA256SUMS`, with notes from the CHANGELOG section; the linux x86_64 archive matches `SHA256SUMS` and prints `schemacard 0.4.0`.
- `docker pull ghcr.io/labdrian-ai/schemacard:0.4.0` and `:latest` work, for amd64 and arm64.
- The tap's formula points at 0.4.0 and its sums match `SHA256SUMS`.

## Units

| Unit | What | Check | Risk | Status |
|------|------|-------|------|--------|
| U1 | Version 0.4.0, the README download names and the CHANGELOG section 0.4.0 | fmt, clippy, test; `cargo package --list`; the notes against the items above | 3,5 | Done (06e057b) |
| U1b | The image build copies `templates/` (`Dockerfile`, `.dockerignore`), and a test fails when a folder of `Cargo.toml`'s `include` does not reach the Docker build ([release-v0-4-2](decisions.md)) | The test fails on f91c88b and passes after; `docker build .` succeeds and the image prints `schemacard 0.4.0`; fmt, clippy, test | 5 | Done (5346bd1, release-v0-4-3) |
| U2 | Dispatch run, tag `v0.4.0`, the release and the image; the tap formula (push, tag and publish are the owner's) | The checks above, against the published release | 5 | Done (dispatch run 49824161897; release run 49826020225, its macOS arm64 build rerun after no runner was acquired; tap f94491a, `brew audit --strict --online`, install and `brew test` on Linux) |
