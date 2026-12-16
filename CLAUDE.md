# schemacard

Start with the playbook wiki: [docs/playbook/README.md](docs/playbook/README.md). It holds the product, the decisions and the open work.

## Rules

- Do not ask about anything BRIEF.local.md already decides. It is the owner's written brief, git-excluded, and never committed.
- Clean room: write everything from the brief and the wiki alone. Never read, copy or mention other projects, employers, companies, hosts, emails or their data in code, comments, commits, docs or fixtures. Sample data is a fictional "acme shop" (customers, orders, products).
- Every commit carries a `Risk:` trailer (`Risk: none`, or the high-risk item numbers such as `Risk: 2,3`) and a trysm review stored under `edd/review-results/<work>/` (older records stay in `odd/`, which trysm still reads) (`trysm review sweep`, `bind`, the `trysm:reviewer` agent, `record`; docs-only `Risk: none` commits use `review exempt`); run `trysm review check --feature <work>` before pushing. The `commit-msg` hook in `.githooks/` refuses a commit with no valid `Risk:` trailer (enable it once per clone with `git config core.hooksPath .githooks`; tested by `python3 .githooks/test_commit_msg.py`), since `review check` does not look at every commit.
- `trysm:reviewer` writes the per-commit review records; the trysm rounds of a risky unit also count as the reviewer read that `close` and R20 ask for, so `playbook:reviewer` runs only on a change with no trysm review. Builder mode uses `trysm:builder` ([audit-2026-12-15-1](docs/playbook/works/audit-2026-12-15/decisions.md)).
- trysm's "feature document" is `docs/playbook/works/<work>/spec.md`; a work is closed only with the playbook's `close` ([audit-2026-12-14-4](docs/playbook/works/audit-2026-12-14/decisions.md)).
- memorycard keeps personal and session memory; a project fact or decision found in a Key Learnings section is proposed for the wiki or the rules, and is the project's only once accepted ([audit-2026-12-14-5](docs/playbook/works/audit-2026-12-14/decisions.md)).
- A regression test must fail when its fix is reverted: run it against the base commit before committing, and say in the report that it failed there (accepted by the owner on 2026-12-14, after two such tests in web-ui U1a guarded nothing).
- Brief each trysm reviewer to report a test-coverage gap only when it leaves a decided behaviour with no test at all. A gap in the guard of a behaviour that already has a test is recorded in the work's `decisions.md` as a known limit, without another fix round ([web-ui-29](docs/playbook/works/web-ui/decisions.md)).
- Do not ask whether to split a unit: when its brief would name two or more results that can be checked apart, split it in `spec.md` and record it ([web-ui-21](docs/playbook/works/web-ui/decisions.md)).
- A GUI write that acts on what a page showed carries a version of it, an id or the SHA-256 of the text and never the text itself (a browser rewrites form values), and is a 409 with nothing written when it is stale; do not ask about it ([web-ui-24](docs/playbook/works/web-ui/decisions.md), [web-ui-36](docs/playbook/works/web-ui/decisions.md)).
- Each unit gets at most two trysm review rounds; after them a finding is fixed only when it is a security or data-loss bug, and the rest is recorded in the work's `decisions.md` as a known limit ([audit-2026-12-15-8](docs/playbook/works/audit-2026-12-15/decisions.md)).
- The labdrian/ODD workflow (foreman, shaper, delivery, odd-feature-doc, project-manifest, project-architect, roadmap-maker, requirements-from-transcripts) and clarify-request are not used here: work is defined with `define` and closed with `close` ([audit-2026-12-16-2](docs/playbook/works/audit-2026-12-16/decisions.md)).
- A pattern that repeats across works becomes a rule, delegation, skill or agent only through `audit-learning` and the owner's yes; `procedural-candidates` and trysm's project skill registration are not used here ([audit-2026-12-16-3](docs/playbook/works/audit-2026-12-16/decisions.md)).
- A new lint check, test guard or hook for a known error class is proposed to the owner and added only on a yes, as `no-multiline-sd.py` was ([audit-2026-12-16-4](docs/playbook/works/audit-2026-12-16/decisions.md)).
- `systemic-issue-triage` only classifies: a fix that needs a design goes through `define`. `judgment-day` keeps the two-round cap above: what is left after round two is a known limit in `decisions.md`, not an escalation ([audit-2026-12-16-5](docs/playbook/works/audit-2026-12-16/decisions.md)).
- Never identify a table or column by the joined `schema.table` text: use the object id or the separate source, schema, table and column values ([web-ui-45](docs/playbook/works/web-ui/decisions.md)).
- Use the Edit tool for multi-line replacements; never multi-line sd. A PreToolUse hook (`.claude/hooks/no-multiline-sd.py`, tested by `python3 .claude/hooks/test_no_multiline_sd.py`) refuses the common forms; it is a convenience guard with known limits listed in its docstring, and the rule still holds where it is silent ([audit-2026-12-14-6](docs/playbook/works/audit-2026-12-14/decisions.md)).

## Toolchain

Rust is installed in `~/.cargo/bin`, which is not on `PATH` by default. Prefix commands with `export PATH=$HOME/.cargo/bin:$PATH;`. Do not edit shell rc files.

Checks: `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test`. Postgres tests run when `SCHEMACARD_TEST_PG_DSN` is set.
