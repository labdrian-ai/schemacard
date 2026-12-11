# schemacard

Start with the playbook wiki: [docs/playbook/README.md](docs/playbook/README.md). It holds the product, the decisions and the open work.

## Rules

- Do not ask about anything BRIEF.local.md already decides. It is the owner's written brief, git-excluded, and never committed.
- Clean room: write everything from the brief and the wiki alone. Never read, copy or mention other projects, employers, companies, hosts, emails or their data in code, comments, commits, docs or fixtures. Sample data is a fictional "acme shop" (customers, orders, products).
- Every commit carries a `Risk:` trailer (`Risk: none`, or the high-risk item numbers such as `Risk: 2,3`) and a trysm review stored under `edd/review-results/schemacard-v0-1/` (`trysm review sweep`, `bind`, the `trysm:reviewer` agent, `record`); run `trysm review check` before pushing.

## Toolchain

Rust is installed in `~/.cargo/bin`, which is not on `PATH` by default. Prefix commands with `export PATH=$HOME/.cargo/bin:$PATH;`. Do not edit shell rc files.

Checks: `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test`. Postgres tests run when `SCHEMACARD_TEST_PG_DSN` is set.
