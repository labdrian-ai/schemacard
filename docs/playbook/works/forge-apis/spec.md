# Spec: forge-apis

Type: Feature that adds a technology (Define, Technology, Skills): an HTTP client for the GitHub and Bitbucket Cloud REST APIs.

Status: accepted ([forge-apis-1](decisions.md)); closed 2026-12-11.

Learned: 2026-12-15.

Delivery: commit directly to main, one commit per unit.

## What and why

Agents follow development work through what the forge already holds: pull requests, issues, CI runs, and the docs a team keeps in its repository. This work reads them, read-only, for the repository sources of [repo-sources](../repo-sources/spec.md), with the token stored there ([forge-apis-2](decisions.md)).

- MCP tools list and read pull requests, issues and CI runs (GitHub Actions workflow runs; Bitbucket Pipelines) of a GitHub or Bitbucket repository, a page at a time, with caps ([forge-apis-3](decisions.md)). A generic Git repository has none of these.
- A repository can have a docs folder: a relative path (`.` is the root), checked on the branch with a fresh clone before it is saved. MCP tools list and read it: text only, 256 KiB at most, never outside the folder. A docs read refreshes a clone older than 5 minutes ([forge-apis-4](decisions.md)).

## Out of scope

- Writing anything to a forge; comments, reviews, logs and artifacts of runs; GitHub Enterprise or Bitbucket Data Center hosts.
- The "works lifecycle" of the reference document (ideas, specs, notifications).

## Technology

| Need | Choice | Checked |
|------|--------|---------|
| HTTPS client for the REST APIs | `reqwest` 0.13 with its default rustls TLS (aws-lc-rs, the provider schemacard already uses) and `json`, `query` ([forge-apis-5](decisions.md)) | `cargo info reqwest`, 0.13.5, MSRV 1.85, 2026-12-11 |

GitHub endpoints checked in https://docs.github.com/en/rest/pulls/pulls, https://docs.github.com/en/rest/issues/issues and https://docs.github.com/en/rest/actions/workflow-runs on 2026-12-11 (`per_page` at most 100; issues include pull requests, marked by a `pull_request` key). Bitbucket token use checked in https://support.atlassian.com/bitbucket-cloud/docs/using-access-tokens/ and https://support.atlassian.com/bitbucket-cloud/docs/repository-access-token-permissions/ (Bearer token; scopes repository, pullrequest, pipeline; no issue scope for repository access tokens). The Bitbucket REST endpoint shapes (`pagelen` at most 50, `page`, `next`) are recalled, not checked: their reference pages did not render.

## Skills

None new.

## Check that says it is done

- A local mock server stands in for both APIs in tests: paging, caps, a 401, a 404, and a token never in output; no real token is needed.
- Docs folder: saved only when it exists on the branch, `..` and absolute paths refused, reads confined to it.
- The checks pass; `trysm review check --feature forge-apis` is clear; CI green.

## Units

| Unit | What | Check | Risk | Status |
|------|------|-------|------|--------|
| U1 | Forge client (GitHub, Bitbucket) and the six MCP tools | Mock-server tests | 2,3 | Done |
| U2 | Docs folder: `repo docs` and `set_docs_folder`, `list_docs`, `read_doc` | Tests against a bare repository | 1,2,3 | Done |
| U3 | README (token permissions, tools, limits) and CHANGELOG | Reading | none | Done |
