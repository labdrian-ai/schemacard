# Spec: fix-broken-pipe

Type: Feature on the project's technology (Define); a bug fix.

Status: accepted ([fix-broken-pipe-2](decisions.md)); closed 2026-12-11.

Learned: 2026-12-15.

Delivery: commit directly to main, one commit per unit.

## What and why

`schemacard describe ... | head` panics with "failed printing to stdout: Broken pipe" when the reader closes the pipe early, because Rust ignores SIGPIPE and `println!` panics on the write error. Every command's output must stop quietly instead ([fix-broken-pipe-1](decisions.md)).

## Out of scope

- Output of `serve` (MCP traffic), which has its own transport handling.

## Check that says it is done

- An integration test runs `describe`, `search` and `source list` with stdout connected to a pipe whose reader is already closed: no panic message on stderr, exit status 0.
- The checks pass: `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test`.

## Units

| Unit | What | Check | Risk | Status |
|------|------|-------|------|--------|
| U1 | CLI output written through one fallible writer; a broken pipe ends the command quietly with status 0; clippy `print_stdout` denied crate-wide | The integration test above | none | Done |
