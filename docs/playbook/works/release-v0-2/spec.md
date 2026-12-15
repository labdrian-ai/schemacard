# Spec: release-v0-2

Type: Feature on the project's technology (Define); it adds release tooling, not a technology the program uses.

Status: accepted ([release-v0-2-9](decisions.md)); closed 2026-12-11, v0.2.0 released.

Learned: 2026-12-15.

Delivery: commit directly to main, one commit per unit.

## What and why

v0.1.0 exists only as source: a user needs a Rust toolchain to try schemacard. This work releases v0.2.0 with prebuilt binaries, a container image, a Homebrew formula and a two-minute demo, so it installs in one command ([release-v0-2-1](decisions.md)).

- A tag `v*` builds and publishes the release: binaries for linux x86_64 and aarch64, macOS x86_64 and aarch64, windows x86_64, each archive with the binary, LICENSE and README, a `SHA256SUMS`, and notes from the CHANGELOG. `workflow_dispatch` builds the same artifacts without publishing ([release-v0-2-2](decisions.md), [release-v0-2-10](decisions.md)).
- The crate is ready for `cargo install --git` and for crates.io, version 0.2.0, but is not published ([release-v0-2-3](decisions.md)).
- A container image, non-root, with one volume for the store and the key, published to `ghcr.io/labdrian-ai/schemacard` on a tag ([release-v0-2-4](decisions.md), [release-v0-2-11](decisions.md)).
- A Homebrew tap `labdrian-ai/homebrew-tap` with a formula that installs the release binaries ([release-v0-2-5](decisions.md)).
- `examples/` with the fictional acme shop database, a README quickstart, and a recording or transcript of it ([release-v0-2-6](decisions.md)).
- `CHANGELOG.md` and a README install section with badges ([release-v0-2-7](decisions.md)).

## Out of scope

- Publishing to crates.io ([release-v0-2-3](decisions.md)).
- Phases 2 and 3 of the roadmap (dbt importer, S3 source) ([release-v0-2-8](decisions.md)).
- Code signing or notarization of the binaries.

## Technology

Release tooling only; the program's stack in [technology.md](../../technology.md) does not change. GitHub-hosted runners build each target natively where one exists (`ubuntu-24.04`, `ubuntu-24.04-arm`, `macos-latest`, `windows-latest`) and macOS x86_64 is cross-built on Apple silicon; linux binaries are static musl, linked with the distribution's `musl-tools` ([release-v0-2-10](decisions.md)). Runner labels are recalled, not checked: the `workflow_dispatch` run checks them. The first run (48843350316, 2026-12-11) cancelled both macOS jobs on `macos-14` with "The configuration 'macos-14-arm64-us-default' is not supported"; they move to `macos-latest`, whose Package step checks the runner is Apple silicon and each binary's architecture.

## Skills

None new: the work uses the skills listed in [skills.md](../../skills.md) and `playbook:release`.

## Check that says it is done

- A `workflow_dispatch` run builds every artifact before the tag; CI is green on the commit that is tagged.
- `cargo package --list` holds no review record or local file and `cargo publish --dry-run` passes.
- The image builds and runs `--version` and `serve --http` locally.
- The GitHub release v0.2.0 lists the five archives and `SHA256SUMS`; the linux x86_64 archive downloaded with curl matches `SHA256SUMS`, runs `schemacard --version`, and runs the quickstart on `examples/acme.db`.
- The image is pulled from ghcr, or the report says it is private and what the owner must click.
- `ruby -c` or `brew audit` on the formula, or the report says which was not possible.
- `trysm review check --feature release-v0-2` is clear before each push; the wiki check passes.

## Units

| Unit | What | Check | Risk | Status |
|------|------|-------|------|--------|
| U1 | Crate metadata, `include`, `rust-version`, version 0.2.0; `CHANGELOG.md`; an `msrv` CI job | `cargo package --list`, `cargo publish --dry-run`, `cargo +1.89 check`, the checks | 3,5 | Done |
| U2 | `examples/acme.sql` and `examples/acme.db`; README quickstart in 2 minutes with Claude Code, Cursor and HTTP | The quickstart run by hand on `examples/acme.db` | none | Done |
| U3 | `.github/workflows/release.yml`: build matrix, archives, `SHA256SUMS`, a draft release from the CHANGELOG made public last, only on a tag push | A `workflow_dispatch` run that builds all five archives and publishes nothing | 2,5 | Done (dispatch run 48844858922; tag run 48845985571) |
| U4 | `Dockerfile`, `.dockerignore`, `scripts/image-smoke.sh`, and the multi-arch image jobs in `release.yml` (the smoke-tested image is the one pushed) | A local build and `scripts/image-smoke.sh`; the `workflow_dispatch` run builds and smoke-tests both architectures | 2,5 | Done (both architectures smoke-tested in CI; `0.2.0` and `latest` on ghcr, public) |
| U5 | README install section and badges; the quickstart recording (`docs/quickstart.cast`, `docs/quickstart.gif`) | Reading against the release workflow and the files | none | Done |
| U6 | Tag `v0.2.0`, watch the release, verify assets, the image and the quickstart; create the tap and its formula from the real `SHA256SUMS` | The checks above, against the published release | 5 | Done (the tag run's macOS jobs waited for runners twice and passed on attempt 3; nothing was published before) |
