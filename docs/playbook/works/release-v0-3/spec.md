# Spec: release-v0-3

Type: Feature on the project's technology (Define); it releases what is on main with the release tooling of [release-v0-2](../release-v0-2/spec.md), which does not change.

Status: accepted ([release-v0-3-1](decisions.md)); closed 2026-12-11, v0.3.0 released.

Learned: 2026-12-15.

Delivery: commit directly to main, one commit per unit.

## What and why

Code repositories, forge APIs, docs folders, dbt import and S3 sources are on main but only as source. This work releases them as v0.3.0, the same way v0.2.0 was released: prebuilt binaries for every platform with `SHA256SUMS`, the multi-arch image on ghcr, and the Homebrew formula ([release-v0-3-1](decisions.md), [release-v0-2-8](../release-v0-2/decisions.md)).

- Version 0.3.0 in `Cargo.toml` and `Cargo.lock`.
- The CHANGELOG's Unreleased section becomes `## [0.3.0] - 2026-12-11`, under an empty Unreleased heading. The release notes come from it and say that the store moves to schema 5 on first open, that older versions then refuse the store, and to back it up first.
- The tap's `Formula/schemacard.rb` moves to 0.3.0 with the sums of the v0.3.0 `SHA256SUMS`.

## Out of scope

- Publishing to crates.io ([release-v0-2-3](../release-v0-2/decisions.md)).
- Changes to the release workflow, the image or the program.

## Technology

None new; the release tooling is in [technology.md](../../technology.md).

## Skills

None new.

## Check that says it is done

- `trysm review check --feature release-v0-3` is clear before each push; CI is green on the commit that is tagged; a `workflow_dispatch` run of `release.yml` on it passes before the tag ([release-v0-2-8](../release-v0-2/decisions.md)).
- The GitHub release v0.3.0 is marked Latest and lists the five archives and `SHA256SUMS`, with notes that cover the items above; the linux x86_64 archive matches `SHA256SUMS` and prints `schemacard 0.3.0`.
- `docker pull ghcr.io/labdrian-ai/schemacard:0.3.0` and `:latest` work, for amd64 and arm64.
- The tap's formula points at 0.3.0 and its sums match `SHA256SUMS`.

## Units

| Unit | What | Check | Risk | Status |
|------|------|-------|------|--------|
| U1 | Version 0.3.0 and the CHANGELOG section 0.3.0 | fmt, clippy, test; `cargo package --list`; the notes against the items above | 3,5 | Done |
| U2 | Dispatch run, tag `v0.3.0`, the release and the image; the tap formula | The checks above, against the published release | 5 | Done (release run 48891989108; dispatch run 48891122580) |
