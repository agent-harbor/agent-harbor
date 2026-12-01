#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# cspell:ignore incognito strerror
"""Token-exact check of an ``ah ask`` command line (protocol section 7, Appendix A).

Why this exists: hard rule 1 of ``experiment/protocol.md`` says only
``ah ask --deep-think`` (alias ``--pro``) is ever run, on a fresh
(``--incognito``) chat, non-interactively, with a 3600 s timeout. A wrong
command wastes a scarce Pro submission or, worse, silently runs a weaker
modality. The check therefore runs before every submission, and again over the
submission log afterwards.

Why *token*-exact: the first draft tested substrings, and ``--pro`` is a
substring of ``--prompt-file``, which every command carries. A command with no
``--deep-think`` at all passed. Here a flag counts only as a whole argv token
(``--flag`` or ``--flag=value``), never as part of another token.

Fail closed. Anything the check cannot interpret (unbalanced quotes, a bare
``--`` that would hide later tokens, a repeated single-valued flag, a value on
a boolean flag) is a violation, never a pass.

Library use::

    from check_cmd import check, check_log_line
    violations = check(["ah", "ask", "--deep-think", ...])   # [] means may run

Command line (exit 0 only when the command is clean)::

    python3 -I check_cmd.py "<command line>"          # one shell-quoted string
    python3 -I check_cmd.py ah ask --deep-think ...   # or the argv itself
    python3 -I check_cmd.py --log experiment/submission-log.tsv
    python3 -I check_cmd.py --prompt-sha256 <hex> "<command line>"

The submission log format is protocol section 6 (``LOG_COLUMNS`` below).
"""

from __future__ import annotations

import hashlib
import re
import shlex
import sys
from pathlib import Path

# Protocol section 7, "Mechanical check before every run". Each of these would
# change what is asked, of whom, or how (weaker modality, resumed chat, fan-out,
# credentials, remote server, service filters).
FORBIDDEN = frozenset({
    "--instant", "--think", "--xthink", "--deep-research", "--allow-login",
    "--continue-session", "--session", "--all", "--with-agents",
    "--only-agents", "--include", "--exclude", "--api-base-url",
    # Appendix A: each would turn isolation off or pick a model by hand.
    "--no-incognito", "--temporary", "--model",
})
# Exactly one of these must be present (``--pro`` is the alias of ``--deep-think``).
MODALITY_FLAGS = ("--deep-think", "--pro")
REQUIRED_FLAGS = ("--non-interactive", "--timeout", "--service", "--incognito")
BOOLEAN_FLAGS = frozenset({"--deep-think", "--pro", "--non-interactive", "--incognito"})
# Appendix A's ONCE: each of these may appear at most once. (The modality pair is
# counted together below; ``--incognito`` has its own message.)
SINGLE_VALUED = frozenset({"--timeout", "--service", "--non-interactive"})
REQUIRED_TIMEOUT = "3600"  # protocol C3: deep-think does not raise the 120 s default
ALLOWED_SERVICES = ("chatgpt", "gemini")
SERVICE_CODES = {"chatgpt": "CG", "gemini": "GM"}
# The only values Appendix A accepts after ``--incognito=``; the bare flag is
# handled apart (``inline is None``).
_TRUE_VALUES = frozenset({"true", "yes"})
_FALSE_WORDS = frozenset({"false", "no", "0", "off"})

# Protocol section 6, in order.
LOG_COLUMNS = (
    "utc_start", "utc_end", "host", "profile", "service", "cell", "attempt",
    "block_order", "modality", "modality_observed", "driver", "ah_version",
    "prompt_sha256", "input_sha256", "command", "args_check", "exit_code",
    "answer_path", "bytes", "status", "conversation_id",
)
_STATUS = re.compile(r"^(ok|rejected:.+|blocked:.+|failed:.+)$")


class CheckError(Exception):
    """The input is not something the checker can be asked about (bad file)."""


def split_command(command: str | list[str]) -> list[str]:
    """Argv of ``command``: a list is taken as is, a string is ``shlex``-split.

    Raises ``ValueError`` on unbalanced quotes; ``check`` turns that into a
    violation.
    """
    if isinstance(command, str):
        return shlex.split(command)
    return list(command)


