# Spec: release-v0-5

Type: Feature on the project's technology (Define); it releases what is on main with the release tooling of [release-v0-2](../release-v0-2/spec.md), whose macOS runners U1 changes.

Status: accepted (version 0.5.0 chosen by the owner at the close of [join-path-quoting](../join-path-quoting/spec.md), which committed it in 299e8eb); closed 2026-12-23, v0.5.0 released.

Delivery: commit directly to main, one commit per unit.

## What and why

The join-path quoting of join-path-quoting is on main as source. This work releases it as v0.5.0, the way v0.4.0 was released ([release-v0-4](../release-v0-4/spec.md)). The version, the README download names and the CHANGELOG section 0.5.0 were committed with join-path-quoting.

The `workflow_dispatch` run of `release.yml` could not get a `macos-latest` runner for five hours, and `macos-15` neither, so both macOS targets build on `macos-15-intel` ([release-v0-5-1](decisions.md), [release-v0-5-3](decisions.md)).

## Out of scope

- Publishing to crates.io ([release-v0-2-3](../release-v0-2/decisions.md)).
- Changes to the program, the image or the other release jobs.

## Technology

None new; the release tooling is in [technology.md](../../technology.md).

## Skills

None new.

## Check that says it is done

- `trysm review check --feature release-v0-5` is clear before each push; CI is green on the commit that is tagged; a `workflow_dispatch` run of `release.yml` on it passes before the tag ([release-v0-2-8](../release-v0-2/decisions.md)).
- The GitHub release v0.5.0 is marked Latest and lists the five archives and `SHA256SUMS`, with notes from the CHANGELOG section.
- `docker pull ghcr.io/labdrian-ai/schemacard:0.5.0` and `:latest` work, for amd64 and arm64.
- The tap's formula points at 0.5.0 and its sums match `SHA256SUMS`.

## Units

| Unit | What | Check | Risk | Status |
|------|------|-------|------|--------|
| U1 | Both macOS targets build on `macos-15-intel`, aarch64 cross-built, with the runner and binary architecture checked ([release-v0-5-1](decisions.md), [release-v0-5-3](decisions.md)) | A `workflow_dispatch` run of `release.yml` passes, the x86_64 macOS job printing the binary's version, and both its `lipo -archs` | 5 | Done (3da09df, 3e5430b; dispatch run 51425680534 on 27c7d39: x86_64 printed `schemacard 0.5.0`, `lipo` x86_64 and arm64) |
| U2 | Tag `v0.5.0`, the release and the image; the tap formula | The checks above, against the published release | 5 | Done (tag run 51428561444; release Latest with five archives and `SHA256SUMS`, linux x86_64 OK and `schemacard 0.5.0`; image `0.5.0` and `latest` for amd64 and arm64; tap 137658e, `brew audit --strict --online`, upgrade and `brew test` on Linux) |
