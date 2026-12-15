# Spec: web-ui

Type: Feature that adds a technology (Define, Technology, Skills), with an interface (Design).

Status: accepted ([web-ui-7](decisions.md)); closed 2026-12-15.

Learned: 2026-12-15.

Delivery: commit directly to main, one commit per unit. Each unit is built through the trysm chain (builder, sweeper, reviewer, verifier) with `Build mode: builder` ([web-ui-1](decisions.md)).

## What and why

A person who keeps the catalog (the owner or a data steward) has only the CLI today to read it and to approve what agents propose. The GUI gives that person a browser view of the same store: browse sources, schemas and tables, search, read a table (columns, types, keys, foreign keys, code links, notes, properties), edit descriptions, add notes, keep the glossary, and approve or reject the review queue ([web-ui-1](decisions.md), [web-ui-6](decisions.md)).

It is served by `schemacard serve --http` beside `/mcp`, under `/ui`, for one person, behind the token `serve` already uses: a login form turns the token into an in-memory session cookie, and writes check `Origin` ([web-ui-2](decisions.md)). A person approving in the GUI is the person the product's limits require ([schemacard-v0-1-5](../schemacard-v0-1/decisions.md)).

## Out of scope

- Several users, sign-in through an identity provider, roles or teams.
- Adding or removing sources and repositories, entering credentials, or starting a sync: no form takes a secret ([web-ui-6](decisions.md)).
- JavaScript, partial page updates, a JSON API for the GUI ([web-ui-4](decisions.md)).
- Running SQL against a source, or showing a connection string.

## Technology

| Need | Choice | Source, date |
|------|--------|--------------|
| HTML templates | askama 0.16 (0.16.1 today), `.html` template files, escaping on by default; rendered into axum's `Html` ([web-ui-4](decisions.md)) | https://github.com/askama-rs/askama (book: template syntax, frameworks), crates.io, 2026-12-14 |
| HTTP | the existing axum router of `serve` | already in `technology.md` |
| Styles | one CSS file embedded in the binary, terminal-like ([web-ui-5](decisions.md)) | — |

## Skills

- `trysm:anti-generic-design` while writing the pages and the CSS, so the terminal look does not drift into the stock SaaS look ([web-ui-7](decisions.md)).
- No new skill for askama: its book covers what the units need.

## Design

Terminal-like ([web-ui-5](decisions.md)): monospace stack everywhere, dark by default with high contrast. Accepted with this spec ([web-ui-7](decisions.md)): a light scheme under `prefers-color-scheme: light`; a left column of sources, schemas and tables, a top search field, and a main pane with the table view; tables, not cards. The details go to `docs/playbook/design.md` with U6.

## Check that says it is done

- Integration tests drive the `serve` router in process (no browser):
  - with a token: a page without a session goes to the login form; a wrong token is refused; the right one sets an HttpOnly, SameSite=Strict session cookie; logout ends it; a write whose `Origin` is not an allowed host is refused;
  - with no token on loopback, `/ui` opens directly;
  - catalog text holding HTML (`<script>` in a description, a note, a glossary term) is shown escaped;
  - each action writes what its CLI command writes, and the review queue changes state as `review` does;
  - `/mcp` behaves as before.
- A manual run of `serve --http` on a temporary store with the acme shop sample shows each page.
- The checks pass: `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test`.

## Units

| Unit | What | Check | Risk | Status |
|------|------|-------|------|--------|
| U1a | `/ui` in the `serve` router, security headers (CSP without scripts), the base layout and the embedded CSS; with no token on loopback `/ui` opens directly ([web-ui-8](decisions.md)) | The header tests; `/ui` opens with no token on loopback; `/mcp` behaves as before | 2,3 | Done (2b8d8ef..7f2c757) |
| U1b | Login form, session cookie, logout, `Origin` check on writes ([web-ui-8](decisions.md), [web-ui-10..12](decisions.md)) | The auth tests above | 2,3 | Done (54cf124..0df0192) |
| U2a | Browse and read: the sources, schemas and tables column and the table view ([web-ui-14](decisions.md)) | Escaping tests; the column and the table view render from a sample store | 2 | Done (15189c4..607bebf) |
| U2b | Search: the top search field and its results page ([web-ui-14](decisions.md), [web-ui-18..20](decisions.md)) | Escaping tests; results render from a sample store | 2 | Done (deed57c..ddad5ea) |
| U3a | Edit table and column descriptions ([web-ui-21..28](decisions.md)) | Writes match `annotate`; `Origin` refused | 1,2 | Done (9bccbb4..6d3edb4) |
| U3b | Add notes ([web-ui-21](decisions.md), [web-ui-30](decisions.md)) | Writes match `note`; `Origin` refused | 1,2 | Done (68004ea) |
| U4a | The review queue page, with description proposals: list, approve and reject ([web-ui-31](decisions.md), [web-ui-32](decisions.md), [web-ui-33](decisions.md)) | State changes match `review` on a proposal; `Origin` refused | 1,2 | Done (f06ea8e) |
| U4b | Code links `L<id>` in the review queue: list, confirm and discard ([web-ui-31](decisions.md), [web-ui-34..36](decisions.md)) | State changes match `review` on `L<id>`; `Origin` refused | 1,2 | Done (984d30a..674e2e2) |
| U4c | Inferred relations `R<id>` in the review queue: list, confirm and discard ([web-ui-31](decisions.md), [web-ui-37..39](decisions.md)) | State changes match `review` on `R<id>`; `Origin` refused | 1,2 | Done (a01df23..96b6116) |
| U5a | The glossary: the list and the term page, search hits linked ([web-ui-40..43](decisions.md)) | Escaping tests; list and term page render from a sample store; unknown term is a 404 | 2 | Done (b687f65..ef48787) |
| U5b | The glossary: add a term ([web-ui-40..42](decisions.md)) | Writes match `glossary add`; an existing term is a 409 with nothing written; `Origin` refused | 1,2 | Done (ac047fe, web-ui-44) |
| U6 | README "Web GUI", CHANGELOG, `design.md`, product and technology pages; the manual run | Reading; wiki check; the manual run | none | Done (manual run 2026-12-15: a store synced from `examples/acme.db`, one description, note, term and two MCP proposals; with a token every page answered 200, an unknown term 404, a foreign `Origin` 403, catalog HTML escaped, `/mcp` unchanged; driven by curl, not a browser) |
