#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Gate: the meat of a database migration file is immutable; only its comments
# and formatting may change.
#
# Why this exists
# ---------------
# The migration runner records a checksum of every migration file when it
# applies it and refuses to open a database whose file no longer matches
# ("was previously applied but has been modified"). Between 2026-02 and
# 2026-09 issued migrations were edited in place five separate times (comment
# rewrites, relocated backfills, a back-dated version), and each edit needed a
# bespoke checksum-rewrite shim so already-migrated databases could still be
# opened; commit 401c94800 bricked every installation with a comment-only
# edit. The chain was flattened into one genesis migration, every shim
# deleted, and the checksum redefined over the *normalized* SQL — comments
# stripped, whitespace canonicalized, literals kept byte for byte — so that
# explanatory comments can be improved without touching what any database
# recorded (see docs/Database-Migrations.md). This hook is one half of the
# guarantee that in-place meat edits never happen again; the other half is
# `crates/ah-local-db/tests/migration_policy.rs`, which pins the normalized
# checksum of every migration file and rejects back-dated versions.
#
# What it checks
# --------------
# For every staged change under a migration root:
#   * an added `.sql` file must carry a version above every migration already
#     in its directory (forward-only);
#   * a modified file must normalize to exactly what it normalized to before
#     (a comment-only or formatting-only edit); anything else is refused with
#     the fix spelled out: revert the meat and add a NEW migration;
#   * a deletion, rename or type change is always refused.
#
# `normalize_sql` below is a line-for-line port of
# `ah_local_db::migrations::normalize_migration_sql`
# (crates/ah-db-migrations/src/normalize.rs), where the rules are documented. Both
# implementations are run over `tests/fixtures/sql-normalization/` by their
# respective test suites; change them together.
#
# `--diff-range A..B` checks a pushed range instead of the index (for CI).
# `--checksum FILE...` prints the normalized SHA-384 of each file in the
# format of `crates/ah-local-db/tests/fixtures/migration_checksums.sha384`.

from __future__ import annotations

import argparse
import hashlib
import subprocess
import sys
from collections.abc import Callable
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]

# Repository-relative directories governed by the policy. Keep in sync with
# `PINNED_MIGRATION_ROOTS` in crates/ah-local-db/tests/migration_policy.rs.
MIGRATION_ROOTS: tuple[str, ...] = (
    "crates/ah-local-db/migrations/",
    "crates/ah-notification-routing/migrations/",
)

POLICY = (
    "The meat of a database migration is immutable once committed; only its comments\n"
    "and formatting may change (docs/Database-Migrations.md):\n"
    "  * the runner validates a checksum of the NORMALIZED SQL (comments stripped,\n"
    "    whitespace collapsed, literals and quoted identifiers kept verbatim) of every\n"
    "    applied migration on each open, so a changed statement, keyword, literal or\n"
    "    identifier makes every already-migrated database refuse to start;\n"
    "  * never rename or delete an existing migration file;\n"
    "  * ship schema changes as a NEW migration whose version is greater than\n"
    "    every existing one (forward-only, no back-dating);\n"
    "  * then append its normalized checksum (`python3\n"
    "    scripts/hooks/check-migrations-append-only.py --checksum <files>`) to\n"
    "    crates/ah-local-db/tests/fixtures/migration_checksums.sha384 and update\n"
    "    MIGRATION_CHECKSUM_MANIFEST_SHA384 in crates/ah-local-db/tests/migration_policy.rs.\n"
    "Restore the statements of the files listed above (comment and whitespace edits may\n"
    "stay) and try again. A deliberate, reviewed exception (a schema reset such as the\n"
    "2026-09 genesis flattening) is committed with `SKIP=migrations-append-only` and must\n"
    "be called out in the commit message; the pin test in migration_policy.rs still has\n"
    "to be updated with it."
)

# ---------------------------------------------------------------------------
# SQL normalization (port of ah_local_db::migrations::normalize_migration_sql)
# ---------------------------------------------------------------------------

# Whitespace outside literals: space, tab, LF, CR, VT, FF. ASCII only, on
# purpose, so this cannot drift from the Rust implementation.
SQL_WHITESPACE = frozenset(" \t\n\r\x0b\x0c")


def _continues_identifier(ch: str) -> bool:
    """A character that can continue an unquoted identifier: ASCII
    alphanumerics, `_`, `$` and everything non-ASCII."""
    return ch.isascii() and ch.isalnum() or ch == "_" or ch == "$" or ord(ch) >= 0x80