def _flag_table(argv: list[str]) -> dict[str, list[tuple[str | None, str | None]]]:
    """name -> [(inline value after ``=`` or None, next token or None), ...].

    Every token beginning with ``--`` is a flag candidate, including one that
    sits in a value position (``--timeout --instant``): failing closed is
    cheaper than guessing which tokens ``ah`` would consume as values.
    """
    flags: dict[str, list[tuple[str | None, str | None]]] = {}
    for i, tok in enumerate(argv):
        if not tok.startswith("--") or tok == "--":
            continue
        name, eq, val = tok.partition("=")
        nxt = argv[i + 1] if i + 1 < len(argv) else None
        flags.setdefault(name, []).append((val if eq else None, nxt))
    return flags


def _value_of(occurrence: tuple[str | None, str | None]) -> str | None:
    inline, nxt = occurrence
    return inline if inline is not None else nxt


def used_service(argv: list[str]) -> str | None:
    """The value of ``--service`` (first occurrence), or None."""
    occ = _flag_table(argv).get("--service")
    return _value_of(occ[0]) if occ else None


def check(command: str | list[str]) -> list[str]:
    """Return the violations; an empty list means the command may run."""
    try:
        argv = split_command(command)
    except ValueError as e:
        return [f"command cannot be split into tokens: {e}"]
    if argv[:2] != ["ah", "ask"]:
        return ["not an `ah ask` command"]
    if "--" in argv:
        return ["bare `--` hides later tokens from the check"]
    flags = _flag_table(argv[2:])
    bad: list[str] = []

    present = [f for f in MODALITY_FLAGS if f in flags]
    n_modality = sum(len(flags[f]) for f in present)
    if n_modality != 1:
        bad.append("need exactly one of --deep-think / --pro, once "
                   f"(found {n_modality})")
    bad += [f"forbidden {f}" for f in sorted(FORBIDDEN & flags.keys())]

    for need in REQUIRED_FLAGS:
        if need not in flags:
            bad.append(f"missing {need}")

    for name in sorted(BOOLEAN_FLAGS & flags.keys()):
        for inline, nxt in flags[name]:
            if name == "--incognito":
                # `--incognito=no` or `--incognito no` would turn isolation off.
                if inline is not None and inline.lower() not in _TRUE_VALUES:
                    bad.append("--incognito must not be switched off")
                elif inline is None and nxt is not None and nxt.lower() in _FALSE_WORDS:
                    bad.append("--incognito must not be switched off")
            elif inline is not None:
                bad.append(f"{name} takes no value")
    if "--incognito" in flags and len(flags["--incognito"]) > 1:
        bad.append("--incognito given more than once")

    for name in sorted(SINGLE_VALUED & flags.keys()):
        if len(flags[name]) > 1:
            bad.append(f"{name} given more than once")
    if "--timeout" in flags and _value_of(flags["--timeout"][0]) != REQUIRED_TIMEOUT:
        bad.append(f"--timeout must be {REQUIRED_TIMEOUT}")
    if "--service" in flags and _value_of(flags["--service"][0]) not in ALLOWED_SERVICES:
        bad.append("--service must be chatgpt or gemini")
    return bad


# --------------------------------------------------------------------------
# Prompt hash (protocol section 7, last sentence)
# --------------------------------------------------------------------------
def prompt_file_of(command: str | list[str]) -> str | None:
    """The value of ``--prompt-file``, or None when there is none."""
    occ = _flag_table(split_command(command)).get("--prompt-file")
    return _value_of(occ[0]) if occ else None


def _prompt_file_count(command: str | list[str]) -> int:
    return len(_flag_table(split_command(command)).get("--prompt-file", []))


def check_prompt_sha256(command: str | list[str], expected: str,
                        base: Path | None = None) -> list[str]:
    """Violations when the prompt file's sha256 differs from ``expected``
    (the value in ``inputs-manifest.md``). A relative path resolves against ``base``."""
    try:
        name = prompt_file_of(command)
    except ValueError as e:
        return [f"command cannot be split into tokens: {e}"]
    if name is None:
        return ["no --prompt-file to hash"]
    if _prompt_file_count(command) != 1:  # Appendix A: "need exactly one --prompt-file"
        return ["need exactly one --prompt-file"]
    path = Path(name) if base is None else base / name
    try:
        digest = hashlib.sha256(path.read_bytes()).hexdigest()
    except OSError as e:
        return [f"cannot read prompt file {name}: {e.strerror or e}"]
    if digest != expected.lower():
        return [f"prompt file sha256 {digest} differs from expected {expected.lower()}"]
    return []


