#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""What a push changes on its own, for the pre-push hooks that build or lint.

specs/Agents-Branch-Gates.md: the gates on `agents` are light (AGG-AREQ1),
and a push is judged by its own change (AGG-AREQ2). prek hands a pre-push hook
the paths changed between the remote branch's tip and the pushed commit
(``PRE_COMMIT_FROM_REF...PRE_COMMIT_TO_REF``). After a landing, the landing
queue's rule R2 has the session merge ``origin/agents`` into its branch, so
that range also holds every change that landed on `agents` since the
branch's last push: a `files` pattern fires on changes that are not the
session's, and that were gated when they landed. On 2026-12-09 a docs-only
push ran the `sandbox-crates-musl` Nix build that way.

``own_change_base`` is the commit a push's own change is read from: the merge
base of the pushed commit with the remote's `agents` when the push carries
`agents` commits the remote branch did not have, else the remote branch's
tip. ``own_paths`` lists the paths changed since that base.

As a command, it is the decision of the `sandbox-crates-musl` hook
(scripts/hooks/check-sandbox-musl.sh)::

    push_scope.py sandbox-musl -- FILE...

prints ``run`` or ``skip: <reason>``. FILE... are the paths prek matched
against the hook's `files` pattern. A push of a branch registered with the
landing queue skips (the queue's push of the merged batch to `agents` runs
the check), as does a push none of whose matching paths is its own change.
Anything that is not a push (``--hook-stage manual``), CI, and any state this
cannot read runs the check: it fails towards the check, never away from it.
"""

from __future__ import annotations

import importlib.util
import os
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
#: The integration branch every landing targets.
TARGET = "agents"
#: Always gated, registered or not: the landing queue's own push lands here,
#: and the other protected branches no registration may name
#: (land_queue.PROTECTED_BRANCHES and PROTECTED_PREFIXES, #506).
GATED_DESTINATIONS = frozenset(f"refs/heads/{b}" for b in (TARGET, "dev", "main", "master", "stable", "live"))
GATED_PREFIXES = ("refs/heads/release/",)


def gated(destination: str) -> bool:
    """Whether a push to ``destination`` is gated whatever the record store says (#506)."""

    folded = "refs/heads/" + destination.removeprefix("refs/heads/").lower()  # Dev is dev on a case-folding remote
    return folded in GATED_DESTINATIONS or folded.startswith(GATED_PREFIXES)
_ZERO_OID = re.compile(r"^0+$")


def _git(*args: str) -> subprocess.CompletedProcess[str]:
    return subprocess.run(["git", *args], capture_output=True, text=True, check=False)


def _commit(ref: str | None) -> str | None:
    if not ref or _ZERO_OID.match(ref):
        return None
    result = _git("rev-parse", "--verify", "--quiet", f"{ref}^{{commit}}")
    return result.stdout.strip() if result.returncode == 0 else None


def _is_ancestor(older: str, newer: str) -> bool:
    return _git("merge-base", "--is-ancestor", older, newer).returncode == 0


def _land_queue():
    """scripts/land_queue.py, loaded from this checkout (it is not a package)."""

    # No `__pycache__/` in the checkout: the clippy gate reads an untracked
    # file as a working tree that is not the pushed commit.
    sys.dont_write_bytecode = True
    spec = importlib.util.spec_from_file_location("land_queue", ROOT / "scripts" / "land_queue.py")
    module = importlib.util.module_from_spec(spec)
    sys.modules.setdefault("land_queue", module)  # its dataclasses resolve their module
    spec.loader.exec_module(module)
    return module


def registered_with_the_queue(destination: str) -> bool:
    """Whether ``destination`` (``refs/heads/<branch>``) is an active landing-queue registration.

    Read from the workspace's record store without a fetch. Anything
    unreadable answers False, so the push is gated.
    """

    if not destination.startswith("refs/heads/") or gated(destination):
        return False
    try:
        land_queue = _land_queue()
        store_path = land_queue.find_store(Path.cwd())
        if store_path is None:
            return False
        reg = land_queue.Store(store_path, land_queue.REPO).registration(destination.removeprefix("refs/heads/"))
        return reg is not None and reg.state == "active" and reg.target == land_queue.TARGET
    except Exception:  # noqa: BLE001 - any failure means "not registered": gate the push
        return False


def integration_tip(remote: str | None) -> str | None:
    """The remote-tracking `agents` of the remote being pushed to, or None."""

    if not remote or "/" in remote or ":" in remote:
        # A URL, not a remote name: no remote-tracking ref says where agents is.
        return None
    return _commit(f"refs/remotes/{remote}/{TARGET}")


def own_change_base(pushed: str, previous: str | None, remote: str | None) -> str | None:
    """The commit the push's own change is read from (see the module docstring).

    ``previous`` is the remote branch's tip (None for a new branch). None when
    neither it nor a merge base with the remote's `agents` is known.
    """

    tip = integration_tip(remote)
    merge_base = None
    if tip is not None:
        result = _git("merge-base", pushed, tip)
        merge_base = result.stdout.strip() if result.returncode == 0 and result.stdout.strip() else None
    if previous is None:
        return merge_base
    if merge_base is not None and not _is_ancestor(merge_base, previous):
        # The push carries `agents` commits the remote branch did not have
        # (a merge of `agents`, or a rebase onto it). Read against `agents`,
        # the change is the branch's own commits, the ones the remote branch
        # already had included: they have not landed either.
        return merge_base
    return previous


def own_paths(pushed: str, base: str) -> set[str]:
    result = _git("diff", "--name-only", "--no-renames", "-z", base, pushed)
    if result.returncode != 0:
        raise RuntimeError(f"git diff {base} {pushed} failed: {result.stderr.strip()}")
    return {path for path in result.stdout.split("\0") if path}


def sandbox_musl_decision(files: list[str], env: dict[str, str] | None = None) -> str:
    """``run`` or ``skip: <reason>`` for the `sandbox-crates-musl` hook."""

    env = os.environ if env is None else env
    pushed_ref = env.get("PRE_COMMIT_TO_REF", "")
    if env.get("GITHUB_ACTIONS") or not pushed_ref:
        return "run"
    destination = env.get("PRE_COMMIT_REMOTE_BRANCH", "")
    if registered_with_the_queue(destination):
        return (
            f"skip: {destination} is registered with the landing queue, whose push of the merged "
            f"batch to {TARGET} runs this check"
        )
    pushed = _commit(pushed_ref)
    if pushed is None:
        return "run"
    previous = _commit(env.get("PRE_COMMIT_FROM_REF"))
    base = own_change_base(pushed, previous, env.get("PRE_COMMIT_REMOTE_NAME"))
    if base is None:
        return "run"
    try:
        own = own_paths(pushed, base)
    except RuntimeError:
        return "run"
    if any(path in own for path in files):
        return "run"
    return (
        f"skip: the {len(files)} matching path(s) in the pushed range were merged from {TARGET}, "
        f"not changed by this push (its own change is {len(own)} path(s) since {base[:12]})"
    )


def main(argv: list[str] | None = None) -> int:
    argv = list(sys.argv[1:] if argv is None else argv)
    if not argv or argv[0] != "sandbox-musl":
        print("usage: push_scope.py sandbox-musl -- FILE...", file=sys.stderr)
        return 2
    files = argv[1:]
    if files and files[0] == "--":
        files = files[1:]
    try:
        print(sandbox_musl_decision(files))
    except Exception as error:  # noqa: BLE001 - an unreadable state runs the check
        print(f"push_scope: {error}; running the check", file=sys.stderr)
        print("run")
    return 0


if __name__ == "__main__":
    sys.exit(main())
