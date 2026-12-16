# Decisions: join-path-dotted

| ID | Date | Decision | Who decided | Their words |
|----|------|----------|-------------|-------------|
| join-path-dotted-1 | 2026-12-16 | Fix only the search: join paths identify tables by (schema, table); the returned SQL keeps writing `schema.table` unquoted, so for a dotted name it stays ambiguous. Quoting a name part per source dialect (`"` or `` ` ``), only when needed or always, were the other options. | Decided - owner (Adrian) | "Search only (Recommended)" |
| join-path-dotted-2 | 2026-12-16 | The spec is accepted as written: one unit U1. | Decided - owner (Adrian) | "Accept (Recommended)" |
| join-path-dotted-3 | 2026-12-16 | Replaced in part by audit-2026-12-16-6 (the line is in `technology.md`). At audit-learning: a delegation line in the project's `CLAUDE.md` says a release goes out the way the last one did (binaries with `SHA256SUMS`, the ghcr image `<version>` and `latest` for amd64 and arm64, the Homebrew formula, nothing on crates.io), so only the version bump is asked. The release channels were answered the same way in release-v0-3-1 and release-v0-4-1. Not adding it was the other option. | Decided - owner (Adrian) | "Add it (Recommended)" |
