#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Gate: the committed `platform` gitlink and the `platform` input that
# `flake.lock` pins must name the same commit.
#
# Why this exists
# ---------------
# The superproject builds `platform/` from its gitlink, while every Nix package
# builds it from the `platform` flake input (`github:agent-harbor/platform?ref=dev`)
# recorded in `flake.lock`. When a commit moves one without the other, the two
# build different platform revisions. It happened three times in a week:
# 848d9bdb11 (repaired by dc1c852de), the 6aa6ab9 pin (moved together in
# 11be553f3) and 6916b6d91 (M13 embed) each advanced the gitlink and left
# `flake.lock` behind, and each time `dev` merged over the red CI it caused:
# Nix CI "Nix platform source identity failed ... exit 66",
# `test-ah-migrate-reproducibility`, and a 404 on the stale pin's tarball.
# Those checks need Nix and run only in CI, long after the commit; this hook
# refuses the drift on the commit that introduces it.
#
# What it checks
# --------------
# The gitlink is read from the INDEX (`git ls-files --stage -- platform`),
# never from the `platform/` checkout, because the index is what the commit
# records; a checkout moved by `git submodule update` or a manual `git
# checkout` is irrelevant until it is staged. `flake.lock` is read from the
# index too, and the `platform` node is found through the root node's
# `inputs.platform` entry exactly as Nix resolves it. Only the revision is
# compared: narHash and lastModified need Nix to recompute and are verified by
# the full identity check in CI (`tests/ah_migrate_reproducibility_contract.py`,
# `tests/devops_modules_ci_contract.py`, `tests/nix_flake_output_contract.py`).
#
# `--rev REV` checks a commit instead of the index (e.g. a pushed branch).
#
# Inherited drift
# ---------------
# The hook runs on every commit (`always_run`), so it must not refuse a commit
# that does not touch the pin. When a local commit's index records exactly the
# mismatched pair HEAD already records, the drift came from the base, not from
# this commit: the hook warns and passes, and the fix belongs to whoever
# resyncs the pin (or to a rebase onto a `dev` that has). Any staged change to
# the gitlink or to the locked rev that leaves them different is still
# refused. A merge commit is excused only when MERGE_HEAD records the same
# pair too: resolving a conflict back to HEAD's pin would otherwise silently
# undo a resync the other side made. An amend cannot be told apart from a new
# commit (git gives pre-commit no signal), so amending the commit that itself
# introduced the drift is excused as well; CI is the backstop. With `--rev`,
# or when the `CI` environment variable is set (the lint job's `prek run
# --all-files`, where the index IS HEAD), there is no commit to excuse and
# every mismatch is refused.

from __future__ import annotations

import argparse
import json
import os
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]

GITLINK_PATH = "platform"
LOCK_PATH = "flake.lock"
INPUT_NAME = "platform"
GITLINK_MODE = "160000"
FULL_SHA = re.compile(r"[0-9a-f]{40}")

RESYNC = """\
How to fix -- resync flake.lock to the gitlink IN THE SAME COMMIT, as
dc1c852de and 11be553f3 did:
  1. Platform `dev` must contain the gitlink commit, because the flake input
     follows `?ref=dev`:
         git -C platform ls-remote origin refs/heads/dev
     If it does not, fast-forward platform `dev` to that commit first.
  2. Refresh ONLY the platform node (rev, lastModified, narHash):
         nix flake update platform
  3. Copy the new rev / narHash / lastModified into the identity oracles
     and the evidence that still names the old pin:
         tests/ah_migrate_reproducibility_contract.py  (PLATFORM_*)
         tests/nix_flake_output_contract.py            (PLATFORM_*)
         tests/devops_modules_ci_contract.py           (EXPECTED_PLATFORM_*)
         milestones/Org-Team.milestones.org            (git grep <old rev>)
  4. If platform/package.json changed between the two revisions, also repin
     expectedDependencyManifestFingerprint in nix/webui-csr.nix and
     EXPECTED_FINGERPRINT in tests/webui_csr_deps_contract.py.
  5. git add flake.lock platform <the files above>
If you did NOT mean to move the gitlink (a stale checkout after a rebase is
the usual cause), unstage it instead:
         git restore --staged platform && git submodule update platform"""


