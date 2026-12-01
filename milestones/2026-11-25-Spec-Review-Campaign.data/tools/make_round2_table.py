#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Build the table and refs file for a round-2 packing run from the CURRENT mainline.

Round 1 packed from commits pinned in ``master-table-v2.json`` (``resolved_at``). For round 2 the
selected clusters are re-pinned at the tip of each repository's mainline, read from the partial
bare mirrors that ``round2_candidates.py`` keeps under ``<root>/mirrors`` (the operator's checkouts
are never fetched into). Every checkout path in a selected cluster is replaced by its mirror's
absolute path, and ``resolved_at`` gets the mirror branch's tip commit and date. The file listing
is kept as it was: a spec file that round 1 did not cover stays out of the cluster. Output:
``<root>/round2/table.json`` and ``<root>/round2/refs.json`` for
``gen_bundles.py --table <table> pack --snapshot-rev <refs> --cluster ...``.
"""
from __future__ import annotations

import argparse
import json
import subprocess
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from round2_candidates import _mirror_name  # noqa: E402


def retarget(cluster: dict, mirror_of: dict[str, tuple[str, str]],
             tip_of: dict[str, tuple[str, str]]) -> dict:
    """Copy of `cluster` with every checkout replaced by its mirror path and re-pinned.
    `mirror_of[checkout] = (mirror path, branch)`; `tip_of[mirror path] = (commit, date)`."""
    text = json.dumps(cluster)
    # Longest checkout first: ~/ah/dev/agent-harbor is a prefix of ~/ah/dev/agent-harbor/platform.
    for co, (mirror, _) in sorted(mirror_of.items(), key=lambda kv: -len(kv[0])):
        text = text.replace(json.dumps(co)[1:-1], mirror)
    out = json.loads(text)
    for r in out.get("resolved_at") or []:
        r["commit"], r["date"] = tip_of[r["repo"]]  # `repo` is the mirror path by now
        r["ref"] = next(b for m, b in mirror_of.values() if m == r["repo"])
    return out


def preferred_branch(mirror: Path, branch: str, unstable: str = "agents") -> str:
    """The branch a bundle must be packed from. Product repositories land work on `unstable`
    (`agents`) long before it reaches the mainline, so a bundle packed from the mainline reviews
    stale specs (operator, 2026-11-29). When the mirror has `unstable` and it is not behind
    `branch`, use it; otherwise keep `branch`."""
    def has(ref: str) -> bool:
        return subprocess.run(["git", "-C", str(mirror), "rev-parse", "-q", "--verify",
                               f"refs/heads/{ref}"], capture_output=True).returncode == 0
    if not (has(unstable) and has(branch)):
        return branch
    behind = subprocess.run(["git", "-C", str(mirror), "rev-list", "--count", f"{unstable}..{branch}"],
                            check=True, capture_output=True, text=True).stdout.strip()
    return unstable if behind == "0" else branch


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--root", type=Path, required=True)
    ap.add_argument("--table", type=Path, required=True)
    ap.add_argument("--cluster", action="append", required=True)
    ap.add_argument("--override", action="append", default=[], metavar="CHECKOUT=BRANCH")
    a = ap.parse_args(argv)
    over = dict(o.split("=", 1) for o in a.override)
    table = json.loads(a.table.read_text(encoding="utf-8"))
    chosen = [c for c in table["clusters"] if c["name"] in a.cluster]
    missing = set(a.cluster) - {c["name"] for c in chosen}
    if missing:
        raise SystemExit(f"unknown cluster(s): {sorted(missing)}")
    old = {r["repo"]: r["ref"] for c in chosen for r in c["resolved_at"]}
    mirror_of, tip_of = {}, {}
    for co, ref in old.items():
        remote, _, branch = ref.partition("/")
        branch = over.get(co) or preferred_branch(a.root / "mirrors" / _mirror_name(f"{co}@{remote}"), branch)
        mirror = a.root / "mirrors" / _mirror_name(f"{co}@{remote}")
        if not mirror.is_dir():
            raise SystemExit(f"no mirror for {co} at {mirror}; run round2_candidates.py first")
        out = subprocess.run(["git", "-C", str(mirror), "log", "-1", "--format=%H%n%cI", branch, "--"],
                             check=True, capture_output=True, text=True).stdout.split("\n")
        mirror_of[co] = (str(mirror), branch)
        tip_of[co] = (out[0], out[1])
    table["clusters"] = [retarget(c, mirror_of, {m: tip_of[co] for co, (m, _) in mirror_of.items()})
                         for c in chosen]
    dest = a.root / "round2"
    dest.mkdir(exist_ok=True)
    (dest / "table.json").write_text(json.dumps(table, indent=1) + "\n", encoding="utf-8")
    (dest / "refs.json").write_text(json.dumps({m: b for m, b in mirror_of.values()}, indent=1) + "\n",
                                    encoding="utf-8")
    print(f"{len(chosen)} cluster(s) re-pinned; {len(mirror_of)} mirror(s)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
