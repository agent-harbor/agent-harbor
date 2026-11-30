#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""List the clusters of a round whose spec files changed since the round's bundle was packed.

Bundles packed from the partial bare mirrors (`make_round2_table.py`) record the mirror path as the
checkout and the branch as the ref, plus the blob id of every packed file. This tool refreshes each
mirror (`git fetch`, never touching the operator's checkouts), compares every recorded blob with the
branch tip and writes ``<root>/changed.json``: ``{cluster: {path: changed|missing}}``. A cluster with
changes is a candidate for the clean-state re-review of an improved spec.

Library use: `changed_clusters`. The comparison itself is `round2_candidates.cluster_changes`.
"""
from __future__ import annotations

import argparse
import json
import subprocess
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import round2_candidates as rc  # noqa: E402


def changed_clusters(root: Path, refresh: bool = True) -> dict[str, dict]:
    refreshed: set[str] = set()

    def load(checkout: str, ref: str, paths: list[str]) -> dict[str, str]:
        if refresh and checkout not in refreshed:
            subprocess.run(["git", "-C", checkout, "fetch", "-q", "origin", "+refs/heads/*:refs/heads/*"],
                           check=True, capture_output=True)
            refreshed.add(checkout)
        return rc.blobs_at(checkout, ref, paths)

    out: dict[str, dict] = {}
    for rep in sorted((root / "bundles").glob("*/report.json")):
        diff = rc.cluster_changes(json.loads(rep.read_text(encoding="utf-8")), load)
        if diff:
            out[rep.parent.name] = diff
    return out


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--root", type=Path, required=True)
    ap.add_argument("--no-refresh", action="store_true")
    a = ap.parse_args(argv)
    out = changed_clusters(a.root, not a.no_refresh)
    (a.root / "changed.json").write_text(json.dumps(out, indent=1, sort_keys=True) + "\n", encoding="utf-8")
    total = len(list((a.root / "bundles").glob("*/report.json")))
    print(f"{len(out)} of {total} cluster(s) changed")
    for c, d in out.items():
        print(f"  {c}: {sum(len(v) for v in d.values())} file(s)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
