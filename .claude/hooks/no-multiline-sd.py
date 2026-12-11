#!/usr/bin/env python3
"""PreToolUse hook for Bash: refuse an `sd` call that replaces across lines.

The project rule (CLAUDE.md) is to use the Edit tool for multi-line
replacements and never multi-line sd. The command is split the way a shell
splits it; an unquoted line break ends a command and a backslash-newline
continues it. sd counts when it is the command: first or after assignments,
any word named sd after a keyword or wrapper (`do`, `env`, `xargs -d '\\n'`),
or after `-exec`/`-x` (find, fd). Known limits: a quoted argument made only of
`;&|()<>` is read as an operator, and `$(...)` output is not seen. Then a later argument is refused when it holds
a line break, a `$'...'` string with `\\n`, or, unless sd runs with -F, the
`\\n` escape that sd expands itself. The script of `bash -c` (or `-lc`, `-ec`)
is checked the same way. A here-string or redirection target is not an
argument. Anything the hook cannot parse is let through (fail open): it is a
guard against a habit, not a sandbox.
"""

import json
import os
import shlex
import sys

PUNCTUATION = ";&|()<>\n"
SEPARATOR_CHARS = set(";&|()\n")
PREFIX_WORDS = {
    "!", "{", "do", "then", "else", "elif", "if", "while", "until", "time",
    "env", "command", "sudo", "exec", "nice", "nohup", "xargs",
    "timeout", "parallel", "stdbuf", "watch", "doas",
}
EXEC_FLAGS = {"-exec", "-execdir", "-x", "--exec", "-X", "--exec-batch"}


def _join_continuations(command: str) -> str:
    """Drop each backslash-newline the shell drops: outside single quotes,
    when the backslash is not itself escaped."""
    out = []
    i = 0
    single = False
    while i < len(command):
        char = command[i]
        if char == "'" and not single:
            single = True
        elif char == "'" and single:
            single = False
        elif char == "\\" and not single and i + 1 < len(command):
            if command[i + 1] == "\n":
                i += 2
                continue
            out.append(command[i : i + 2])
            i += 2
            continue
        out.append(char)
        i += 1
    return "".join(out)


def _tokens(command: str) -> list[str] | None:
    # shlex would return a backslash-newline as a lone newline, the same
    # token as a real command break, so continuations are joined first.
    command = _join_continuations(command)
    lexer = shlex.shlex(command, posix=True, punctuation_chars=PUNCTUATION)
    lexer.whitespace = " \t\r"
    lexer.whitespace_split = True
    lexer.commenters = ""
    try:
        return list(lexer)
    except ValueError:
        return None


def _fixed_strings(token: str) -> bool:
    if token == "--fixed-strings":
        return True
    return token.startswith("-") and not token.startswith("--") and "F" in token


def _shell_script_flag(token: str) -> bool:
    return token.startswith("-") and not token.startswith("--") and token.endswith("c")


def multiline_sd(command: str) -> bool:
    tokens = _tokens(command)
    if tokens is None:
        return False
    in_sd = False
    fixed = False
    at_command = True
    after_prefix = False
    skip_next = False
    previous = ""
    for token in tokens:
        if skip_next:
            skip_next = False
            previous = token
            continue
        if token and set(token) <= SEPARATOR_CHARS:
            in_sd = fixed = after_prefix = False
            at_command = True
            previous = token
            continue
        if token and set(token) <= set("<>"):
            skip_next = True
            previous = token
            continue
        if _shell_script_flag(previous) and multiline_sd(token):
            return True
        if at_command:
            if token in PREFIX_WORDS:
                after_prefix = True
            elif "=" in token and not token.startswith(("-", "=")):
                pass
            elif after_prefix:
                # A wrapper's options may take values (xargs -d '\n', sudo -u
                # u), so after a prefix word any word named sd is the command.
                if os.path.basename(token) == "sd":
                    in_sd = True
                    at_command = False
            else:
                in_sd = os.path.basename(token) == "sd"
                at_command = False
        elif not in_sd:
            if token in EXEC_FLAGS:
                at_command = True
        else:
            fixed = fixed or _fixed_strings(token)
            if "\n" in token:
                return True
            if "\\n" in token and (not fixed or token.startswith("$")):
                return True
        previous = token
    return False


def main() -> None:
    try:
        payload = json.load(sys.stdin)
    except ValueError:
        return
    tool_input = payload.get("tool_input") if isinstance(payload, dict) else None
    command = tool_input.get("command") if isinstance(tool_input, dict) else None
    if isinstance(command, str) and multiline_sd(command):
        json.dump(
            {
                "hookSpecificOutput": {
                    "hookEventName": "PreToolUse",
                    "permissionDecision": "deny",
                    "permissionDecisionReason": (
                        "Multi-line sd is not allowed in this project: "
                        "use the Edit tool for multi-line replacements (CLAUDE.md)."
                    ),
                }
            },
            sys.stdout,
        )


if __name__ == "__main__":
    main()
