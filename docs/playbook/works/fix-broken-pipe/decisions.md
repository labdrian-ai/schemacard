# Decisions: fix-broken-pipe

The owner's answers to the define interview are the owner's written brief (phase 2 of its growth roadmap), kept out of the repository; each owner row quotes it. Rows marked "Proposed by Claude" are choices the brief left to the builder.

| ID | Date | Decision | Who decided | Their words |
|----|------|----------|-------------|-------------|
| fix-broken-pipe-1 | 2026-12-11 | Every CLI command exits quietly when its output pipe closes early. | Decided - owner (Adrian), via written brief | "Fix the pre-existing broken-pipe panic: `schemacard describe ... \| head` must exit quietly (handle EPIPE / SIGPIPE for all CLI output)." |
| fix-broken-pipe-2 | 2026-12-11 | The spec of this work is accepted: it matches the brief. | Decided - owner (Adrian), via written brief | "Split into playbook work items as sensible (suggested: ... plus a small `fix-broken-pipe`). Run /playbook:define for each, build, /playbook:close each." |
| fix-broken-pipe-3 | 2026-12-11 | The command handles the write error (`BrokenPipe`) and exits with status 0, rather than restoring the default SIGPIPE action: the same code works on Windows, where there is no SIGPIPE, and `set -o pipefail` scripts that cut the output with `head` keep passing. | Proposed by Claude, delegated by the owner's brief | "handle EPIPE / SIGPIPE for all CLI output" |
