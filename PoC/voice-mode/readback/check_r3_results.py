#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Re-verify a VUC-R3 export (r3_bench.py) from its own transcripts.

    python3 check_r3_results.py results/2026-11-22-m1-mini-r3-spoken.json

The bench grades itself; this checker does not trust that grading. It
re-parses every stored transcript with the committed parser (answers.py),
against the pre-registered corpus (r3_corpus.items() and its manifest),
re-scores it with the bench's own rules (r3_bench.score_row), recomputes the
summary (r3_bench.summarize) and compares each with the export:

- the export's corpus hash must equal the committed manifest's, and its rows
  must be exactly the corpus's answers (no answer missing, added or
  reworded);
- each row's parse, verdict and rounds must equal a fresh re-score of its
  transcript;
- the summary, and its threshold verdict, must equal the recomputation.

Exit 0: valid and the pre-registered threshold met; 2: valid, threshold not
met; 1: the export does not recompute (each problem printed).
"""
from __future__ import annotations

import json
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

import r3_bench as bench  # noqa: E402  (the bench's scoring rules, reused)
import r3_corpus as corpus  # noqa: E402


def problems_of(export: dict, manifest: dict) -> list[str]:
    """Every way `export` fails to recompute from its transcripts."""
    problems: list[str] = []
    if export.get("corpus_sha256") != manifest.get("corpus_sha256"):
        problems.append(f"corpus hash {export.get('corpus_sha256')} is not the manifest's "
                        f"{manifest.get('corpus_sha256')}")
    if export.get("threshold") != bench.THRESHOLD:
        problems.append(f"threshold {export.get('threshold')} is not the pre-registered {bench.THRESHOLD}")
    items = {it["id"]: it for it in corpus.items()}
    rows = export.get("rows", [])
    ids = [r.get("id") for r in rows]
    if sorted(ids) != sorted(items):
        missing = sorted(set(items) - set(ids))
        extra = sorted(set(ids) - set(items))
        problems.append(f"rows are not the corpus's answers (missing {missing}, extra {extra})")
    for row in rows:
        item = items.get(row.get("id"))
        if item is None:
            continue
        if row.get("text") != item["text"] or row.get("expected") != item["expected"]:
            problems.append(f"{row['id']}: text or expected parse differs from the corpus")
            continue
        fresh = bench.score_row(item, row.get("transcript", ""))
        for key in ("parsed", "right", "rounds"):
            if fresh[key] != row.get(key):
                problems.append(f"{row['id']}: stored {key} {row.get(key)!r} != re-scored {fresh[key]!r}")
    if not problems:
        summary = bench.summarize(rows)
        if summary != export.get("summary"):
            problems.append(f"summary {export.get('summary')} != recomputed {summary}")
    return problems


def main(argv: list[str] | None = None) -> int:
    argv = sys.argv[1:] if argv is None else argv
    if len(argv) != 1:
        print(__doc__.strip().splitlines()[2].strip(), file=sys.stderr)
        return 1
    export = json.loads(Path(argv[0]).read_text())
    manifest = json.loads(corpus.MANIFEST.read_text())
    problems = problems_of(export, manifest)
    for p in problems:
        print(f"FAIL: {p}")
    if problems:
        print(f"{len(problems)} problem(s)")
        return 1
    s = export["summary"]
    verdict = "PASS" if s["meets_threshold"] else "FAIL"
    print(f"{argv[0]}: recomputes; parsed right {s['parsed_right']}/{s['answers']} "
          f"({s['share_right']:.1%}), rounds to OK median {s['rounds']['median']}; "
          f"threshold {verdict}")
    return 0 if s["meets_threshold"] else 2


if __name__ == "__main__":
    raise SystemExit(main())
