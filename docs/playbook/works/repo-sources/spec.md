# Spec: repo-sources

Type: Feature that adds a technology (Define, Technology, Skills): the system `git` program for repositories.

Status: accepted ([repo-sources-1](decisions.md)); closed 2026-12-11.

Learned: 2026-12-15.

Delivery: commit directly to main, one commit per unit.

## What and why

Agents document a database better when they can read the code that uses it. This work registers code repositories next to the databases, lets agents study a shallow copy of each through MCP, and lets them link what they learn to tables and columns, always citing evidence ([repo-sources-2](decisions.md)).

- A repository is GitHub (`owner/repo`), Bitbucket Cloud (`workspace/repo`) or any Git host over HTTPS (a URL, and a username when it has a token), with the branch to follow and an optional token. The token is sealed with the existing key file and never printed or returned ([repo-sources-3](decisions.md)).
- `repo test` checks the repository and branch without cloning and reports one of: connected, credential rejected, branch missing, unreachable, timeout (30 s). The result and its time are stored ([repo-sources-4](decisions.md)).
- A shallow clone of the branch is made on demand and kept on disk; it is removed after 24 h without use; a refresh clones anew and swaps the copy in only on success; requests for the same repository at the same time share one operation; a clone stops after 5 minutes or 1 GiB ([repo-sources-5](decisions.md), [repo-sources-9](decisions.md)).
- `repo check` (cron-friendly, meant for once a day) records the branch head without cloning; a repository "needs study" when it was never studied or its head differs from the studied commit; a failed check keeps the previous head ([repo-sources-6](decisions.md)).
- MCP tools: list repositories with their study state, clone or refresh, list a folder, read a text file, search code literally, mark studied, with the limits of [repo-sources-7](decisions.md).
- Agent links between code and tables or columns cite evidence (repository file and line, a catalog table, or a note); without it nothing is written. Links are stored as inferred, a confirmed one is never overwritten, and a discarded one is not proposed again without new evidence ([repo-sources-8](decisions.md), [repo-sources-10](decisions.md)).

## Out of scope

- Forge APIs and docs folders ([forge-apis](../forge-apis/spec.md)); dbt import ([dbt-import](../dbt-import/spec.md)).
- SFTP folder sources, a web UI, OAuth, running SQL against sources.
- Editing a registered repository: remove it and add it again.
- Sharing clone operations between two schemacard processes; only requests inside one process share one.

## Technology

| Need | Choice | Checked |
|------|--------|---------|
| Git over HTTPS: ls-remote, shallow clone | The system `git` program (2.31 or later, for `GIT_CONFIG_COUNT`), run with an isolated configuration: no system or global config, no credential helper, no terminal prompt, only the `https` protocol, LFS smudge off; the token goes in an `http.extraHeader` passed through the environment, never the command line ([repo-sources-9](decisions.md)) | git 2.43.0 on the dev box, 2026-12-11; `GIT_CONFIG_COUNT` recalled as added in git 2.31, not checked |

The container image adds the `git` package; release binaries need `git` on the `PATH` for repository sources only.

## Skills

None new: `git` is driven through a few fixed commands.

## Check that says it is done

- Tests use local bare repositories (`file://`, allowed only through a test-only constructor) and a local HTTP server that answers 401, never a real token.
- Covered: token sealing and never-printed; URL rules; the five test outcomes; clone, refresh swap, failed refresh keeps the copy, shared concurrent clone, size and time limits, idle removal; check and needs-study; each MCP tool's limits, `.git` never listed, escaping symlinks refused; evidence required, confirmed links kept, discarded links not re-proposed.
- The checks pass; `trysm review check --feature repo-sources` is clear; CI green.

## Units

| Unit | What | Check | Risk | Status |
|------|------|-------|------|--------|
| U1 | Store schema 2 (repositories and their study state); `repo add/list/remove` with sealed tokens and the URL rules | Store and CLI tests; token never in output | 1,2,3 | Done |
| U2 | The `git` runner: isolated config, token header, timeouts, outcome classification; `repo test` and `repo check` with needs-study | Tests against bare repositories and a 401 server | 2,3 | Done |
| U3 | Clone lifecycle: shallow clone, limits, swap, shared operation, idle removal; `repo clone` | Lifecycle tests | 1,4 | Done |
| U4 | Code-study MCP tools and the CLI equivalents where useful | MCP tests per tool and limit | 2,3 | Done |
| U5 | Evidence-backed links (store schema 3: links, evidence): `link_code`, evidence on `propose_description`, rejected-text memory, `review` of links, links in `describe_table` | Store and MCP tests | 1,3 | Done |
| U6 | README (sources, tokens, tools, known limits), CHANGELOG, Dockerfile `git` | Reading; `scripts/image-smoke.sh` | 5 | Done |