class PinError(Exception):
    """A problem that must stop the commit; the message is printed verbatim."""


def _git(*args: str) -> subprocess.CompletedProcess[bytes]:
    return subprocess.run(["git", *args], cwd=ROOT, capture_output=True, check=False)


def _where(revision: str | None) -> str:
    return "the index" if revision is None else f"commit {revision}"


def gitlink_revision(revision: str | None) -> str:
    """The commit the superproject records for `platform/` in the index (or
    in `revision`)."""
    if revision is None:
        result = _git("ls-files", "--stage", "-z", "--", GITLINK_PATH)
    else:
        result = _git("ls-tree", "-z", revision, "--", GITLINK_PATH)
    if result.returncode != 0:
        raise PinError(
            f"cannot read the `{GITLINK_PATH}` entry from {_where(revision)}: "
            f"{result.stderr.decode(errors='replace').strip()}"
        )
    records = [record for record in result.stdout.decode("utf-8", "replace").split("\0") if record]
    entries = []
    for record in records:
        meta, _, path = record.partition("\t")
        if path != GITLINK_PATH:
            # `ls-files -- platform` also lists `platform/...` when platform is
            # an ordinary directory; that is reported below as "not a gitlink".
            entries.append(("tree", "", path))
            continue
        fields = meta.split()
        # ls-files: <mode> <object> <stage>; ls-tree: <mode> <type> <object>
        mode, obj = (fields[0], fields[1]) if revision is None else (fields[0], fields[2])
        entries.append((mode, obj, path))
    if not entries:
        raise PinError(
            f"{_where(revision)} has no `{GITLINK_PATH}` gitlink at all, so there is no pin to "
            f"compare `{LOCK_PATH}` with. Restore it with `git restore --staged {GITLINK_PATH}`."
        )
    gitlinks = [entry for entry in entries if entry[2] == GITLINK_PATH and entry[0] == GITLINK_MODE]
    if len(entries) != 1 or len(gitlinks) != 1:
        described = ", ".join(f"{mode} {path}" for mode, _, path in entries[:5])
        raise PinError(
            f"`{GITLINK_PATH}` in {_where(revision)} is not exactly one submodule gitlink "
            f"(mode {GITLINK_MODE}); found: {described}. An unresolved merge conflict on the "
            "gitlink shows up here as several stages -- resolve it first."
        )
    return gitlinks[0][1]


def locked_revision(revision: str | None) -> str:
    """`nodes.<root.inputs.platform>.locked.rev` from `flake.lock` in the index
    (or in `revision`)."""
    spec = f":{LOCK_PATH}" if revision is None else f"{revision}:{LOCK_PATH}"
    result = _git("show", spec)
    if result.returncode != 0:
        raise PinError(f"{_where(revision)} has no `{LOCK_PATH}`.")
    try:
        lock = json.loads(result.stdout.decode("utf-8"))
    except (UnicodeDecodeError, json.JSONDecodeError) as error:
        raise PinError(f"`{LOCK_PATH}` in {_where(revision)} is not valid JSON: {error}") from None

    def lookup(value: object, key: str) -> object:
        return value.get(key) if isinstance(value, dict) else None

    nodes = lookup(lock, "nodes")
    root_name = lookup(lock, "root")
    root = lookup(nodes, root_name) if isinstance(root_name, str) else None
    node_name = lookup(lookup(root, "inputs"), INPUT_NAME)
    if not isinstance(node_name, str):
        detail = "is missing" if node_name is None else f"is {json.dumps(node_name)}, not a node name"
        raise PinError(
            f"`{LOCK_PATH}` in {_where(revision)}: the root node's `inputs.{INPUT_NAME}` {detail}. "
            f"The `{INPUT_NAME}` input must be locked directly (not `follows`); run "
            f"`nix flake lock` and stage `{LOCK_PATH}`."
        )
    node = lookup(nodes, node_name)
    if not isinstance(node, dict):
        raise PinError(
            f"`{LOCK_PATH}` in {_where(revision)}: root `inputs.{INPUT_NAME}` names node "
            f"`{node_name}`, which does not exist. Run `nix flake lock` and stage `{LOCK_PATH}`."
        )
    rev = lookup(lookup(node, "locked"), "rev")
    if not isinstance(rev, str) or not FULL_SHA.fullmatch(rev):
        raise PinError(
            f"`{LOCK_PATH}` in {_where(revision)}: node `{node_name}` has no full lowercase "
            f"`locked.rev` (found {json.dumps(rev)}). Run `nix flake update {INPUT_NAME}` and "
            f"stage `{LOCK_PATH}`."
        )
    return rev


