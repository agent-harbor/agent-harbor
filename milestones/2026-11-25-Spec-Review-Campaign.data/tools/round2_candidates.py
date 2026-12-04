#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Find which clusters of a finished round have spec text that changed since their bundle was packed.

Every packed bundle has a ``report.json`` with, per checkout, the commit it was packed at and the
git blob id (first 12 hex digits) of every packed file. A round-2 review is worth running on a
cluster when at least one of those files has a different blob at the current head of the
checkout's mainline. The comparison reads a **bare partial mirror** of each repository kept under
``<root>/mirrors`` (``git clone --bare --filter=blob:none``: commits and trees, no file contents),
so the operator's own checkouts are never fetched into, switched or modified (decision D3).

``--override <checkout>=<ref>`` names a different ref for a checkout, for example
``--override '~/ah/dev/agent-harbor=agents'``: the agent-harbor product repositories land work on
``agents``, which is far ahead of the ``dev`` the first-round bundles were packed from.

Library use: ``changed``, ``blobs_at``, ``ensure_mirror``, ``cluster_changes``. The CLI writes
``<root>/round2/candidates.json`` and prints one line per candidate cluster.
"""
from __future__ import annotations

import argparse
import json
import re
import subprocess
import sys
from pathlib import Path
from typing import Callable

HEX = 12  # the length of the blob ids recorded in a bundle report


def changed(old: dict[str, str], new: dict[str, str]) -> dict[str, str]:
    """`old` maps path to the recorded blob prefix, `new` path to the current blob id. A path with
    a different id is `changed`; a path with no current blob (renamed, deleted) is `missing`."""
    out: dict[str, str] = {}
    for path, blob in old.items():
        cur = new.get(path)
        if cur is None:
            out[path] = "missing"
        elif cur[:HEX] != blob[:HEX]:
            out[path] = "changed"
    return out


def _git(repo: Path | str, *args: str) -> str:
    return subprocess.run(["git", "-C", str(repo), *args], check=True, capture_output=True,
                          text=True).stdout


def blobs_at(repo: Path | str, ref: str, paths: list[str]) -> dict[str, str]:
    """Blob id of every listed path that exists at `ref` (absent paths are left out)."""
    if not paths:
        return {}
    out = subprocess.run(["git", "-C", str(repo), "ls-tree", "-r", "-z", ref, "--", *paths],
                         check=True, capture_output=True).stdout.decode("utf-8", "replace")
    found: dict[str, str] = {}
    for entry in filter(None, out.split("\0")):
        meta, _, path = entry.partition("\t")
        parts = meta.split()
        if len(parts) == 3 and parts[1] == "blob":
            found[path] = parts[2]
    return found


def ensure_mirror(remote: str, mirror: Path) -> None:
    """Create the partial bare mirror of `remote`, or bring an existing one up to date."""
    if mirror.is_dir():
        subprocess.run(["git", "-C", str(mirror), "fetch", "-q", "origin",
                        "+refs/heads/*:refs/heads/*"], check=True, capture_output=True)
        return
    mirror.parent.mkdir(parents=True, exist_ok=True)
    subprocess.run(["git", "clone", "-q", "--bare", "--filter=blob:none", remote, str(mirror)],
                   check=True, capture_output=True)


def cluster_changes(report: dict, loader: Callable[[str, str, list[str]], dict[str, str]],
                    overrides: dict[str, str] | None = None) -> dict[str, dict[str, str]]:
    """{checkout: {path: changed|missing}} for one bundle report; checkouts with no change are
    left out. `loader(checkout, ref, paths)` returns the current blob ids."""
    result: dict[str, dict[str, str]] = {}
    for snap in report.get("snapshots", {}).values():
        co = snap["checkout"]
        ref = (overrides or {}).get(co, snap["ref"])
        diff = changed(snap["blobs"], loader(co, ref, list(snap["blobs"])))
        if diff:
            result.setdefault(co, {}).update(diff)
    return result


def _mirror_name(checkout: str) -> str:
    return re.sub(r"[^A-Za-z0-9._-]+", "_", checkout.strip("~/")) + ".git"


def make_loader(root: Path):
    cache: set[str] = set()

    def load(checkout: str, ref: str, paths: list[str]) -> dict[str, str]:
        # A ref is `<remote>/<branch>` (origin/dev, metacraft-labs/latest) or a bare branch.
        repo = Path(checkout).expanduser()
        remotes = _git(repo, "remote").split()
        remote, _, branch = ref.partition("/")
        if remote not in remotes or not branch:
            remote, branch = "origin", ref
        mirror = root / "mirrors" / _mirror_name(f"{checkout}@{remote}")
        if str(mirror) not in cache:
            ensure_mirror(_git(repo, "remote", "get-url", remote).strip(), mirror)
            cache.add(str(mirror))
        return blobs_at(mirror, branch, paths)

    return load


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--root", type=Path, required=True, help="the round's directory (has bundles/)")
    ap.add_argument("--override", action="append", default=[], metavar="CHECKOUT=REF")
    a = ap.parse_args(argv)
    overrides = dict(o.split("=", 1) for o in a.override)
    load = make_loader(a.root)
    out: dict[str, dict] = {}
    for rep in sorted((a.root / "bundles").glob("*/report.json")):
        cluster = rep.parent.name
        diff = cluster_changes(json.loads(rep.read_text(encoding="utf-8")), load, overrides)
        if diff:
            out[cluster] = diff
    dest = a.root / "round2"
    dest.mkdir(exist_ok=True)
    (dest / "candidates.json").write_text(json.dumps(out, indent=1, sort_keys=True) + "\n",
                                          encoding="utf-8")
    for cluster, diff in out.items():
        n = sum(len(v) for v in diff.values())
        print(f"{cluster}: {n} file(s) changed in {', '.join(sorted(diff))}")
    print(f"{len(out)} candidate cluster(s)", file=sys.stderr)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
