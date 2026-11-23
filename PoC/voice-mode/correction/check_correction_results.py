#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Check a VUC-T2..T5 export (correction_bench.py --export): the verifications
vuc_t2_strategy_1_against_baseline … vuc_t5_contextual_pass_against_baseline
of milestones/2026-11-21-Voice-Use-Cases.milestones.org.

    python3 check_correction_results.py results/<date>-m4-t2.json [--readme README.md]

It trusts nothing the export computed. It fails (exit 1, one line per
problem) unless:
- the schema, the strategy, the thresholds, the pre-registration's sha256,
  the T1 export's sha256 and the workspace vocabulary's sha256 are the
  committed ones (a file cannot move the pass mark or the design);
- there is one record per T1 utterance and condition (own, none) whose
  transcript, context and group are T1's round-1 record's;
- each record's corrections and corrected text equal a re-run of the
  committed strategy on that transcript (T2-T4), or a re-parse of the stored
  model reply (T5, with its invalid corrections, additions, unrecorded
  changes and word-growth list recomputed); every span points at its text;
- every score and judgment, the summary, the latency figures (from the
  stored per-utterance timings, with the load recorded before and after
  each run) and the verdict equal a recomputation;
- the markdown beside the JSON states the verdict and shows each block's
  Δ recall, and the README links it.
Exit 0: valid and KEEP; 2: valid and DROP; 3: valid and NOT DECIDED.