def _in_ci() -> bool:
    return os.environ.get("CI", "").strip().lower() not in ("", "0", "false", "no")


def inherited_from_parents(gitlink: str, locked: str) -> bool:
    """True when HEAD -- and MERGE_HEAD, when a merge is being concluded --
    already record exactly this gitlink / locked-rev pair, i.e. the commit
    being made leaves the pin untouched relative to every parent."""
    if _git("rev-parse", "--verify", "--quiet", "HEAD^{commit}").returncode != 0:
        return False
    parents = ["HEAD"]
    # Conflicted octopus merges do not exist (git refuses them), so a merge
    # being concluded by `git commit` has exactly one MERGE_HEAD.
    if _git("rev-parse", "--verify", "--quiet", "MERGE_HEAD^{commit}").returncode == 0:
        parents.append("MERGE_HEAD")
    try:
        return all(
            gitlink_revision(parent) == gitlink and locked_revision(parent) == locked for parent in parents
        )
    except PinError:
        return False


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="platform gitlink must equal flake.lock's platform rev")
    parser.add_argument("--rev", help="check this commit instead of the staged index")
    parser.add_argument("paths", nargs="*", help="ignored (prek passes changed files)")
    arguments = parser.parse_args(argv)
    try:
        gitlink = gitlink_revision(arguments.rev)
        locked = locked_revision(arguments.rev)
    except PinError as error:
        print(f"platform-pin-matches-flake-lock: {error}", file=sys.stderr)
        return 1
    if gitlink == locked:
        return 0
    if arguments.rev is None and not _in_ci() and inherited_from_parents(gitlink, locked):
        print(
            "platform-pin-matches-flake-lock: warning: HEAD already records this mismatch\n"
            f"  (gitlink {gitlink}, {LOCK_PATH} {locked}).\n"
            "This commit leaves both untouched, so it is not refused. Rebase onto a `dev`\n"
            "that has resynced them, or resync them in a commit of their own.",
            file=sys.stderr,
        )
        return 0
    print(
        "platform-pin-matches-flake-lock: the `platform` gitlink and flake.lock's `platform`\n"
        f"input name different commits in {_where(arguments.rev)}:\n"
        f"  gitlink ({GITLINK_PATH}, mode {GITLINK_MODE})       {gitlink}\n"
        f"  {LOCK_PATH} nodes.{INPUT_NAME}.locked.rev  {locked}\n"
        "The superproject would build one platform commit and every Nix package another\n"
        "(CI: \"Nix platform source identity failed ... exit 66\", test-ah-migrate-reproducibility,\n"
        "and a 404 once the stale pin's tarball is gone).\n" + RESYNC,
        file=sys.stderr,
    )
    return 1


if __name__ == "__main__":
    sys.exit(main())