def normalize_sql(sql: str) -> str:
    """Comments removed, inter-token whitespace collapsed to one space, edges
    trimmed; string literals, E-strings, dollar-quoted strings and quoted
    identifiers (`"`, backtick, `[]`) copied verbatim. Block comments do not
    nest; an unterminated comment or literal runs to the end of the input.
    See `normalize_migration_sql` in crates/ah-db-migrations/src/normalize.rs for
    the rationale behind every rule."""
    n = len(sql)
    out: list[str] = []
    pending_space = False
    i = 0

    def emit(start: int, end: int) -> None:
        nonlocal pending_space
        if pending_space and out:
            out.append(" ")
        pending_space = False
        out.append(sql[start:end])

    def end_of_doubled_quote(start: int, quote: str) -> int:
        j = start + 1
        while j < n:
            if sql[j] == quote:
                if j + 1 < n and sql[j + 1] == quote:
                    j += 2
                    continue
                return j + 1
            j += 1
        return n

    def end_of_escape_string(quote: int) -> int:
        j = quote + 1
        while j < n:
            ch = sql[j]
            if ch == "\\":
                j += 2
            elif ch == "'":
                if j + 1 < n and sql[j + 1] == "'":
                    j += 2
                    continue
                return j + 1
            else:
                j += 1
        return n

    def dollar_tag_end(start: int) -> int | None:
        j = start + 1
        if j < n and (sql[j].isascii() and sql[j].isalpha() or sql[j] == "_"):
            j += 1
            while j < n and (sql[j].isascii() and sql[j].isalnum() or sql[j] == "_"):
                j += 1
        return j + 1 if j < n and sql[j] == "$" else None

    def find(needle: str, start: int) -> int:
        return sql.find(needle, start)

    while i < n:
        ch = sql[i]
        nxt = sql[i + 1] if i + 1 < n else None
        after_identifier = i > 0 and _continues_identifier(sql[i - 1])
        tag_end = dollar_tag_end(i) if ch == "$" and not after_identifier else None
        if ch in SQL_WHITESPACE:
            pending_space = True
            i += 1
        elif ch == "-" and nxt == "-":
            pending_space = True
            k = find("\n", i + 2)
            i = n if k < 0 else k
        elif ch == "/" and nxt == "*":
            pending_space = True
            k = find("*/", i + 2)
            i = n if k < 0 else k + 2
        elif ch in ("'", '"', "`"):
            end = end_of_doubled_quote(i, ch)
            emit(i, end)
            i = end
        elif ch == "[":
            k = find("]", i + 1)
            end = n if k < 0 else k + 1
            emit(i, end)
            i = end
        elif ch in ("E", "e") and nxt == "'" and not after_identifier:
            end = end_of_escape_string(i + 1)
            emit(i, end)
            i = end
        elif tag_end is not None:
            tag = sql[i:tag_end]
            k = find(tag, tag_end)
            end = n if k < 0 else k + len(tag)
            emit(i, end)
            i = end
        else:
            emit(i, i + 1)
            i += 1
    return "".join(out)


def sql_checksum(sql: str) -> str:
    """Lowercase hex SHA-384 of the normalized SQL, as recorded by the runner
    and pinned in migration_checksums.sha384."""
    return hashlib.sha384(normalize_sql(sql).encode("utf-8")).hexdigest()


# ---------------------------------------------------------------------------
# Change classification
# ---------------------------------------------------------------------------


def is_migration_path(path: str) -> bool:
    return any(path.startswith(root) for root in MIGRATION_ROOTS)


def version_of(path: str) -> int | None:
    """The numeric `<version>_` prefix of a migration file name, if any."""
    name = path.rsplit("/", 1)[-1]
    version, sep, _ = name.partition("_")
    if not sep or not version.isdigit():
        return None
    return int(version)


def _decode(blob: bytes) -> str | None:
    try:
        return blob.decode("utf-8")
    except UnicodeDecodeError:
        return None


