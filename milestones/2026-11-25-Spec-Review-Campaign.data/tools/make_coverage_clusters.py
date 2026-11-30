#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Turn the uncovered spec-like documents of `coverage_report.py` into new clusters of the table.

Files are grouped by repository and the first path segments (`group_key`), then each group is cut
into chunks of at most `--max-files` files, so a cluster stays one reviewable unit. Each new
cluster copies the structural fields (wave, repository, primer, resolved_at, checkout) of an
existing cluster of the same repository, gets a persona sentence naming its directory, no seams,
and is appended to a copy of the table. Names are `cov-<repo>-<dir>[-part-N]`.

The cut is by file count because blob sizes of a partial mirror are not known without fetching
every blob; pack the result and re-run with a smaller `--max-files` for any bundle over the size
limit. Library use: `group_key`, `chunk`, `new_cluster`, `append_clusters`.
"""
from __future__ import annotations

import argparse
import copy
import csv
import json
import re
from collections import defaultdict
from pathlib import Path


def slug(text: str) -> str:
    return re.sub(r"[^a-z0-9]+", "-", text.lower()).strip("-")


def group_key(path: str, depth: int = 2) -> str:
    """The directory prefix a file is grouped under; a root file groups under `(root)`."""
    parts = path.split("/")
    if len(parts) == 1:
        return "(root)"
    return "/".join(parts[: min(depth, len(parts) - 1)])


def chunk(paths: list[str], max_files: int) -> list[list[str]]:
    """Even chunks of at most `max_files` (so 61 files become 31 + 30, not 60 + 1)."""
    if not paths:
        return []
    n = -(-len(paths) // max_files)
    size = -(-len(paths) // n)
    return [paths[i:i + size] for i in range(0, len(paths), size)]


def new_cluster(template: dict, checkout: str, name: str, paths: list[str], directory: str) -> dict:
    c = copy.deepcopy(template)
    # No primer: a primer copied from the template cluster describes documents unrelated to this
    # cluster, and the reviewer then refuses ("the material is not the design specification").
    c.update({"name": name, "files": {checkout: [[p, 0] for p in paths]}, "primer": {}, "primer_tokens": 0,
              "persona": f"specification reviewer for {directory} in {Path(checkout).name}",
              "seams": [], "seams_external": [], "status": "ready", "needs_attention": False,
              "attention_reasons": [], "blocked_reason": None, "skip_reason": None,
              "flags": [], "notes": "new cluster from the coverage analysis", "remapped": [],
              "missing_at_ref": [], "split_proposal": [], "shared_files": []})
    return c


def merge_small(groups: dict[str, list[str]], min_files: int) -> dict[str, list[str]]:
    """Fold every group with fewer than `min_files` files into one `(misc)` group, so a cluster is
    a unit a reviewer can judge and the table does not fill with one-file clusters."""
    out = {k: v for k, v in groups.items() if len(v) >= min_files}
    small = sorted(p for k, v in groups.items() if len(v) < min_files for p in v)
    if small:
        out["(misc)"] = small
    return out


def append_clusters(table: dict, rows: list[dict], max_files: int, min_files: int = 8) -> list[str]:
    """Add clusters for `rows` (dicts with checkout and path) to `table`; return the new names."""
    by_repo: dict[str, dict[str, list[str]]] = defaultdict(lambda: defaultdict(list))
    for r in rows:
        by_repo[r["checkout"]][group_key(r["path"])].append(r["path"])
    names: list[str] = []
    for checkout, groups in sorted(by_repo.items()):
        template = next((c for c in table["clusters"] if checkout in (c.get("files") or {})), None)
        if template is None:
            continue
        for directory, paths in sorted(merge_small(groups, min_files).items()):
            parts = chunk(sorted(paths), max_files)
            for i, part in enumerate(parts, 1):
                base = f"cov-{slug(Path(checkout).name)}-{slug(directory)}"
                name = base if len(parts) == 1 else f"{base}-part-{i}"
                table["clusters"].append(new_cluster(template, checkout, name, part, directory))
                names.append(name)
    return names


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--table", type=Path, required=True)
    ap.add_argument("--uncovered", type=Path, required=True, help="coverage-uncovered.tsv")
    ap.add_argument("--out", type=Path, required=True, help="the extended table")
    ap.add_argument("--max-files", type=int, default=30)
    ap.add_argument("--min-files", type=int, default=8)
    a = ap.parse_args(argv)
    table = json.loads(a.table.read_text(encoding="utf-8"))
    rows = [r for r in csv.DictReader(a.uncovered.open(encoding="utf-8"), delimiter="\t")
            if r["category"] == "spec-like"]
    names = append_clusters(table, rows, a.max_files, a.min_files)
    a.out.write_text(json.dumps(table, indent=1) + "\n", encoding="utf-8")
    a.out.with_suffix(".names").write_text("\n".join(names) + "\n", encoding="utf-8")
    print(f"{len(names)} new cluster(s) from {len(rows)} uncovered spec-like file(s)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
