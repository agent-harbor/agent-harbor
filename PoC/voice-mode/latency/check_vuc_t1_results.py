#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Check a VUC-T1 baseline export (vuc_t1_bench.py --export): the verification
vuc_t1_baseline_reproduces_f8 of milestones/2026-11-21-Voice-Use-Cases.milestones.org.

    python3 check_vuc_t1_results.py results/<date>-m4-vuc-t1.json [--readme README.md] [--host-mode m4]

It fails (exit 1, one line per problem) unless:
- the schema, the criterion, the conditions, the F8 threshold and the host
  mode's load threshold are vuc_t1_bench's and guard's: the file cannot
  redefine the case matrix, the metrics or the pass mark;
- the corpus it names is the committed manifest's (its sha256 and count),
  and the contexts' material and prompts are vuc_t1_corpus's;
- every utterance of the corpus has one record per condition, with its
  reference, voice, expected identifiers and the prompt prompt_for gives,
  and one request per round with its transcript, latency and host load;
- every round records both hosts' load before and after;
- each record's score, transcript and repeat count equal a recomputation
  from its requests, and the summary (per context, and the F8 verdict) and
  the latency part equal a recomputation from the records and rounds;
- in m1-mini mode, each round's requests alternated the conditions;
- the markdown beside the JSON has the threshold, validity, WER and latency
  sections, a row per round and per context/condition showing its exact
  WER, states the F8 verdict, and the README links it.
It prints each context's WER and recall and the F8 verdict, and exits 0
only when the export is valid AND F8 passes (exit 2: valid, F8 fails).

