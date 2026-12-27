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
import re
from collections.abc import Mapping
from pathlib import Path

#: The names a hook-installer fixture's child processes inherit from the
#: ambient environment (specs/Repository-Git-Hooks.md, "Fixtures"). Only PATH
#: and the locale are taken from the caller; every other name the child gets
#: is set by `fixture_env` itself or named by the test.
FIXTURE_INHERITED_NAMES = ("PATH", "LANG", "LC_ALL")

_ENV_NAME = re.compile(r"[A-Za-z_][A-Za-z0-9_]*")


def fixture_env(
    root: Path, *, extra: Mapping[str, str] | None = None
) -> dict[str, str]:
    """The environment of a hook-installer fixture, built positively.

    The result is `env -i` plus an exact list of names: PATH and the locale
    from the caller, then HOME, the XDG base directories, TMPDIR and the git
    configuration belt (`GIT_CONFIG_GLOBAL` naming a file under `root`,
    `GIT_CONFIG_NOSYSTEM=1`, `GIT_TERMINAL_PROMPT=0`), all inside `root`, then
    the names the test passes in `extra`. Nothing else reaches the child: not
    `FACET_DISPATCHER` (the dispatcher's recursion guard, which a test run from
    inside a hook would otherwise inherit and trip), not `TMUX` or
    `TMUX_PANE`, not git's `GIT_DIR`/`GIT_INDEX_FILE` pointers to the host
    repository (see `scrubbed_git_env`), and not `PRE_COMMIT_*`. A test run
    from inside a hook therefore behaves as one run from a terminal.

    `extra` names are checked to be shell identifiers, so a typo cannot smuggle
    in a name no shell could read back. `root` must exist; the directories
    under it are created.
    """

    home = root / "home"
    names = {
        "HOME": home,
        "XDG_CONFIG_HOME": home / ".config",
        "XDG_CACHE_HOME": home / ".cache",
        "XDG_DATA_HOME": home / ".local" / "share",
        "XDG_STATE_HOME": home / ".local" / "state",
        "TMPDIR": root / "tmp",
    }
    for directory in names.values():
        directory.mkdir(parents=True, exist_ok=True)
    global_config = root / "gitconfig"
    if not global_config.exists():
        global_config.write_text(
            "[user]\n\tname = Hook Fixture\n\temail = hook-fixture@example.invalid\n"
            "[commit]\n\tgpgsign = false\n[tag]\n\tgpgsign = false\n"
            "[init]\n\tdefaultBranch = main\n[credential]\n\thelper =\n",
            encoding="utf-8",
        )
    env = {key: os.environ[key] for key in FIXTURE_INHERITED_NAMES if key in os.environ}
    env.update({key: str(value) for key, value in names.items()})
    env["GIT_CONFIG_GLOBAL"] = str(global_config)
    env["GIT_CONFIG_NOSYSTEM"] = "1"
    env["GIT_TERMINAL_PROMPT"] = "0"
    for key, value in (extra or {}).items():
        if not _ENV_NAME.fullmatch(key):
            raise ValueError(f"not an environment variable name: {key!r}")
        env[key] = value
    return env


def scrubbed_git_env() -> dict[str, str]:
    """The ambient environment with every `GIT_*` variable, every
    `PRE_COMMIT_*` variable and prek's skip lists removed.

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

    `SKIP` and `PREK_SKIP` go for the same reason one step further out: a hook
    suite runs *inside* a prek run, and two of them (`test_clippy_scope.py`,
    `test_clippy_push_gate.py`) start a prek of their own in a fixture
    repository. CI lints the whole workspace separately, so its hook pass is
    `SKIP=clippy prek run --all-files` (.github/workflows/ci.yml); inherited,
    that variable deletes the hook the fixture's own prek is asked to run, and
    prek reports `selector \`clippy\` did not match any hooks` -- a sentence
    about the fixture's config, which is correct, naming a cause that is not
    there. The suite passed locally and failed only in CI, which is the
    signature of an inherited variable rather than a defect in what is tested.
    A fixture's prek run is governed by the fixture, never by the outer run.

    `PRE_COMMIT_*` goes for the same reason again: prek exports the range it
    checks to every hook (`PRE_COMMIT_FROM_REF`, `PRE_COMMIT_TO_REF`, and for
    a push `PRE_COMMIT_REMOTE_*`), and a guard under test may read them.
    `check_milestone_tracker_format.py` lists `PRE_COMMIT_TO_REF`'s tree when
    it is set, so under `prek run --to-ref` or a pre-push hook its suite
    handed the OUTER repository's commit to a fixture that does not contain
    it: git exited 128 and three of four tests failed on a correct tree,
    while a plain `git commit` (which sets no refs) passed. A test that needs
    one of these variables sets it explicitly, after this scrub, as
    `test_push_checks_the_target_tree` does. The whole namespace goes, not
    the names seen so far, for the reason given for `GIT_*`.

    The name still says `git` because that is where the hazard was found; the
    contract is the whole ambient environment a hook suite must not pass on.
    """

    return {
        key: value
        for key, value in os.environ.items()
        if not key.startswith(("GIT_", "PRE_COMMIT_"))
        and key not in ("SKIP", "PREK_SKIP")
    }
