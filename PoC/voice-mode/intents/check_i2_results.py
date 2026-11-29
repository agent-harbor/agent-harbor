#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Re-verify a VUC-I2 export (i2_bench.py) without trusting its grading.

    python3 check_i2_results.py results/<date>-m4-i2.json

- Pre-registration: the export's pre-registration commit must hold the
  manifest, with the export's corpus hash, and be older than the run; the
  manifest in the tree must equal it; the threshold must be the
  pre-registered one.
- Rows: exactly the fixture's dictations, in order, with their text, kind
  and key unchanged.
- Grading: each row's draft fields, field verdicts and invented values are
  recomputed from the model's stored raw reply (structuring.parse_reply,
  score_draft, invented_values) and compared with the stored ones.
- Summary: equal to a recomputation, latency included.

Exit 0: valid and the threshold met; 2: valid, not met; 1: the export does
not recompute (each problem printed).
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

import common as C  # noqa: E402
import i2_bench as bench  # noqa: E402
import i2_corpus as corpus  # noqa: E402

COMPARED = ("fields", "field_right", "invented")


def problems_of(export: dict, committed: dict | None, current: dict, prereg_time: int | None) -> list[str]:
    problems = []
    if export.get("schema") != bench.SCHEMA:
        problems.append(f"schema {export.get('schema')!r}")
    if committed is None:
        problems.append(f"the pre-registration commit {export.get('prereg_commit')} does not hold the manifest")
    else:
        if committed != current:
            problems.append("the manifest in the tree differs from the pre-registration commit's")
        if export.get("corpus_sha256") != committed.get("corpus_sha256"):
            problems.append(f"corpus hash {export.get('corpus_sha256')} is not the pre-registered "
                            f"{committed.get('corpus_sha256')}")
        if committed.get("threshold") != bench.THRESHOLD:
            problems.append("the pre-registered threshold is not the bench's")
    if export.get("threshold") != bench.THRESHOLD:
        problems.append(f"threshold {export.get('threshold')} is not the pre-registered {bench.THRESHOLD}")
    if prereg_time is not None and not (export.get("meta", {}).get("started") or 0) > prereg_time:
        problems.append("the run started before the pre-registration commit")
    items = corpus.items()
    rows = export.get("rows", [])
    if [r.get("id") for r in rows] != [i["id"] for i in items]:
        return problems + ["rows are not the fixture's dictations in order"]
    for item, row in zip(items, rows):
        for k in ("kind", "text", "key"):
            if row.get(k) != item[k]:
                problems.append(f"{item['id']}: {k} differs from the fixture")
        fresh = bench.score_row(item, row.get("raw"), row.get("error"))
        for k in COMPARED:
            if fresh.get(k) != row.get(k):
                problems.append(f"{item['id']}: stored {k} {row.get(k)!r} != recomputed {fresh.get(k)!r}")
        if (row.get("raw") is None) != (row.get("secs") is None):
            problems.append(f"{item['id']}: a latency without a reply, or a reply without a latency")
    if not problems and bench.summarize(rows) != export.get("summary"):
        problems.append("the summary does not recompute")
    return problems


def load_prereg(sha: str | None) -> tuple[dict | None, int | None]:
    if not sha:
        return None, None
    try:
        return C.manifest_at(sha, corpus.MANIFEST), C.commit_time(sha)
    except Exception:  # noqa: BLE001 - every git or JSON error means "not there"
        return None, None


def main(argv: list[str] | None = None) -> int:
    argv = sys.argv[1:] if argv is None else argv
    if len(argv) != 1:
        print("usage: check_i2_results.py <export.json>", file=sys.stderr)
        return 1
    export = json.loads(Path(argv[0]).read_text())
    committed, t = load_prereg(export.get("prereg_commit"))
    current = json.loads(corpus.MANIFEST.read_text())
    problems = problems_of(export, committed, current, t)
    for p in problems:
        print(f"FAIL: {p}")
    if problems:
        print(f"{len(problems)} problem(s)")
        return 1
    s = export["summary"]
    print(f"{argv[0]}: recomputes; fields right {s['right']}/{s['key_fields']} ({s['field_accuracy']:.1%}), "
          f"invented {s['invented']}, latency p90 {s['latency_s']['p90']} s: "
          f"{'PASS' if s['meets_threshold'] else 'FAIL'}")
    return 0 if s["meets_threshold"] else 2


if __name__ == "__main__":
    raise SystemExit(main())
