#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Keep every Justfile test run behind scripts/run-test-suite.sh.

`scripts/run-test-suite.sh` is the one entry point for running tests in this
repository (docs/contributors/how-to-run-all-test-suites-to-fix-issues.md, "The
resource guard"). It gives each run a per-worktree tmux socket and temp root,
refuses to start on a nearly full disk (`AH_TEST_MIN_FREE_DISK_GB`), prunes the
shared Cargo target, reaps processes a previous run leaked, and exports the
test-harness environment. A recipe that calls `cargo test` or `cargo nextest
run` directly gets none of that:

* a bare `cargo nextest run` fails at once, because the `resource-guard` setup
  script in `.config/nextest.toml` refuses any run the wrapper did not start --
  so the recipe is simply broken;
* a bare `cargo test` runs no nextest setup scripts, so it is not refused. It
  silently skips the isolation instead, which is the worse failure: it works
  until two worktrees run tests at once.

Both shapes had accumulated in about thirty recipes before this guard existed
(the commit that added it lists them), along with a third: a recipe that set
`AH_TEST_RESOURCE_GUARD=1` itself to get past the guard, which is a bypass the
guard cannot tell from the real thing.

WHAT COUNTS AS ROUTED
---------------------
A cargo test call -- `cargo test`, `cargo nextest run` or `cargo insta test` --
is routed when `run-test-suite.sh` is one of the wrappers in
front of it on the same command -- directly (`run-test-suite.sh cargo test`),
through other `"$@"` wrappers (`with-ephemeral-postgres.sh -- run-test-suite.sh
...`) or with the call inside a shell string it runs (`run-test-suite.sh bash -c
'... cargo nextest run ...'`). The shell walk is the one
scripts/check_rust_gates_locked.py uses, with `run-test-suite.sh` read as a
leaf: whatever it wraps is invisible, so any cargo test call still visible ran
outside it.

A recipe that delegates to another (`just test-rust-package-focused <pkg>`) is
not a cargo call and needs nothing; the recipe it names is checked on its own.

Scope: the Justfile only. Scripts it runs are not followed, and neither are
test binaries started directly (an orchestrator built with `cargo build`); route
those by hand.

EXCEPTIONS
----------
A recipe that must run outside the runner says why in the comment block above
its header, on a line containing ``test-runner: exempt``. The marker exempts the
whole recipe, so keep such recipes small.
"""

from __future__ import annotations

import re
import sys
from pathlib import Path
from typing import NamedTuple

_ROOT = Path(__file__).resolve().parent.parent
if str(_ROOT) not in sys.path:
    # Run as `python3 scripts/check_test_recipes_use_runner.py`, sys.path[0] is
    # scripts/ itself; the shared walker is imported as a module of the repo.
    sys.path.insert(0, str(_ROOT))

from scripts.check_rust_gates_locked import (  # noqa: E402  (path set up above)
    Invocation,
    _program_name,
    just_recipes,
    shell_invocations,
)

_JUSTFILE_PATH = Path("Justfile")

#: The wrapper every test run must pass through, matched by basename.
_RUNNER = "run-test-suite.sh"

_EXEMPT_MARKER = "test-runner: exempt"

#: Just's per-line prefixes on a line recipe: `@` (do not echo) and `-` (ignore
#: failure), in either order. The shell never sees them, so they are removed
#: before the line is lexed -- `@cargo test` would otherwise read as a program
#: named `@cargo`.
#: https://just.systems/man/en/quiet-recipes.html
#: https://just.systems/man/en/ignoring-errors.html
_LINE_PREFIX = re.compile(r"^(\s+)[@-]{1,2}")


class Bypass(NamedTuple):
    """A cargo test call that does not go through the runner."""

    recipe: str
    line: int
    command: str


#: Options that may precede a cargo subcommand (or a nextest/insta verb) and
#: take their value as the next word: cargo's global `--color`, `--config`,
#: `-C` and `-Z`, and nextest's `--manifest-path` / `--config-file` /
#: `--tool-config-file`, which it accepts before `run`. Skipping the value keeps
#: `cargo --config k=v test` from reading `k=v` as the subcommand.
#: https://doc.rust-lang.org/cargo/commands/cargo.html#options
#: https://nexte.st/docs/running/
_FLAGS_WITH_VALUES = frozenset(
    {"--color", "--config", "-C", "-Z", "--manifest-path", "--config-file", "--tool-config-file"}
)


def _leading_words(arguments: list[str], count: int) -> list[str]:
    """The first ``count`` non-option words of ``arguments``.

    Options and a `+toolchain` are skipped, and so is the value of an option in
    :data:`_FLAGS_WITH_VALUES` given as a separate word (`--config k=v`, not
    `--config=k=v`).
    """

    words: list[str] = []
    skip_value = False
    for token in arguments:
        if len(words) == count:
            break
        if skip_value:
            skip_value = False
            continue
        if token.startswith(("-", "+")):
            skip_value = token in _FLAGS_WITH_VALUES
            continue
        words.append(token)
    return words


def _is_test_run(argv: list[str]) -> bool:
    """True for `cargo test`, `cargo nextest run` and `cargo insta test`.

    Global flags and a `+toolchain` before the subcommand are skipped, as cargo
    itself does. `cargo nextest list` and `cargo nextest archive` run no test,
    and neither do `cargo insta accept` / `review` / `reject`; `cargo insta
    test` runs the suite through `cargo test` or nextest, so it counts.
    https://insta.rs/docs/cli/
    """

    if _program_name(argv[0]) != "cargo":
        return False
    words = _leading_words(argv[1:], 2)
    if not words:
        return False
    if words[0] == "test":
        return True
    verbs = {"nextest": "run", "insta": "test"}
    return words[0] in verbs and len(words) > 1 and words[1] == verbs[words[0]]


def _strip_line_prefixes(body: str) -> str:
    return "\n".join(_LINE_PREFIX.sub(r"\1", line) for line in body.splitlines())


def _is_exempt(lines: list[str], first_body_line: int) -> bool:
    """True when the comment block above the recipe header carries the marker.

    ``first_body_line`` is 1-based, so the header sits at index
    ``first_body_line - 2``. Attributes (`[positional-arguments]`) may sit
    between the comment block and the header.
    """

    index = first_body_line - 3
    while index >= 0:
        stripped = lines[index].strip()
        if stripped.startswith("#"):
            if _EXEMPT_MARKER in stripped:
                return True
        elif not stripped.startswith("["):
            break
        index -= 1
    return False


def find_bypasses(justfile_text: str) -> list[Bypass]:
    """Return every cargo test call in ``justfile_text`` that skips the runner."""

    lines = justfile_text.splitlines()
    found: list[Bypass] = []
    leaf = frozenset({_RUNNER})
    for name, (first_body_line, _, body) in just_recipes(justfile_text).items():
        if _is_exempt(lines, first_body_line):
            continue
        invocations: list[Invocation] = shell_invocations(
            _strip_line_prefixes(body), first_body_line - 1, leaf_wrappers=leaf
        )
        for invocation in invocations:
            if not _is_test_run(invocation.argv):
                continue
            source = invocation.line - 1
            command = lines[source].strip() if 0 <= source < len(lines) else " ".join(invocation.argv)
            found.append(Bypass(name, invocation.line, command))
    return found


def main() -> int:
    justfile = (_ROOT / _JUSTFILE_PATH).read_text(encoding="utf-8")
    bypasses = find_bypasses(justfile)
    for bypass in bypasses:
        print(
            f"Justfile {bypass.line}: recipe {bypass.recipe!r} runs tests outside "
            f"scripts/run-test-suite.sh -- prefix the call with "
            f'"{{{{root-dir}}}}/scripts/run-test-suite.sh", delegate to a '
            f"`just test-*` recipe, or explain the exception with "
            f"'# {_EXEMPT_MARKER}: <why>' above the recipe: {bypass.command}",
            file=sys.stderr,
        )
    return 1 if bypasses else 0


if __name__ == "__main__":
    sys.exit(main())
