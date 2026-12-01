#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Split packed clusters that exceed a size limit into parts cut by measured file size.

`make_coverage_clusters.py` cuts by file count because sizes are unknown before packing. After
packing, the size of every file is known from the `## `path`` section headings of the packed
bundle; this tool re-cuts each oversize cluster greedily to at most `--limit` characters per part
(files stay whole, in path order) and rewrites the table. A single file larger than the limit
cannot be split: it becomes a part of its own and is listed as `unsplittable` for a human decision
(for example an excerpt cluster). The oversize bundle directories are removed so a driver does
not review them; repack the new parts with `gen_bundles.py pack`.

Library use: `file_sizes`, `split_by_size`.
"""
from __future__ import annotations

import argparse
import json
import re
import shutil
from pathlib import Path

HEADING = re.compile(r"^## `([^`]+)`\s*$", re.M)


def file_sizes(packed: str) -> dict[str, int]:
    """{path: characters of its section} from a packed bundle's `## `path`` headings."""
    marks = [(m.start(), m.group(1)) for m in HEADING.finditer(packed)]
    out: dict[str, int] = {}
    for i, (pos, path) in enumerate(marks):
        end = marks[i + 1][0] if i + 1 < len(marks) else len(packed)
        out[path] = end - pos
    return out


def split_by_size(sizes: dict[str, int], limit: int) -> list[list[str]]:
    """Greedy parts of at most `limit` characters; an over-limit file stands alone."""
    parts: list[list[str]] = []
    cur: list[str] = []
    used = 0
    for path in sorted(sizes):
        if cur and used + sizes[path] > limit:
            parts.append(cur)
            cur, used = [], 0
        cur.append(path)
        used += sizes[path]
    if cur:
        parts.append(cur)
    return parts


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--root", type=Path, required=True, help="round root (bundles/, table.json)")
    ap.add_argument("--limit", type=int, default=700_000, help="characters per part")
    ap.add_argument("--only", action="append", default=[], help="split just this cluster (repeatable)")
    a = ap.parse_args(argv)
    table = json.loads((a.root / "table.json").read_text(encoding="utf-8"))
    by_name = {c["name"]: c for c in table["clusters"]}
    new_names, unsplittable = [], []
    for packed_dir in sorted((a.root / "bundles").glob("*/packed")):
        name = packed_dir.parent.name
        text = "\n".join(f.read_text(encoding="utf-8") for f in sorted(packed_dir.glob("*.md")))
        if len(text) <= a.limit or name not in by_name or (a.only and name not in a.only):
            continue
        cluster = by_name.pop(name)
        co = next(iter(cluster["files"]))
        sizes = {p: s for p, s in file_sizes(text).items()}
        base = re.sub(r"-part-\d+$", "", name)
        for i, paths in enumerate(split_by_size(sizes, a.limit), 1):
            new = json.loads(json.dumps(cluster))
            new["name"] = f"{base}-s{i}"
            new["files"] = {co: [[p, 0] for p in paths]}
            by_name[new["name"]] = new
            new_names.append(new["name"])
            if len(paths) == 1 and sizes[paths[0]] > a.limit:
                unsplittable.append((new["name"], paths[0], sizes[paths[0]]))
        shutil.rmtree(packed_dir.parent)
    table["clusters"] = list(by_name.values())
    (a.root / "table.json").write_text(json.dumps(table, indent=1) + "\n", encoding="utf-8")
    (a.root / "split-names.txt").write_text("\n".join(new_names) + "\n", encoding="utf-8")
    print(f"{len(new_names)} part(s) written; unsplittable single files: {len(unsplittable)}")
    for n, p, s in unsplittable:
        print(f"  {n}: {p} ({s} chars)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
