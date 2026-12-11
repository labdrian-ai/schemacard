# schemacard

Start with the playbook wiki: [docs/playbook/README.md](docs/playbook/README.md). It holds the product, the decisions and the open work.

## Rules

- Do not ask about anything BRIEF.local.md already decides. It is the owner's written brief, git-excluded, and never committed.
- Clean room: write everything from the brief and the wiki alone. Never read, copy or mention other projects, employers, companies, hosts, emails or their data in code, comments, commits, docs or fixtures. Sample data is a fictional "acme shop" (customers, orders, products).
- Every commit carries a `Risk:` trailer (`Risk: none`, or the high-risk item numbers such as `Risk: 2,3`) and a trysm review stored under `odd/review-results/<work>/` (`trysm review sweep`, `bind`, the `trysm:reviewer` agent, `record`; docs-only `Risk: none` commits use `review exempt`); run `trysm review check --feature <work>` before pushing.
- Use the Edit tool for multi-line replacements; never multi-line sd. A PreToolUse hook (`.claude/hooks/no-multiline-sd.py`, tested by `python3 .claude/hooks/test_no_multiline_sd.py`) refuses the common forms (a line break, `$'…\n…'`, or sd's own `\n` escape without -F, also on a continued line, after `do`, `env`, `xargs`, `find -exec`, or in `bash -c`). It is a convenience guard, not security, and not a parser of all shell. Known limits: it misses `$(…)` output, a quoted argument made only of `;&|()<>`, a `#` right after an escaped character (`a\ #b`, read as a comment) and a comment right after `)`; it refuses a wrapped command with an `sd` word that is not sd (`xargs rg -n sd -e 'a\nb'`); and it lets through what it cannot parse. The rule still holds where the hook is silent.

## Toolchain

Rust is installed in `~/.cargo/bin`, which is not on `PATH` by default. Prefix commands with `export PATH=$HOME/.cargo/bin:$PATH;`. Do not edit shell rc files.

Checks: `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test`. Postgres tests run when `SCHEMACARD_TEST_PG_DSN` is set.
