#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""List the documents of the reviewed repositories that no cluster covers.

For every repository that has at least one reviewed cluster, read its tree at the branch a bundle
would be packed from today (`preferred_branch`: `agents` when the repository has it and it is not
behind the mainline), take every ``.md`` and ``.org`` file, and subtract every path listed in any
cluster of the master table (``files`` and ``primer``). What is left is classified with the master
table builder's own `classify_file` (spec-like, ledger-or-evidence, boilerplate,
vendored-or-generated) so the two tools agree. The comparison reads the partial bare mirrors under
``<run>/mirrors`` (see ``round2_candidates.py``), never the operator's checkouts.

A path that only a cluster that was not reviewed lists (status other than ``ready``) is reported as
``only-in-unreviewed-cluster``: it is covered on paper and not in fact.

Output: ``<out>/coverage-uncovered.tsv`` (one row per uncovered document) and
``<out>/coverage-summary.json``; the CLI prints a per-repository table.
"""
from __future__ import annotations

import argparse
import json
import subprocess
import sys
from collections import Counter, defaultdict
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from build_master_table import classify_file  # noqa: E402
from make_round2_table import preferred_branch  # noqa: E402
from round2_candidates import _mirror_name  # noqa: E402

DOC_EXT = (".md", ".org")


def tree_docs(mirror: Path, ref: str) -> dict[str, int]:
    """{path: size in bytes, 0 when unknown} of every document at `ref`; the tree is read without
    blob sizes, so the sizes are always 0 here and `est_tokens` of an uncovered row is 0."""
    # No `-l`: sizes of blobs a partial clone lacks would be fetched one by one from the remote.
    out = subprocess.run(["git", "-C", str(mirror), "ls-tree", "-r", "-z", ref],
                         check=True, capture_output=True).stdout.decode("utf-8", "replace")
    docs: dict[str, int] = {}
    for entry in filter(None, out.split("\0")):
        meta, _, path = entry.partition("\t")
        parts = meta.split()
        if len(parts) == 3 and parts[1] == "blob" and path.endswith(DOC_EXT):
            docs[path] = 0
    return docs


def covered_paths(table: dict) -> tuple[dict[str, set[str]], dict[str, set[str]]]:
    """(paths covered by a reviewed cluster, paths covered only by unreviewed clusters), per checkout."""
    live: dict[str, set[str]] = defaultdict(set)
    other: dict[str, set[str]] = defaultdict(set)
    for c in table["clusters"]:
        bucket = live if c.get("status") == "ready" else other
        for key in ("files", "primer"):
            for co, entries in (c.get(key) or {}).items():
                bucket[co].update(e[0] if isinstance(e, list) else e for e in entries)
    for co in other:
        other[co] -= live.get(co, set())
    return live, other


def uncovered(docs: dict[str, int], live: set[str], other: set[str]) -> list[dict]:
    rows = []
    for path, size in sorted(docs.items()):
        if path in live:
            continue
        rows.append({"path": path, "est_tokens": size // 4, "category": classify_file(path),
                     "note": "only-in-unreviewed-cluster" if path in other else ""})
    return rows


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--run", type=Path, required=True, help="run root with bundles/ and mirrors/")
    ap.add_argument("--table", type=Path, required=True, help="master-table-v2.json")
    ap.add_argument("--out", type=Path, required=True)
    a = ap.parse_args(argv)
    table = json.loads(a.table.read_text(encoding="utf-8"))
    live, other = covered_paths(table)
    scope: dict[str, str] = {}  # checkout -> remote/branch the bundles used
    for rep in (a.run / "bundles").glob("*/report.json"):
        for snap in json.loads(rep.read_text(encoding="utf-8")).get("snapshots", {}).values():
            scope[snap["checkout"]] = snap["ref"]
    a.out.mkdir(parents=True, exist_ok=True)
    summary, lines = {}, ["checkout\tpath\tcategory\test_tokens\tnote"]
    for co, ref in sorted(scope.items()):
        remote, _, branch = ref.partition("/")
        mirror = a.run / "mirrors" / _mirror_name(f"{co}@{remote}")
        if not mirror.is_dir():
            summary[co] = {"error": f"no mirror at {mirror}"}
            continue
        branch = preferred_branch(mirror, branch)
        docs = tree_docs(mirror, branch)
        rows = uncovered(docs, live.get(co, set()), other.get(co, set()))
        cats = Counter(r["category"] for r in rows)
        summary[co] = {"branch": branch, "documents": len(docs), "covered": len(docs) - len(rows),
                       "uncovered": dict(cats),
                       "uncovered_spec_like_tokens": sum(r["est_tokens"] for r in rows if r["category"] == "spec-like"),
                       "only_in_unreviewed_cluster": sum(1 for r in rows if r["note"])}
        lines += [f"{co}\t{r['path']}\t{r['category']}\t{r['est_tokens']}\t{r['note']}" for r in rows]
    (a.out / "coverage-uncovered.tsv").write_text("\n".join(lines) + "\n", encoding="utf-8")
    (a.out / "coverage-summary.json").write_text(json.dumps(summary, indent=1, sort_keys=True) + "\n",
                                                 encoding="utf-8")
    print(f"{'checkout':58} {'branch':7} {'docs':>5} {'covered':>7} {'spec-like':>9} {'ledger':>6} {'tokens(spec)':>12}")
    for co, s in summary.items():
        if "error" in s:
            print(f"{co:58} {s['error']}")
            continue
        u = s["uncovered"]
        print(f"{co:58} {s['branch']:7} {s['documents']:5} {s['covered']:7} {u.get('spec-like', 0):9} "
              f"{u.get('ledger-or-evidence', 0):6} {s['uncovered_spec_like_tokens']:12}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
