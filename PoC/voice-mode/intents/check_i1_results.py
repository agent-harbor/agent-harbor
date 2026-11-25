#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Re-verify a VUC-I1 export (i1_bench.py export) without trusting its grading.

    python3 check_i1_results.py results/<date>-m4-i1.json

- Pre-registration: the export's pre-registration commit must hold the
  manifest, with the export's corpus hash, and must be older than both runs;
  the manifest in the tree must equal it; the threshold must be the
  pre-registered one.
- Rows: each run's rows must be exactly the fixture's utterances, in order,
  with their key, surface and text unchanged; the text run's input must be
  the scripted text.
- Grading: each row's parse, commit plan and verdict are recomputed from the
  model's stored raw reply with the committed parser (intents.parse_reply,
  intents.commit_plan) and compared with the stored ones.
- Summary: each run's summary, and the overall verdict, must equal a
  recomputation.

Exit 0: valid and the threshold met on both runs; 2: valid, not met; 1: the
export does not recompute (each problem printed).
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

import common as C  # noqa: E402
import i1_bench as bench  # noqa: E402
import i1_corpus as corpus  # noqa: E402

COMPARED = ("parsed_intent", "session", "title", "asks_approval", "plan", "right")


def prereg_problems(export: dict, committed: dict | None, current: dict) -> list[str]:
    problems = []
    if committed is None:
        return [f"the pre-registration commit {export.get('prereg_commit')} does not hold the manifest"]
    if committed != current:
        problems.append("the manifest in the tree differs from the pre-registration commit's")
    if export.get("corpus_sha256") != committed.get("corpus_sha256"):
        problems.append(f"corpus hash {export.get('corpus_sha256')} is not the pre-registered "
                        f"{committed.get('corpus_sha256')}")
    if export.get("threshold") != bench.THRESHOLD or committed.get("preregistration", {}).get("threshold") != \
            bench.THRESHOLD:
        problems.append(f"threshold {export.get('threshold')} is not the pre-registered {bench.THRESHOLD}")
    return problems


def run_problems(mode: str, run: dict, prereg_time: int | None) -> list[str]:
    problems = []
    meta = run.get("meta", {})
    if run.get("mode") != mode:
        problems.append(f"{mode}: the run says it is {run.get('mode')!r}")
    if prereg_time is not None and not (meta.get("started") or 0) > prereg_time:
        problems.append(f"{mode}: started before the pre-registration commit")
    items = corpus.items()
    rows = run.get("rows", [])
    if [r.get("id") for r in rows] != [i["id"] for i in items]:
        problems.append(f"{mode}: rows are not the fixture's utterances in order")
        return problems
    for item, row in zip(items, rows):
        for k in ("key", "intent", "surface", "text"):
            if row.get(k) != item[k]:
                problems.append(f"{mode} {item['id']}: {k} differs from the fixture")
        if mode == "text" and row.get("input") != item["text"]:
            problems.append(f"{mode} {item['id']}: the input is not the scripted text")
        fresh = bench.score_row(item, row.get("raw"), row.get("error"))
        for k in COMPARED:
            if fresh.get(k) != row.get(k):
                problems.append(f"{mode} {item['id']}: stored {k} {row.get(k)!r} != recomputed {fresh.get(k)!r}")
    if not problems and bench.summarize(rows) != run.get("summary"):
        problems.append(f"{mode}: the summary does not recompute")
    return problems


def problems_of(export: dict, committed: dict | None, current: dict, prereg_time: int | None) -> list[str]:
    problems = []
    if export.get("schema") != bench.SCHEMA:
        problems.append(f"schema {export.get('schema')!r}")
    problems += prereg_problems(export, committed, current)
    runs = export.get("runs") or {}
    if set(runs) != set(bench.MODES):
        return problems + [f"runs {sorted(runs)} are not {list(bench.MODES)}"]
    for mode in bench.MODES:
        problems += run_problems(mode, runs[mode], prereg_time)
    if not problems:
        overall = all(runs[m]["summary"]["meets_threshold"] for m in bench.MODES)
        if export.get("meets_threshold") != overall:
            problems.append(f"overall verdict {export.get('meets_threshold')} != recomputed {overall}")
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
        print("usage: check_i1_results.py <export.json>", file=sys.stderr)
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
    for mode in bench.MODES:
        s = export["runs"][mode]["summary"]
        print(f"{mode}: {s['right']}/{s['utterances']} ({s['accuracy']:.1%}), drafts approved {s['drafts_approved']}: "
              f"{'PASS' if s['meets_threshold'] else 'FAIL'}")
    print(f"{argv[0]}: recomputes; overall {'PASS' if export['meets_threshold'] else 'FAIL'}")
    return 0 if export["meets_threshold"] else 2


if __name__ == "__main__":
    raise SystemExit(main())
