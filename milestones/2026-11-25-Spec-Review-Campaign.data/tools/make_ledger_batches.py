#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Cut the findings the ledger still lists as `unchecked` (newest round of each cluster) into confirmation batches.

``make_deferred_batches`` works from the rounds' own packages and does not know what the ledger already settled, so
it overcounts once earlier backlog runs have been collected. This tool takes the ledger as the truth: it keeps only
the findings that are `unchecked` in the newest round of their cluster, finds them in the rounds' packages
(``filing/*/batch-*/candidates.json``, ``file_first`` and ``deferred``) and writes the same batch directories
(``<out>/filing/<project>/batch-NNN`` and ``batches.tsv``) that ``deferred_driver.py`` launches.

    make_ledger_batches.py --ledger L --rounds-org rounds.org --tables t1.json t2.json --out DIR [--size 30]
"""
from __future__ import annotations

import argparse
import json
import re
from pathlib import Path

import finding_states as fs
import make_deferred_batches as mdb
from make_filing_packages import project_key


def rounds_from_org(path: Path) -> tuple[list[str], list[Path]]:
    names, roots = [], []
    for line in path.read_text(encoding="utf-8").splitlines():
        if line.startswith(":NAME:"):
            names.append(line.split()[1])
        elif line.startswith(":ROOT:"):
            roots.append(Path(line.split()[1]))
    return names, roots


def build(rows: dict, order: list[str], roots: list[Path], projects: dict[str, str], size: int,
          state: str = "unchecked", skip_question_refs: bool = False):
    """([(project, tier, batch)], holder, missing): `missing` are unchecked findings in no round package."""
    newest = fs.latest_round(rows, order)
    # `skip_question_refs`: leave out findings whose ref names a question (their edit starts when it is answered)
    want = {(k[1], k[2]) for k, r in rows.items() if r["state"] == state and newest.get(k[1]) == k[0]
            and not (skip_question_refs and re.search(r"\bQ-\d+", r.get("ref") or ""))}
    found: dict[tuple[str, str], dict] = {}
    holder: dict[str, Path] = {}
    for root in roots:
        for cf in sorted((root / "filing").glob("*/batch-*/candidates.json")):
            c = json.loads(cf.read_text(encoding="utf-8"))
            for f in c["file_first"] + c["deferred"]:
                key = (f["cluster"], fs.norm(f["title"]))
                if key in want:
                    found.setdefault(key, f)
            for cl in c["clusters"]:
                if (root / "answers" / f"{cl}.md").is_file():
                    holder[cl] = root
    findings = [f for f in found.values() if f["cluster"] in holder]
    batches = mdb.cut(findings, lambda c: projects.get(c, "unknown"), size)
    return batches, holder, want - set(found)


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--ledger", type=Path, required=True)
    ap.add_argument("--rounds-org", type=Path, required=True)
    ap.add_argument("--tables", type=Path, nargs="+", required=True)
    ap.add_argument("--out", type=Path, required=True)
    ap.add_argument("--size", type=int, default=30)
    ap.add_argument("--state", default="unchecked", help="ledger state to batch (default unchecked)")
    ap.add_argument("--skip-question-refs", action="store_true")
    ap.add_argument("--dry-run", action="store_true")
    a = ap.parse_args(argv)
    order, roots = rounds_from_org(a.rounds_org)
    projects: dict[str, str] = {}
    for t in a.tables:
        d = json.loads(t.read_text(encoding="utf-8"))
        d = d if isinstance(d, list) else d["clusters"]
        projects.update({r["name"]: project_key(r["repo"]) for r in d})
    batches, holder, missing = build(fs.load(a.ledger), order, roots, projects, a.size, a.state, a.skip_question_refs)
    print(f"{sum(len(b) for _, _, b in batches)} findings in {len(batches)} batches; "
          f"{len(missing)} {a.state} findings are in no round package")
    if not a.dry_run:
        mdb.write(a.out, batches, holder)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