def violations(
    name_status: str,
    versions: Callable[[str, bytes], tuple[bytes, bytes]],
    existing_versions: Callable[[str], list[int]],
) -> list[str]:
    """Return one human-readable line per disallowed change.

    `name_status` is `git diff --name-status -z` output: NUL-separated records
    of `<status>\\0<path>` (or `<status>\\0<old>\\0<new>` for renames/copies).
    `versions(path)` returns the old and new bytes of a modified file, and
    `existing_versions(directory)` the migration versions already committed in
    that directory. Copies (`C`, the source is untouched) are allowed;
    additions must be forward-only; modifications must be comment-only;
    anything else touching a migration root is refused.
    """
    fields = list(name_status.split("\0"))
    problems: list[str] = []
    index = 0
    while index < len(fields):
        status = fields[index]
        if status == "":
            index += 1
            continue
        kind = status[0]
        if kind in ("R", "C"):
            old, new = fields[index + 1], fields[index + 2]
            index += 3
            if kind == "R" and (is_migration_path(old) or is_migration_path(new)):
                problems.append(f"renamed  {old} -> {new}")
            continue
        path = fields[index + 1]
        index += 2
        if not is_migration_path(path):
            continue
        if kind == "A":
            if not path.endswith(".sql"):
                continue
            version = version_of(path)
            directory = path.rsplit("/", 1)[0]
            highest = max(existing_versions(directory), default=None)
            if version is None:
                problems.append(f"added    {path} (file name must be `<version>_<description>`)")
            elif highest is not None and version <= highest:
                problems.append(
                    f"added    {path} (version {version} is not above the highest existing "
                    f"version {highest}; migrations are forward-only)"
                )
            continue
        if kind == "M":
            old_blob, new_blob = versions(path)
            old_text, new_text = _decode(old_blob), _decode(new_blob)
            if old_text is None or new_text is None:
                problems.append(f"modified {path} (not valid UTF-8; cannot verify it is comment-only)")
            elif normalize_sql(old_text) != normalize_sql(new_text):
                problems.append(f"modified {path} (the change is not limited to comments or whitespace)")
            continue
        label = {"D": "deleted", "T": "type-changed"}.get(kind, f"changed ({status})")
        problems.append(f"{label:<9}{path}")
    return problems


# ---------------------------------------------------------------------------
# git plumbing
# ---------------------------------------------------------------------------


def _git(*args: str, binary: bool = False) -> bytes | str:
    return subprocess.run(
        ["git", *args],
        cwd=ROOT,
        check=True,
        capture_output=True,
        text=not binary,
    ).stdout


def diff_endpoints(diff_range: str | None) -> tuple[str, str | None]:
    """The revision holding the old content and the one holding the new
    content (`None` = the staged index)."""
    if diff_range is None:
        return "HEAD", None
    if "..." in diff_range:
        base, _, head = diff_range.partition("...")
        merge_base = str(_git("merge-base", base, head)).strip()
        return merge_base, head
    base, sep, head = diff_range.partition("..")
    if not sep:
        raise SystemExit(f"--diff-range must be `A..B` or `A...B`, got {diff_range!r}")
    return base, head


def staged_name_status(diff_range: str | None) -> str:
    command = ["diff", "--name-status", "-z", "--no-renames"]
    if diff_range:
        command.append(diff_range)
    else:
        command.append("--cached")
    command.extend(["--", *MIGRATION_ROOTS])
    return str(_git(*command))


def blob(revision: str | None, path: str) -> bytes:
    spec = f":{path}" if revision is None else f"{revision}:{path}"
    return bytes(_git("show", spec, binary=True))


def committed_versions(revision: str, directory: str) -> list[int]:
    listing = str(_git("ls-tree", "--name-only", "-z", revision, "--", f"{directory}/"))
    versions = []
    for entry in listing.split("\0"):
        if entry.endswith(".sql"):
            version = version_of(entry)
            if version is not None:
                versions.append(version)
    return versions


def print_checksums(paths: list[str]) -> int:
    for path in paths:
        text = Path(path).read_bytes().decode("utf-8")
        try:
            relative = Path(path).resolve().relative_to(ROOT).as_posix()
        except ValueError:
            relative = path
        print(f"{sql_checksum(text)}  {relative}")
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--diff-range",
        help="check this commit range (e.g. origin/main..HEAD) instead of the staged index",
    )
    parser.add_argument(
        "--checksum",
        action="store_true",
        help="print the normalized SHA-384 of each given file instead of checking git",
    )
    parser.add_argument("paths", nargs="*", help="files for --checksum; otherwise ignored")
    arguments = parser.parse_args()
    if arguments.checksum:
        return print_checksums(arguments.paths)
    old_revision, new_revision = diff_endpoints(arguments.diff_range)
    problems = violations(
        staged_name_status(arguments.diff_range),
        lambda path: (blob(old_revision, path), blob(new_revision, path)),
        lambda directory: committed_versions(old_revision, directory),
    )
    if not problems:
        return 0
    print(
        "migrations-append-only: refusing changes to the meat of existing migration files:",
        file=sys.stderr,
    )
    for problem in problems:
        print(f"  {problem}", file=sys.stderr)
    print(POLICY, file=sys.stderr)
    return 1


if __name__ == "__main__":
    sys.exit(main())