# --------------------------------------------------------------------------
# Submission log (protocol section 6)
# --------------------------------------------------------------------------
def check_log_line(line: str) -> list[str]:
    """Violations in one tab-separated submission-log line.

    Re-runs ``check`` on the logged ``command`` and cross-checks the fields
    derived from it: ``args_check`` must say ``ok`` exactly when the command
    passes, ``modality`` must be ``deep-think`` (``--pro`` is its alias), the
    ``service`` column and the cell id's service code must match ``--service``,
    and ``status`` must be one of the four forms. Blank lines, comment lines and
    the header line return no violations (use ``check_log`` for a whole file).
    """
    stripped = line.rstrip("\r\n")
    if not stripped.strip() or stripped.startswith("#"):
        return []
    if stripped.split("\t", 1)[0] == LOG_COLUMNS[0]:
        return []
    cols = stripped.split("\t")
    if len(cols) != len(LOG_COLUMNS):
        return [f"expected {len(LOG_COLUMNS)} tab-separated columns, found {len(cols)}"]
    row = dict(zip(LOG_COLUMNS, cols))
    bad = [f"command: {v}" for v in check(row["command"])]
    passes = not bad
    if passes and row["args_check"] != "ok":
        bad.append(f"args_check is {row['args_check']!r} but the command passes")
    if not passes and row["args_check"] == "ok":
        bad.append("args_check says ok but the command fails the check")
    if row["modality"] != "deep-think":
        bad.append(f"modality is {row['modality']!r}, must be deep-think")
    if passes:
        argv = split_command(row["command"])
        svc = used_service(argv[2:])
        code = SERVICE_CODES.get(svc or "")
        if row["service"] not in (svc, code):
            bad.append(f"service column {row['service']!r} does not match --service {svc}")
        # Cell ids are <cluster>-<format>-<service>-<rep>; probes are PR-<what>-<service>.
        parts = row["cell"].split("-")
        if len(parts) >= 3 and parts[2] != code:
            bad.append(f"cell {row['cell']!r} names service {parts[2]!r}, command uses {code}")
    if not _STATUS.match(row["status"]):
        bad.append(f"status {row['status']!r} is not ok / rejected:<r> / blocked:<r> / failed:<r>")
    if not row["command"].strip():
        bad.append("empty command column")
    return bad


def check_log(text: str) -> dict[int, list[str]]:
    """Violations per 1-based line number of a whole submission log."""
    out: dict[int, list[str]] = {}
    for n, line in enumerate(text.splitlines(), 1):
        v = check_log_line(line)
        if v:
            out[n] = v
    return out


def check_log_file(path: Path) -> dict[int, list[str]]:
    try:
        return check_log(path.read_text(encoding="utf-8"))
    except OSError as e:
        raise CheckError(f"cannot read {path}: {e.strerror or e}") from e


# --------------------------------------------------------------------------
# CLI
# --------------------------------------------------------------------------
def main(argv: list[str] | None = None) -> int:
    args = list(sys.argv[1:] if argv is None else argv)
    try:
        if args[:1] == ["--log"]:
            if len(args) != 2:
                print("usage: check_cmd.py --log FILE", file=sys.stderr)
                return 2
            problems = check_log_file(Path(args[1]))
            for n, vs in sorted(problems.items()):
                for v in vs:
                    print(f"line {n}: {v}")
            print(f"{len(problems)} bad line(s)" if problems else "ok")
            return 1 if problems else 0
        expected = None
        if args[:1] == ["--prompt-sha256"]:
            if len(args) < 3:
                print("usage: check_cmd.py --prompt-sha256 HEX COMMAND...", file=sys.stderr)
                return 2
            expected, args = args[1], args[2:]
        if not args:
            print("usage: check_cmd.py COMMAND-LINE | ah ask ARGS... | --log FILE", file=sys.stderr)
            return 2
        command: str | list[str] = args[0] if len(args) == 1 else args
        problems = check(command)
        if expected is not None:
            problems += check_prompt_sha256(command, expected)
        print("\n".join(problems) or "ok")
        return 1 if problems else 0
    except CheckError as e:
        print(f"error: {e}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    sys.exit(main())
