#!/usr/bin/env python3
"""PreToolUse hook for Bash: refuse an `sd` call that replaces across lines.

The project rule (CLAUDE.md) is to use the Edit tool for multi-line
replacements and never multi-line sd. The command is split the way a shell
splits it; an unquoted line break ends a command and a backslash-newline
continues it. sd counts when it is the command: first, or after keywords,
wrappers, their options and assignments (`do`, `env X=1`, `xargs -0`), or
after `-exec`/`-x` (find, fd). Then a later argument is refused when it holds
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
}
EXEC_FLAGS = {"-exec", "-execdir", "-x", "--exec", "-X", "--exec-batch"}


def _tokens(command: str) -> list[str] | None:
    # A backslash-newline continues the command; shlex would return it as a
    # lone newline, the same token as a real command break.
    command = command.replace("\\\n", " ")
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
            elif after_prefix and token.startswith("-"):
                pass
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
