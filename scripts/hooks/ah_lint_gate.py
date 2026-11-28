#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Run `ah lint` for the milestone hooks, building `ah` only when a commit needs it.

    ah_lint_gate.py lint FILE...                 # milestone-lint
    ah_lint_gate.py status-gate MILESTONE_FILE   # milestone-status-gate

Both hooks used to build `ah-cli` unconditionally and then `exec` the fresh
binary, because a stale `target/debug/ah` once lint-gated with rules 17 days
old. That is right for a commit that changes the linter and wrong for the
commonest commit that reaches these hooks, one that edits a milestone file:
a cold debug build of the `ah-cli` graph wrote about 10 GiB and took a fleet
manager's Mac from 11G to 1.2G free
(issues/2026-11-08-the-milestone-hooks-build-ah-for-a-docs-only-commit-and-no-
hook-checks-free-disk-before-cargo.org). So:

* A commit that stages only documentation (`specs/`, `docs/`, `milestones/`,
  `issues/`, `*.md`, `*.org`) builds no Rust. It lints with the `ah` already in
  the target directory when that binary is newer than every tracked file
  that is not documentation, so it cannot predate the rules it enforces. Without
  such a binary the lint is deferred, loudly, to CI (`prek run --all-files`
  runs it there with a clean index, which is not a docs-only commit) and
  `just lint-milestone-files`.
* Any other run (a commit that stages code, or no staged change at all, as in
  CI) builds `ah` first, unconditionally, as before: `--locked` so the
  cross-platform Cargo.lock is never rewritten, into `$CARGO_TARGET_DIR`
  (default `target`). Before the build starts, `cargo_disk_guard` refuses a
  filesystem below the free-space floor.

Usable as a library: `main(argv, env)` returns the exit status instead of
exiting, and `is_docs_only`, `staged_paths` and `binary_is_fresh` are plain
functions.
"""

from __future__ import annotations

import os
import subprocess
import sys
from collections.abc import Mapping, Sequence
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import cargo_disk_guard  # noqa: E402

#: Directory prefixes whose contents are documentation.
DOCS_DIRECTORIES = ("specs/", "docs/", "milestones/", "issues/")

#: Suffixes that make a file documentation wherever it lives.
DOCS_SUFFIXES = (".md", ".org")

#: Pathspecs selecting what is *not* documentation, for `git ls-files`: the
#: inverse of `is_docs_only`. `**/` matches zero or more directories under glob
#: magic.
NON_DOCS_PATHSPEC = (
    ".",
    *(f":(exclude){directory}" for directory in DOCS_DIRECTORIES),
    *(f":(exclude,glob)**/*{suffix}" for suffix in DOCS_SUFFIXES),
)

BUILD_COMMAND = ("cargo", "build", "--locked", "-p", "ah-cli", "--bin", "ah")


def is_docs_only(paths: Sequence[str]) -> bool:
    """True when `paths` is non-empty and every path is documentation.

    An empty list is not docs-only: nothing staged means a run outside a commit
    (CI's `--all-files`), where the gate must keep gating.
    """
    return bool(paths) and all(
        path.startswith(DOCS_DIRECTORIES) or path.endswith(DOCS_SUFFIXES) for path in paths
    )


def _git(*args: str) -> str | None:
    """Stdout of a git command in the current directory, None if it fails."""
    try:
        done = subprocess.run(["git", *args], check=False, text=True, capture_output=True)
    except OSError:
        return None
    return done.stdout if done.returncode == 0 else None


def staged_paths() -> list[str]:
    """Every path the index changes against HEAD, deletions included, renames as add + delete.

    Empty when git cannot say, which the caller treats as "build": failing
    toward the gate that runs is the safe direction.
    """
    out = _git("diff", "--cached", "--name-only", "--no-renames", "-z")
    return [path for path in (out or "").split("\0") if path]


def binary_path(env: Mapping[str, str]) -> Path:
    """Where `cargo build` puts `ah`: `$CARGO_TARGET_DIR/debug/ah`, `target` when unset."""
    exe = "ah.exe" if os.name == "nt" else "ah"
    return Path(env.get("CARGO_TARGET_DIR") or "target") / "debug" / exe


def binary_is_fresh(binary: Path) -> bool:
    """True when `binary` exists and is not older than any tracked non-docs file.

    File modification times, not commit dates: a commit made last week and
    pulled today has a week-old date but a file written today, and a branch
    switch rewrites the files it changes. Either leaves a binary built before
    it older than the files, which is exactly the stale binary (17 days old,
    predating the rules it enforced) the gate must not trust. Unstaged edits
    count too. When git cannot list the files the binary is not trusted.
    """
    if not binary.is_file():
        return False
    listing = _git("ls-files", "-z", "--", *NON_DOCS_PATHSPEC)
    if listing is None:
        return False
    built = binary.stat().st_mtime
    for name in filter(None, listing.split("\0")):
        try:
            if os.lstat(name).st_mtime > built:
                return False
        except OSError:
            continue  # tracked but deleted in the working tree: nothing to be older than
    return True


def _status(returncode: int) -> int:
    """A shell-style exit status: a signal death is 128 + the signal."""
    return 128 - returncode if returncode < 0 else returncode


def main(argv: Sequence[str] | None = None, env: Mapping[str, str] | None = None) -> int:
    """Run the hook; returns the status the hook exits with."""
    args = list(sys.argv[1:] if argv is None else argv)
    env = os.environ if env is None else env
    if not args or args[0] not in ("lint", "status-gate"):
        print("usage: ah_lint_gate.py (lint FILE... | status-gate MILESTONE_FILE)", file=sys.stderr)
        return 2
    mode, operands = args[0], args[1:]
    lint_argv = ["lint", *(["--status-gate"] if mode == "status-gate" else []), *operands]
    binary = binary_path(env)

    if is_docs_only(staged_paths()):
        if not binary_is_fresh(binary):
            print(
                f"ah lint deferred: this commit stages only documentation, so no cargo build is started,\n"
                f"and there is no {binary} newer than the last code change to lint with.\n"
                "CI lints every milestone file; to lint now, run `just lint-milestone-files`.",
                file=sys.stderr,
            )
            return 0
    else:
        try:
            warning = cargo_disk_guard.check(Path(env.get("CARGO_TARGET_DIR") or "target"), env)
        except cargo_disk_guard.GuardError as error:
            print(f"cargo disk guard: {error}", file=sys.stderr)
            return cargo_disk_guard.EXIT_REFUSED
        if warning:
            print(warning, file=sys.stderr)
        built = subprocess.run(BUILD_COMMAND, check=False, stdout=subprocess.DEVNULL)
        if built.returncode != 0:
            return _status(built.returncode)

    return _status(subprocess.run([str(binary), *lint_argv], check=False).returncode)


if __name__ == "__main__":
    sys.exit(main())
