#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Environment helpers shared by the test suites that run as pre-commit hooks.

Deliberately dependency-free and named without a `test_` prefix: unittest's
default discovery pattern is `test*.py`, so a shared helper living under that
name would be collected as a test module. It is also intentionally separate
from `scripts/test_utils.py`, whose audience is the interactive
`manual-test-*.py` scripts rather than the hook suites.
"""

from __future__ import annotations

import os


def scrubbed_git_env() -> dict[str, str]:
    """The ambient environment with every `GIT_*` variable removed.

    Load-bearing, and the reason is two defects the hook suites caused rather
    than caught. Git exports `GIT_DIR`, `GIT_INDEX_FILE`, `GIT_PREFIX` and
    friends to the processes it runs, so when these tests execute as the
    `verify-crlf-guard`, `verify-cargo-lock-guard` or
    `verify-cargo-lock-refresher` hook they inherit a pointer to the HOST
    repository. `subprocess.run(..., cwd=<fixture>)` does not undo that: `cwd`
    moves the working directory, while `GIT_DIR`/`GIT_INDEX_FILE` still name
    the real repository, and git believes the explicit variables.

    Observed in `scripts/test_check_cargo_lock.py`: the fixtures ran `git
    config user.name/user.email`, `commit.gpgsign false` and `core.hooksPath
    .git/no-hooks` intending a throwaway repo, and wrote into the SHARED config
    of this one, which every worktree reads. Three commits were authored `Test
    <test@example.invalid>`, GPG signing was silently disabled, and hooks
    pointed at a directory that does not exist, so later commits skipped every
    gate. A stray fixture commit also landed on the branch.

    Observed in `scripts/test_check_crlf.py`: the scratch fixture's own `git
    add -A` read the empty scratch tree and wrote the result into the HOST
    index, recording every tracked file in this repository as deleted. It
    happened exactly once, staging 9655 phantom deletions during an unrelated
    commit; the working tree was untouched and `git reset` restored it, but the
    commit was blocked and the cause looked nothing like its origin.

    Scrubbing the whole `GIT_*` namespace rather than a hand-list of known
    names is deliberate: `GIT_WORK_TREE`, `GIT_OBJECT_DIRECTORY` and
    `GIT_ALTERNATE_OBJECT_DIRECTORIES` reach the same repository by other
    routes, and a future git may add more.

    The hazard is not limited to fixtures that call git directly. Anything a
    fixture spawns may call git in turn -- a build script, a release script, a
    future edit to a script already under test -- so every subprocess a hook
    suite starts should be handed this environment rather than the ambient one.
    """

    return {key: value for key, value in os.environ.items() if not key.startswith("GIT_")}
