#!/usr/bin/env python3
"""PreToolUse hook for Bash: refuse an `sd` call that replaces across lines.

The project rule (CLAUDE.md) is to use the Edit tool for multi-line
replacements and never multi-line sd. The command is split the way a shell
splits it; an unquoted line break ends a command and a backslash-newline
continues it. sd counts when it is the command: first or after assignments,
any word named sd after a keyword or wrapper (`do`, `env`, `xargs -d '\\n'`),
or after `-exec`/`-x` (find, fd). Then a later argument is refused when it
holds a line break, a `$'...'` string with `\\n`, or, unless sd runs with -F,
the `\\n` escape that sd expands itself. The script of `bash -c` (or `-lc`,
`-ec`) is checked the same way. A here-string or redirection target is not an
argument. Anything the hook cannot parse is let through (fail open): it is a
guard against a habit, not a sandbox.

Known limits:
- `$(...)` output is not seen.
- A quoted argument made only of `;&|()<>` is read as an operator.
- A `#` right after an escaped character (`a\\ #b`) is read as a comment, and
  so is a comment right after `)`.
- A wrapped command with an `sd` word that is not sd is refused
  (`xargs rg -n sd -e 'a\\nb'`).
The rule in CLAUDE.md still holds where the hook is silent.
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
    """Drop each backslash-newline the shell drops: unquoted or inside double
    quotes, when the backslash is not itself escaped. Single quotes and
    `$'...'` keep it. So that shlex can read the result, a `#` comment is
    dropped and an escaped quote in `$'...'` becomes `'"'"'`."""
    out = []
    i = 0
    state = ""  # "", "'", '"', "$'"
    while i < len(command):
        char = command[i]
        pair = command[i : i + 2]
        if state == "'":
            if char == "'":
                state = ""
        elif state == "$'":
            if pair == "\\'":
                out.append("'\"'\"'")
                i += 2
                continue
            if char == "\\" and len(pair) == 2:
                out.append(pair)
                i += 2
                continue
            if char == "'":
                state = ""
        elif char == "\\" and len(pair) == 2:
            if pair == "\\\n":
                i += 2
                continue
            out.append(pair)
            i += 2
            continue
        elif state == '"':
            if char == '"':
                state = ""
        elif pair == "$'":
            state = "$'"
            out.append(pair)
            i += 2
            continue
        elif char in "'\"":
            state = char
        elif char == "#" and (not out or out[-1][-1] in " \t\n;&|("):
            end = command.find("\n", i)
            i = len(command) if end == -1 else end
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
