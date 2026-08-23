#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# prek hook: refuse a commit that introduces CRLF line endings into a file
# that the repository stores with LF.
#
# Why this exists
# ---------------
# Shell redirects on Windows (`cmd > file`, PowerShell `Out-File`,
# `Set-Content`, and Python's default text-mode `open(..., "w")`) rewrite a
# whole file with CRLF terminators. Git then reports every line of that file
# as changed. This has happened repeatedly on this repository; one such
# rewrite inflated a review diff to 13933 insertions against a real change of
# 910 lines, which is large enough that the real change stops being reviewable.
#
# `.gitattributes` carries `* text=auto eol=lf`, so git normalises on `git
# add` and this situation should not arise. This hook is the belt to that
# suspender: it catches the case where the attribute does not apply (an
# explicitly `-text` path, a `--no-renormalize` add, a stale checkout whose
# index predates the attribute) and, more importantly, it names the file and
# says what happened rather than leaving a reviewer to notice a suspicious
# line count.
#
# The rule is deliberately narrow, so it produces no false positives on files
# that are supposed to be CRLF:
#
#   * A file that HEAD already stores with CRLF is left alone. Only a
#     transition from "no CRLF in HEAD" to "CRLF in the working tree" is
#     refused.
#   * A file whose `.gitattributes` resolve to `eol=crlf` or to `-text`
#     (binary) is left alone. `dev-bin/cargo.cmd` is the live example:
#     cmd.exe requires CRLF.
#   * A file git considers binary is left alone.
#
# Written in Python rather than a bash one-liner for the same reason as
# check-merge-conflict.py: prek on Windows funnels the entry through an outer
# `bash -c "cmd file1 file2 ..."`, and paths containing shell-syntax
# characters (`(` in SolidJS route groups) kill that outer parse before the
# hook runs. Python takes argv straight from CreateProcess.

from __future__ import annotations

import subprocess
import sys

# Files that are binary have no line endings to speak of; NUL is git's own
# binary heuristic and it is the one we reuse.
_NUL = b"\x00"


def _git(*args: str) -> subprocess.CompletedProcess:
    return subprocess.run(
        ["git", *args],
        capture_output=True,
        check=False,
    )


def head_blob(path: str) -> bytes | None:
    """Return the bytes HEAD stores for ``path``, or ``None`` if untracked."""

    result = _git("show", f"HEAD:{path}")
    if result.returncode != 0:
        return None
    return result.stdout


def eol_attribute(path: str) -> str:
    """Return the effective ``eol``/``text`` attribute word for ``path``.

    ``"crlf"`` when the path is declared CRLF, ``"binary"`` when it is
    declared ``-text``, and ``""`` when neither applies.
    """

    result = _git("check-attr", "text", "eol", "--", path)
    if result.returncode != 0:
        return ""
    attrs = result.stdout.decode("utf-8", "replace")
    for line in attrs.splitlines():
        # Format: "<path>: <attr>: <value>". The path may contain ": ", so
        # split from the right.
        parts = line.rsplit(": ", 2)
        if len(parts) != 3:
            continue
        _, attr, value = parts
        if attr == "eol" and value == "crlf":
            return "crlf"
        if attr == "text" and value == "unset":
            return "binary"
    return ""


def is_binary(data: bytes) -> bool:
    """Match git's own binary heuristic: a NUL in the first 8000 bytes."""

    return _NUL in data[:8000]


def has_crlf(data: bytes) -> bool:
    return b"\r\n" in data


def check(path: str) -> str | None:
    """Return a diagnostic when ``path`` newly introduces CRLF, else ``None``."""

    try:
        with open(path, "rb") as handle:
            worktree = handle.read()
    except OSError:
        # Deleted or unreadable between staging and the hook running.
        return None

    if not has_crlf(worktree):
        return None
    if is_binary(worktree):
        return None
    if eol_attribute(path) in ("crlf", "binary"):
        return None

    previous = head_blob(path)
    if previous is not None and has_crlf(previous):
        # Already CRLF in the repository; this hook is about the transition,
        # not about relitigating history.
        return None

    total = worktree.count(b"\n")
    crlf = worktree.count(b"\r\n")
    state = "a new file" if previous is None else "an LF file in HEAD"
    return (
        f"{path}: {crlf} of {total} lines end CRLF, but this is {state}.\n"
        f"    A whole-file CRLF rewrite makes every line show as changed and "
        f"buries the real diff.\n"
        f"    It is almost always a shell redirect or a text-mode write on "
        f"Windows. Fix the writer\n"
        f"    (Python: pass newline=\"\\n\"; PowerShell: -NoNewline / write "
        f"bytes), then restore LF with:\n"
        f"        python3 scripts/hooks/check-crlf.py --fix {path}"
    )


def fix(path: str) -> bool:
    """Rewrite ``path`` with LF terminators. Returns True when it changed."""

    with open(path, "rb") as handle:
        data = handle.read()
    converted = data.replace(b"\r\n", b"\n")
    if converted == data:
        return False
    with open(path, "wb") as handle:
        handle.write(converted)
    return True


def main(argv: list[str]) -> int:
    if argv and argv[0] == "--fix":
        for path in argv[1:]:
            if fix(path):
                print(f"converted to LF: {path}")
        return 0

    failures = [message for message in (check(path) for path in argv) if message]
    for message in failures:
        print(f"CRLF introduced: {message}", file=sys.stderr)
    if failures:
        print(
            "\nRefusing the commit. See scripts/hooks/check-crlf.py for why.",
            file=sys.stderr,
        )
    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