Standard library only.
"""

from __future__ import annotations

import argparse
import json
import re
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

import corpus_manifest as cm  # noqa: E402
import guard  # noqa: E402
import vuc_t1_bench as bench  # noqa: E402
import vuc_t1_corpus as corpus  # noqa: E402

F8_FAIL_EXIT = 2


def md_rows(md: str) -> dict[str, list[str]]:
    """Table rows by their first cell, whatever padding a formatter added."""
    rows: dict[str, list[str]] = {}
    for line in md.splitlines():
        m = re.match(r"\|\s*([^|]*?)\s*\|(.*)", line)
        if m:
            rows.setdefault(m.group(1), []).append(m.group(2))
    return rows


def check(export: dict, md: str | None, readme: str | None, name: str, manifest: dict,
          host_mode: str = "m4", draws: int | None = None) -> list[str]:
    problems: list[str] = []
    if export.get("schema") != bench.SCHEMA:
        problems.append(f"schema {export.get('schema')!r}, expected {bench.SCHEMA!r}")
    if export.get("criterion") != bench.CRITERION:
        problems.append("the criterion is not vuc_t1_bench.CRITERION (the metrics were changed)")
    if export.get("f8_threshold") != bench.F8:
        problems.append("the F8 threshold is not vuc_t1_bench.F8 (the pre-registered pass mark was changed)")
    if export.get("conditions") != list(bench.CONDITIONS):
        problems.append(f"conditions {export.get('conditions')}, expected {list(bench.CONDITIONS)}")
    threshold = guard.threshold_for(host_mode)
    if export.get("threshold") != threshold.as_dict():
        problems.append(f"threshold {export.get('threshold')} is not guard.{type(threshold).__name__}'s "
                        f"(--host-mode {host_mode})")
    if export.get("host_mode", "m4") != host_mode:
        problems.append(f"the export is an {export.get('host_mode')} export, checked with --host-mode {host_mode}")
    corp = export.get("corpus") or {}
    if corp.get("corpus_sha256") != manifest.get("corpus_sha256") or corp.get("count") != manifest.get("count"):
        problems.append("the export's corpus is not the committed manifest's (sha256 or count differ)")
    problems += [f"corpus: {p}" for p in corpus.manifest_problems(manifest)]
    if export.get("contexts") != corpus.context_table():
        problems.append("the contexts' material or prompts are not vuc_t1_corpus's")

    rounds = export.get("rounds") or []
    nrounds = (export.get("meta") or {}).get("repeat")
    if not isinstance(nrounds, int) or nrounds < 1 or [r.get("round") for r in rounds] != list(range(1, nrounds + 1)):
        problems.append(f"rounds {[r.get('round') for r in rounds]} do not match meta.repeat {nrounds}")
        nrounds = len(rounds)
    for r in rounds:
        for when in ("before", "after"):
            snap = r.get(f"load_{when}") or {}
            if not isinstance(snap.get("loadavg"), list) or not snap.get("ncpu") or "memory_pressure" not in snap:
                problems.append(f"round {r.get('round')}: host load {when} not recorded")
            srv = r.get(f"server_{when}") or {}
            if not isinstance(srv.get("loadavg"), list) or not srv.get("ncpu") or "gpus" not in srv:
                problems.append(f"round {r.get('round')}: gpu-server-002 load {when} not recorded "
                                f"({srv.get('error', 'missing')})")

    records = export.get("records") or []
    by: dict = {}
    for rec in records:
        key = (rec.get("id"), rec.get("condition"))
        if key in by:
            problems.append(f"duplicate record {key}")
        by[key] = rec
    complete = True
    utts = bench.utterances()
    for u in utts:
        for c in bench.CONDITIONS:
            rec = by.get((u["id"], c))
            where = f"{u['id']}/{c}"
            if rec is None:
                problems.append(f"missing record {where}")
                complete = False
                continue
            for k in ("context", "group", "ref", "spoken", "voice", "expected_identifiers"):
                if rec.get(k) != u[k]:
                    problems.append(f"{where}: {k} is not the corpus's")
            if rec.get("prompt") != bench.prompt_for(u["context"], u["group"], c):
                problems.append(f"{where}: the prompt is not prompt_for({u['context']}, {u['group']}, {c!r})")
            reqs = rec.get("requests") or []
            if [q.get("round") for q in reqs] != list(range(1, nrounds + 1)):
                problems.append(f"{where}: requests for rounds {[q.get('round') for q in reqs]}, expected 1..{nrounds}")
                complete = False
                continue
            bad = [q.get("round") for q in reqs if not isinstance(q.get("text"), str)
                   or not isinstance(q.get("secs"), (int, float)) or not isinstance(q.get("m4_load1"), (int, float))]
            if bad:
                problems.append(f"{where}: rounds {bad} lack a transcript, latency or host load")
                complete = False
                continue
            first = reqs[0]["text"]
            if rec.get("transcript") != first:
                problems.append(f"{where}: transcript is not round 1's")
            if rec.get("score") != bench.proto.score(u["ref"], first):
                problems.append(f"{where}: score does not match a recomputation from the transcript")
            if rec.get("repeats_differ") != sum(1 for q in reqs if q["text"] != first):
                problems.append(f"{where}: repeats_differ does not match the transcripts")
    expected_n = len(utts) * len(bench.CONDITIONS)
    if len(records) != expected_n:
        problems.append(f"{len(records)} records, expected {expected_n}")
    if complete and not problems:
        if export.get("summary") != bench.summarize(records, draws):
            problems.append("the summary (or the F8 verdict) does not match a recomputation from the records")
        lat = bench.latency(records, rounds, threshold)
        if export.get("latency") != lat:
            problems.append(f"the latency part does not match a recomputation (it should say {lat['status']!r}, "
                            f"accepted rounds {lat['accepted_rounds']})")
        if export.get("repeats_differ") != sum(r["repeats_differ"] for r in records):
            problems.append("repeats_differ total does not match the records")
        if host_mode == "m1-mini":
            if export.get("order") != "alternating":
                problems.append(f"order {export.get('order')!r}: m1-mini rounds must alternate the conditions")
            problems += bench.proto.alternation_problems(records, nrounds, bench.CONDITIONS)

    if md is None:
        problems.append(f"{name}.md is missing")
    else:
        for heading in ("## Threshold", "## Validity", "## Word error rate", "## Latency (request → transcript): "):
            if heading not in md:
                problems.append(f"{name}.md lacks {heading!r}")
        rows = md_rows(md)
        for r in rounds:
            if str(r.get("round")) not in rows:
                problems.append(f"{name}.md has no row for round {r.get('round')}")
        contexts = ((export.get("summary") or {}).get("contexts")) or {}
        for ctx in corpus.CONTEXTS:
            for c in bench.CONDITIONS:
                key = f"{ctx}/{c}"
                v = ((contexts.get(ctx) or {}).get("conditions") or {}).get(c)
                if key not in rows:
                    problems.append(f"{name}.md has no row for {key}")
                elif v and not any(f"{v['wer_exact']:.3f}" in row for row in rows[key]):
                    problems.append(f"{name}.md: the {key} row does not show its exact WER {v['wer_exact']:.3f}")
        f8 = (export.get("summary") or {}).get("f8") or {}
        verdict = "**PASS**" if f8.get("passes") else "**FAIL**"
        if verdict not in md:
            problems.append(f"{name}.md does not state the F8 verdict {verdict}")
        if host_mode == "m1-mini" and guard.EVERYDAY_LABEL not in " ".join(md.split()):
            problems.append(f"{name}.md does not say these are everyday-use figures (guard.EVERYDAY_LABEL)")
    if readme is not None and f"results/{name}.md" not in readme:
        problems.append(f"the README does not link results/{name}.md")
    return problems


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("export")
    ap.add_argument("--readme", default=str(HERE / "README.md"))
    ap.add_argument("--manifest", default=str(corpus.MANIFEST))
    ap.add_argument("--host-mode", choices=guard.HOST_MODES, default="m4")
    args = ap.parse_args(argv)
    path = Path(args.export)
    try:
        export = json.loads(path.read_text())
        manifest = cm.load_manifest(Path(args.manifest))
    except (OSError, json.JSONDecodeError) as e:
        print(f"FAIL: cannot read {e}")
        return 1
    stem = path.with_suffix("")
    md_path = Path(f"{stem}.md")
    md = md_path.read_text() if md_path.exists() else None
    readme = Path(args.readme).read_text() if Path(args.readme).exists() else None
    if readme is None:
        print(f"FAIL: cannot read the README {args.readme}")
        return 1
    problems = check(export, md, readme, stem.name, manifest, args.host_mode)
    s = export.get("summary") or {}
    for ctx, cs in (s.get("contexts") or {}).items():
        for c, v in (cs.get("conditions") or {}).items():
            print(f"{ctx}/{c}: exact WER {v.get('wer_exact')} {v.get('wer_exact_ci95')}, "
                  f"identifier recall {v.get('identifier_recall')}")
    f8 = s.get("f8") or {}
    print(f"F8 (review-page/own): exact WER {f8.get('wer_exact')}, recall {f8.get('identifier_recall')}: "
          f"{'PASS' if f8.get('passes') else 'FAIL'}")
    print(f"latency: {(export.get('latency') or {}).get('status')}")
    for p in problems:
        print(f"FAIL: {p}")
    if problems:
        print(f"{len(problems)} problem(s)")
        return 1
    print("export valid" + ("; F8 reproduced: PASS" if f8.get("passes") else "; F8 not reproduced: FAIL"))
    return 0 if f8.get("passes") else F8_FAIL_EXIT


if __name__ == "__main__":
    sys.exit(main())