Standard library only.
"""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

import common  # noqa: E402
import correction_bench as bench  # noqa: E402

EXIT = {"KEEP": 0, "DROP": 2, "NOT DECIDED": 3}


def span_problems(where: str, rec: dict) -> list[str]:
    out = []
    for c in rec.get("corrections") or []:
        a, b = c["original_span"]
        if rec["transcript"][a:b] != c["original_text"]:
            out.append(f"{where}: original_span {c['original_span']} is not {c['original_text']!r}")
        x, y = c["corrected_span"]
        if x >= 0 and rec["corrected"][x:y] != c["corrected_text"]:
            out.append(f"{where}: corrected_span {c['corrected_span']} is not {c['corrected_text']!r}")
        if x < 0 and rec.get("t5") is None:
            out.append(f"{where}: a local strategy's correction without a corrected_span")
        if c.get("source") not in common.SOURCES:
            out.append(f"{where}: source {c.get('source')!r} is not one of {common.SOURCES}")
    return out


def rerun_problems(name: str, records: list[dict], mats: dict) -> list[str]:
    """T2-T4: the committed strategy, re-run, gives the stored corrections."""
    out = []
    mod = bench.strategy_module(name)
    ws = common.workspace_terms()
    cache: dict = {}
    for rec in records:
        key = (rec["context"], rec["group"])
        if key not in cache:
            cache[key] = mod.corrector(mats[rec["context"]][rec["group"]], ws)
        res = cache[key].correct(rec["transcript"])
        if res.corrected != rec.get("corrected") or [c.as_dict() for c in res.corrections] != rec.get("corrections"):
            out.append(f"{rec['condition']}/{rec['id']}: the corrections are not a re-run of {name}'s committed code")
    return out


def reparse_problems(records: list[dict]) -> list[str]:
    """T5: the stored model replies, re-parsed, give the stored corrections and checks."""
    import contextual_pass as t5

    out = []
    for rec in records:
        where = f"{rec['condition']}/{rec['id']}"
        x = rec.get("t5")
        if not isinstance(x, dict):
            out.append(f"{where}: no stored model reply")
            continue
        call_error = x.get("error") if x.get("reply") is None else None
        p = t5.parse_reply(rec["transcript"], x.get("reply"), call_error)
        res = p.result
        if res.corrected != rec.get("corrected") or [c.as_dict() for c in res.corrections] != rec.get("corrections"):
            out.append(f"{where}: the corrections are not a re-parse of the stored reply")
        if p.invalid != x.get("invalid") or p.error != x.get("error"):
            out.append(f"{where}: invalid corrections or the error do not match a re-parse")
        if t5.additions(res) != x.get("additions"):
            out.append(f"{where}: additions {x.get('additions')} do not match the check ({t5.additions(res)})")
        if t5.unrecorded_changes(res) != x.get("unrecorded_changes") or t5.word_growth(res) != x.get("word_growth"):
            out.append(f"{where}: unrecorded changes or word growth do not match a recomputation")
        if not isinstance(x.get("total_ms"), (int, float)):
            out.append(f"{where}: no call time")
    return out


def run_problems(name: str, runs: list, own_ids: list[str]) -> list[str]:
    out = []
    if not isinstance(runs, list) or not runs:
        return ["no latency run"]
    if name == "t5" and len(runs) != 1:
        out.append("T5 has exactly one latency run (its primary model calls)")
    for k, run in enumerate(runs):
        for when in ("before", "after"):
            snap = run.get(f"load_{when}") or {}
            if not isinstance(snap.get("loadavg"), list) or not snap.get("ncpu"):
                out.append(f"run {k + 1}: m4 load {when} not recorded")
        utts = run.get("utterances") or []
        if [u.get("id") for u in utts] != own_ids:
            out.append(f"run {k + 1}: timings are not one per primary utterance in corpus order")
            continue
        n = run.get("passes")
        for u in utts:
            if not isinstance(u.get("wall_ms"), list) or len(u["wall_ms"]) != n or not all(
                    isinstance(v, (int, float)) and v >= 0 for v in u["wall_ms"]):
                out.append(f"run {k + 1}: {u.get('id')}: {n} wall times expected")
                break
            if name != "t5" and (not isinstance(u.get("cpu_ms"), list) or len(u["cpu_ms"]) != n):
                out.append(f"run {k + 1}: {u.get('id')}: {n} CPU times expected")
                break
        if name != "t5" and n != bench.TIMED_PASSES:
            out.append(f"run {k + 1}: {n} timed passes, pre-registered {bench.TIMED_PASSES}")
    return out


def check(export: dict, t1_export: dict, md: str | None, readme: str | None, name_stem: str,
          draws: int | None = None) -> list[str]:
    problems: list[str] = []
    name = export.get("strategy")
    if export.get("schema") != bench.SCHEMA:
        problems.append(f"schema {export.get('schema')!r}, expected {bench.SCHEMA!r}")
    if name not in bench.STRATEGIES:
        return problems + [f"unknown strategy {name!r}"]
    if export.get("milestone") != bench.MILESTONES[name]:
        problems.append("the milestone is not the strategy's")
    if export.get("thresholds") != bench.THRESHOLDS[name]:
        problems.append("the thresholds are not the approved ones (correction_bench.THRESHOLDS)")
    if export.get("preregistration_sha256") != bench.sha256(bench.PREREG):
        problems.append("the pre-registration's sha256 is not the committed preregistration.md's")
    if (export.get("t1_export") or {}).get("sha256") != bench.T1_SHA256:
        problems.append("the T1 export's sha256 is not the pre-registered one")
    if export.get("workspace_vocabulary_sha256") != bench.sha256(common.WORKSPACE_VOCAB):
        problems.append("the workspace vocabulary's sha256 is not the committed file's")
    if export.get("conditions") != list(bench.CONDITIONS):
        problems.append(f"conditions {export.get('conditions')}, expected {list(bench.CONDITIONS)}")

    items = bench.inputs(t1_export)
    refs = {(i["condition"], i["id"]): i for i in items}
    records = export.get("records") or []
    seen = set()
    complete = True
    for rec in records:
        key = (rec.get("condition"), rec.get("id"))
        where = f"{key[0]}/{key[1]}"
        if key in seen:
            problems.append(f"duplicate record {where}")
        seen.add(key)
        it = refs.get(key)
        if it is None:
            problems.append(f"{where}: not a T1 utterance and condition")
            complete = False
            continue
        for k in ("transcript", "context", "group"):
            if rec.get(k) != it[k]:
                problems.append(f"{where}: {k} is not T1's round-1 record's")
                complete = False
        if not isinstance(rec.get("corrected"), str) or not isinstance(rec.get("corrections"), list):
            problems.append(f"{where}: no corrected text or corrections")
            complete = False
            continue
        problems += span_problems(where, rec)
    missing = [k for k in refs if k not in seen]
    if missing:
        problems.append(f"{len(missing)} T1 utterance(s) without a record, e.g. {missing[0]}")
        complete = False
    if not complete:
        return problems

    order = [(i["condition"], i["id"]) for i in items]
    if [(r["condition"], r["id"]) for r in records] != order:
        problems.append("the records are not in the input order (own first, corpus order)")
    mats = bench.materials()
    problems += reparse_problems(records) if name == "t5" else rerun_problems(name, records, mats)
    for rec in records:
        it = refs[(rec["condition"], rec["id"])]
        want = {"score_baseline": bench.proto.score(it["ref"], rec["transcript"]),
                "score_corrected": bench.proto.score(it["ref"], rec["corrected"]),
                "judgments": [bench.judge(it["ref"], rec["transcript"], c) for c in rec["corrections"]]}
        for k, v in want.items():
            if rec.get(k) != v:
                problems.append(f"{rec['condition']}/{rec['id']}: {k} does not match a recomputation")
    runs = export.get("latency_runs")
    own_ids = [i["id"] for i in items if i["condition"] == "own"]
    rp = run_problems(name, runs, own_ids)
    problems += rp
    if problems:
        return problems
    summary = bench.summarize(records, draws)
    if export.get("summary") != summary:
        problems.append("the summary does not match a recomputation from the records")
    if export.get("latency") != [bench.latency_stats(r) for r in runs]:
        problems.append("the latency figures do not match a recomputation from the stored timings")
    v = bench.verdict(name, summary, runs, bench.additions_total(records))
    if export.get("verdict") != v:
        problems.append(f"the verdict does not match a recomputation (it should be {v['verdict']})")

    if md is None:
        problems.append(f"{name_stem}.md is missing")
    else:
        if f"**{v['verdict']}**" not in md:
            problems.append(f"{name_stem}.md does not state the verdict **{v['verdict']}**")
        for cond in bench.CONDITIONS:
            for block, x in [("pooled", summary[cond]["pooled"])] + list(summary[cond]["contexts"].items()):
                row = next((ln for ln in md.splitlines() if ln.startswith(f"| {cond}/{block} ")), None)
                d = f"{x['identifier_recall']['delta']:+.3f}"
                if row is None or d not in row:
                    problems.append(f"{name_stem}.md: the {cond}/{block} row does not show Δ recall {d}")
    if readme is not None and f"results/{name_stem}.md" not in readme:
        problems.append(f"the README does not link results/{name_stem}.md")
    return problems


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("export")
    ap.add_argument("--readme", default=str(HERE / "README.md"))
    args = ap.parse_args(argv)
    path = Path(args.export)
    try:
        export = json.loads(path.read_text())
        t1_export = json.loads(bench.T1_EXPORT.read_text())
    except (OSError, json.JSONDecodeError) as e:
        print(f"FAIL: cannot read {e}")
        return 1
    if bench.sha256(bench.T1_EXPORT) != bench.T1_SHA256:
        print(f"FAIL: {bench.T1_EXPORT} is not the pre-registered T1 export")
        return 1
    stem = path.with_suffix("")
    md_path = Path(f"{stem}.md")
    md = md_path.read_text() if md_path.exists() else None
    readme_path = Path(args.readme)
    if not readme_path.exists():
        print(f"FAIL: cannot read the README {args.readme}")
        return 1
    problems = check(export, t1_export, md, readme_path.read_text(), stem.name)
    v = export.get("verdict") or {}
    print(f"{export.get('strategy')}: Δ recall {v.get('delta_recall')}, false-correction rate "
          f"{v.get('false_correction_rate')}, p90 {v.get('p90_ms')} ms at load {v.get('load1_mean')} "
          f"(latency {v.get('latency')}), additions {v.get('additions')}: {v.get('verdict')}")
    for p in problems:
        print(f"FAIL: {p}")
    if problems:
        print(f"{len(problems)} problem(s)")
        return 1
    print(f"export valid; verdict {v['verdict']}")
    return EXIT[v["verdict"]]


if __name__ == "__main__":
    sys.exit(main())
