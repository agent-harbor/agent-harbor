#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Build the clean-state re-review round from the clusters that changed since they were reviewed.

Input: earlier round roots that have `changed.json` (see `changed_since_review.py`), each with the
`table.json` and `refs.json` its bundles were packed from. Output under `--out`: `table.json` with
only the changed clusters, re-pinned at the current tip of each mirror branch (`resolved_at`);
`refs.json`; and `prompts/<cluster>/` copied from the earlier round, so the re-review uses exactly
the neutral prompt of the first review and mentions neither the earlier round nor its findings.

Library use: `repin`. Pack with `gen_bundles.py --table <out>/table.json pack --snapshot-rev
<out>/refs.json --cluster ...`.
"""
from __future__ import annotations

import argparse
import json
import shutil
import subprocess
from pathlib import Path


def repin(cluster: dict, tip: dict[str, tuple[str, str]]) -> dict:
    """Copy of `cluster` with each resolved_at entry moved to the commit and date in `tip[repo]`."""
    out = json.loads(json.dumps(cluster))
    for r in out.get("resolved_at") or []:
        r["commit"], r["date"] = tip[r["repo"]]
    return out


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--round", action="append", type=Path, required=True, help="earlier round root (repeatable)")
    ap.add_argument("--out", type=Path, required=True)
    ap.add_argument("--only", type=Path, help="file of cluster names, one per line: keep only these")
    a = ap.parse_args(argv)
    only = set(a.only.read_text(encoding="utf-8").split()) if a.only else None
    picked: dict[str, dict] = {}  # a later --round overrides an earlier one: its pack is the newer review
    refs = {}
    for root in a.round:
        if not (root / "changed.json").is_file():  # a round never compared with the current text has nothing to offer
            continue
        changed = json.loads((root / "changed.json").read_text(encoding="utf-8"))
        table = json.loads((root / "table.json").read_text(encoding="utf-8"))
        refs.update(json.loads((root / "refs.json").read_text(encoding="utf-8")))
        by_name = {c["name"]: c for c in table["clusters"]}
        for name in sorted(changed):
            if name not in by_name or (only is not None and name not in only):
                continue
            picked[name] = by_name[name]
            src = root / "prompts" / name
            if src.is_dir():
                shutil.copytree(src, a.out / "prompts" / name, dirs_exist_ok=True)
    names = sorted(picked)
    clusters = [picked[n] for n in names]
    tip: dict[str, tuple[str, str]] = {}
    for c in clusters:
        for r in c.get("resolved_at") or []:
            repo = r["repo"]
            if repo not in tip:
                branch = refs[repo]
                o = subprocess.run(["git", "-C", repo, "log", "-1", "--format=%H%n%cI", branch, "--"],
                                   check=True, capture_output=True, text=True).stdout.split("\n")
                tip[repo] = (o[0], o[1])
    a.out.mkdir(parents=True, exist_ok=True)
    table["clusters"] = [repin(c, tip) for c in clusters]
    (a.out / "table.json").write_text(json.dumps(table, indent=1) + "\n", encoding="utf-8")
    (a.out / "refs.json").write_text(json.dumps(refs, indent=1) + "\n", encoding="utf-8")
    (a.out / "names.txt").write_text("\n".join(names) + "\n", encoding="utf-8")
    print(f"{len(names)} cluster(s) for the clean-state re-review")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
