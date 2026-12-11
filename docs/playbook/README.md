# schemacard wiki

schemacard is an open-source, self-hosted knowledge service for an organization's databases.
It documents their structure and meaning in its own store and serves that catalog to AI agents over MCP.

Owner: Adrian Labrador.

## Open work

Phase 2 of the growth roadmap, in this order:

- [fix-broken-pipe](works/fix-broken-pipe/spec.md): CLI output stops quietly when the pipe closes. Next: U1.
- [repo-sources](works/repo-sources/spec.md): GitHub, Bitbucket and Git repositories, code study over MCP, evidence-backed links. Next: U1.
- [forge-apis](works/forge-apis/spec.md): read-only pull requests, issues, CI runs and docs folders. Next: U1.
- [dbt-import](works/dbt-import/spec.md): descriptions and join hints from dbt projects. Next: U1.

Closed: [schemacard-v0-1](works/schemacard-v0-1/spec.md), the first release (2026-12-11); [postgres-tls](works/postgres-tls/spec.md), TLS for PostgreSQL connections (2026-12-11); [release-v0-2](works/release-v0-2/spec.md), v0.2.0 with prebuilt binaries, an image, a Homebrew tap and a demo (2026-12-11).

## Pages

- [product.md](product.md): what schemacard is, for whom, and its limits.
- [technology.md](technology.md): the stack, delivery and versioning.
- [skills.md](skills.md): the skills this project uses.
- [works/schemacard-v0-1/spec.md](works/schemacard-v0-1/spec.md) and [decisions.md](works/schemacard-v0-1/decisions.md): the v0.1 work.
- [works/postgres-tls/spec.md](works/postgres-tls/spec.md) and [decisions.md](works/postgres-tls/decisions.md): TLS for PostgreSQL connections.
- [works/release-v0-2/spec.md](works/release-v0-2/spec.md) and [decisions.md](works/release-v0-2/decisions.md): the v0.2.0 release.
- [works/fix-broken-pipe/spec.md](works/fix-broken-pipe/spec.md) and [decisions.md](works/fix-broken-pipe/decisions.md): quiet exit on a closed pipe.
- [works/repo-sources/spec.md](works/repo-sources/spec.md) and [decisions.md](works/repo-sources/decisions.md): repository sources and code study.
- [works/forge-apis/spec.md](works/forge-apis/spec.md) and [decisions.md](works/forge-apis/decisions.md): forge APIs and docs folders.
- [works/dbt-import/spec.md](works/dbt-import/spec.md) and [decisions.md](works/dbt-import/decisions.md): the dbt importer.
