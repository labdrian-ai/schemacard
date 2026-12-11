"""Run: python3 .claude/hooks/test_no_multiline_sd.py (exit 0 when every case passes)."""

import json
import pathlib
import subprocess
import sys

HOOK = str(pathlib.Path(__file__).with_name("no-multiline-sd.py"))

cases = [
    ("sd -F 'a\nb' 'c' README.md", True),
    ("sd -F -- 'x' \"line1\nline2\" f.txt", True),
    ("cd /x && sd -F 'old' 'new\nmore' f", True),
    ("~/.cargo/bin/sd 'a\nb' c f", True),
    ("sd -F 'old' 'new' README.md", False),
    ("sd -F 'a' 'b' f\necho 'x\ny'", False),
    ("echo 'sd a\nb'", False),
    ("git commit -m 'feat: x\n\nbody mentions sd\nRisk: none'", False),
    ("rg sd README.md", False),
    ("sd 'unbalanced", False),
    # sd expands \n itself unless -F; $'...' makes a real line break.
    ("sd 'foo' 'foo\\nbar' f.rs", True),
    ("sd 'a\\nb' 'c' f", True),
    ("sd -F $'a\\nb' c f", True),
    ("sd -F 'println!(\"a\")' 'println!(\"a\\n\")' f.rs", False),
    ("sd 'a' 'b' f.rs", False),
    # A prefix does not hide sd.
    ("for f in *.rs; do sd 'a\nb' c \"$f\"; done", True),
    ("if true; then sd -F 'a' 'b\nc' f; fi", True),
    ("env RUST_LOG=x sd 'a\nb' c f", True),
    ("RUST_LOG=x sd 'a\nb' c f", True),
    ("fd -e rs -x sd 'a\nb' c", True),
    ("find . -name '*.rs' -exec sd 'a\nb' c {} +", True),
    ("bash -c \"sd 'a\nb' c f\"", True),
    ("sh -c 'sd x y f'", False),
    # An empty argument is not a separator.
    ("sd -F '' 'a\nb' f", True),
    # A here-string or redirection target is not an sd argument.
    ("sd 'a' 'b' <<< \"x\ny\"", False),
    ("sd 'a' 'b' f > \"out\nfile\"", False),
    # A backslash-newline continues the same command.
    ("sd 'foo' \\\n  'bar\\nbaz' f.rs", True),
    ("sd -F 'a' \\\n  'b' f.rs", False),
    # Combined shell flags still run a script.
    ("bash -lc \"sd 'a\\nb' c f\"", True),
    ("sh -ec 'sd x y f'", False),
    # An argument word named sd is not the sd command.
    ("rg -n sd -e 'x\\ny' f", False),
    ("echo sd 'a\nb'", False),
    ("xargs -0 sd 'a\nb' c", True),
    # A wrapper option with a value does not hide sd.
    ("rg -l foo | xargs -d '\\n' sd 'a\\nb' c", True),
    ("xargs -I {} sd 'a\nb' c {}", True),
    ("sudo -u u sd 'a\nb' c f", True),
    ("timeout 5 sd 'a\nb' c f", True),
    ("xargs -d '\\n' sd -F 'a' 'b'", False),
    # A backslash-newline inside single quotes is a real line break.
    ("sd 'a\\\nb' c f", True),
    ("echo foo\\\\\nsd 'a\\nb' c f", True),
    # Quote tracking in continuations: an apostrophe inside double quotes or
    # an escaped quote inside $'...' does not open a single-quoted span.
    ("sd \"it's\" \\\n  'it\\nis' f.md", True),
    ("sd $'it\\'s' \\\n  'a\\nb' f", True),
    ("sd -F \"it's\" \\\n  \"its\" f.md", False),
    ("sd -F 'a' \"b\\\nc\" f", False),
    ("# don't\nsd 'a\\nb' c f", True),
    ("sd -F 'a' 'b' f # don't \\\necho 'x\ny'", False),
    # Payloads that are not what Claude Code sends are let through.
    (None, False),
]
failed = 0
for command, blocked in cases:
    payload = (
        {"tool_name": "Bash", "tool_input": {"command": command}} if command is not None else [1]
    )
    out = subprocess.run(
        [sys.executable, HOOK],
        input=json.dumps(payload),
        capture_output=True,
        text=True,
        check=True,
    ).stdout
    got = bool(out) and json.loads(out)["hookSpecificOutput"]["permissionDecision"] == "deny"
    status = "ok" if got == blocked else "FAIL"
    failed += status == "FAIL"
    print(f"{status}: blocked={got} {command!r}")
sys.exit(failed)
