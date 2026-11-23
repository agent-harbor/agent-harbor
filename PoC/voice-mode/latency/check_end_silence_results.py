#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Check an end_silence_ms sweep export (end_silence_bench.py export): the
VUC-R2 verification vuc_r2_end_silence_sweep.

    python3 check_end_silence_results.py results/2026-11-22-m1-mini-end-silence.json

Exit 0 when everything below holds, 1 on any problem (one FAIL line each).
It checks that:
- the schema is end_silence_bench's, and the pre-registration the export
  carries is, byte for byte in content, the committed end_silence_prereg.json
  (and its recorded sha256 is that file's): the export cannot change the
  values, the threshold, the metrics or the corpora;
- the corpora are the registered ones: the turn corpus is
  turn_bench.UTTERANCES and each WAV has the reference export's sha256 (or,
  where a hash differs, the reference labels); the dictation corpus is the
  registered one and each WAV has its registered sha256; every
  utterance's labels have one labelled pause per inserted pause;
- every corpus has at least the registered number of counted runs, each run
  covers its corpus exactly once with events for every value, and records
  m1-mini's load and memory pressure before and after;
- the corpus checks, the rows, the determinism table, the load summary and the pick equal a
  recomputation from the runs' raw VAD events (end_silence_bench's
  analysis), and the pick is also recomputed here independently from the
  rows by the threshold's own words (the smallest value with at most
  max_early early read-backs over the turn corpus);
- the markdown beside the JSON has a row per value, states the pick and
  carries guard.EVERYDAY_LABEL; latency/README.md links it.

Standard library only.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

import end_silence_bench as es  # noqa: E402
import guard  # noqa: E402
import turn_bench as tb  # noqa: E402


def _norm(v):
    """JSON round trip, so tuples and lists compare equal."""
    return json.loads(json.dumps(v, default=str))


def independent_pick(turn_rows: dict, values_ms: list[int], max_early: int) -> int | None:
    """The threshold's words, applied to the recomputed rows: the smallest
    value whose turn-corpus early read-back count is at most max_early."""
    for v in sorted(values_ms):
        r = turn_rows.get(str(v))
        if r is None:
            return None
        if r["early_max"] <= max_early:
            return v
    return None


def check_corpora(export: dict, prereg: dict) -> list[str]:
    problems = []
    corpora = export.get("corpora") or {}
    for corpus in es.CORPORA:
        want = es.corpus_set(prereg, corpus)
        got = corpora.get(corpus) or []
        if [{k: u.get(k) for k in ("id", "category", "text", "say", "pauses_ms")} for u in got] != want:
            problems.append(f"the {corpus} corpus is not the registered one")
            continue
        reg = prereg[f"{corpus}_corpus"]
        hashes, ref = reg.get("sha256") or {}, reg.get("reference_labels") or {}
        for u in got:
            lab = u.get("labels") or {}
            if hashes.get(u["id"]) != u.get("sha256"):
                r = ref.get(u["id"])
                same = r is not None and lab.get("true_end") == r["true_end"] and \
                    [p.get("secs") for p in lab.get("pauses") or []] == r["pause_secs"]
                if not same:
                    problems.append(f"{corpus}/{u['id']}: the WAV is not the registered one (sha256 "
                                    f"{str(u.get('sha256'))[:12]})")
            pauses = lab.get("pauses") or []
            if [p.get("inserted_ms") for p in pauses] != u["pauses_ms"]:
                problems.append(f"{corpus}/{u['id']}: labelled pauses {[p.get('inserted_ms') for p in pauses]} for "
                                f"{u['pauses_ms']} inserted")
            if not all(lab.get("speech_start", 1e9) < p["start"] < p["end"] < lab.get("true_end", -1) for p in pauses):
                problems.append(f"{corpus}/{u['id']}: a labelled pause outside the speech")
    n_turn = sum(len(u["pauses_ms"]) for u in corpora.get("turn") or [])
    if n_turn != 44:
        problems.append(f"the turn corpus has {n_turn} pauses, not 44")
    return problems


def check_runs(export: dict, prereg: dict) -> list[str]:
    problems = []
    ids = {c: sorted(u["id"] for u in (export.get("corpora") or {}).get(c) or []) for c in es.CORPORA}
    vs = [str(v) for v in prereg["values_ms"]]
    counted = {c: 0 for c in es.CORPORA}
    for r in export.get("runs") or []:
        name = r.get("name", "?")
        if r.get("corpus") not in es.CORPORA:
            problems.append(f"{name}: unknown corpus {r.get('corpus')!r}")
            continue
        recs = r.get("records") or []
        if sorted(x.get("utt") for x in recs) != ids[r["corpus"]]:
            problems.append(f"{name}: does not cover the {r['corpus']} corpus exactly once")
        for x in recs:
            if sorted((x.get("events") or {}).keys(), key=int) != vs:
                problems.append(f"{name}/{x.get('utt')}: events for {sorted((x.get('events') or {}).keys())}, not "
                                f"every value")
                break
        reasons = es.run_validity(r)
        if _norm(r.get("reasons")) != _norm(reasons):
            problems.append(f"{name}: recorded reasons {r.get('reasons')}, recomputed {reasons}")
        counted[r["corpus"]] += not reasons
    need = prereg["runs"]["repeats"]
    for c, n in counted.items():
        if n < need:
            problems.append(f"the {c} corpus has {n} counted run(s), {need} registered")
    return problems


def check(export: dict, prereg: dict, prereg_sha: str, md: str | None, latency_readme: str | None,
          name: str) -> list[str]:
    """The problems with an export (empty: it passes)."""
    problems: list[str] = []
    if export.get("schema") != es.SCHEMA:
        problems.append(f"schema {export.get('schema')!r}, expected {es.SCHEMA!r}")
    if _norm(export.get("prereg")) != _norm(prereg):
        problems.append("the export's pre-registration is not end_silence_prereg.json (values, threshold, metrics "
                        "or corpora changed)")
    if export.get("prereg_sha256") != prereg_sha:
        problems.append(f"prereg_sha256 {str(export.get('prereg_sha256'))[:16]} is not end_silence_prereg.json's "
                        f"{prereg_sha[:16]}")
    if export.get("values_ms") != prereg["values_ms"]:
        problems.append(f"values {export.get('values_ms')}, registered {prereg['values_ms']}")
    if export.get("host_mode") != "m1-mini":
        problems.append(f"host mode {export.get('host_mode')!r}, the sweep is registered on m1-mini")
    problems += check_corpora(export, prereg)
    problems += check_runs(export, prereg)
    rebuilt = es.build_export(export.get("runs") or [], export.get("corpora") or {}, prereg, prereg_sha,
                              export.get("meta") or {}, export.get("corpus_checks") or {})
    for key in ("rows", "determinism", "pick", "load"):
        if _norm(export.get(key)) != _norm(rebuilt.get(key)):
            problems.append(f"{key}: not equal to a recomputation from the runs")
    corpora = export.get("corpora") or {}
    want_checks = {c: es.corpus_check(prereg, c, corpora.get(c) or []) for c in es.CORPORA}
    if _norm(export.get("corpus_checks")) != _norm(want_checks):
        problems.append("corpus_checks: not equal to a recomputation from the corpora")
    th = prereg["threshold"]
    mine = independent_pick(rebuilt["rows"].get("turn") or {}, prereg["values_ms"], th["max_early"])
    if mine != rebuilt["pick"].get("value_ms"):
        problems.append(f"the pick {rebuilt['pick'].get('value_ms')} is not the threshold's {mine}")
    for c in es.CORPORA:
        for v in prereg["values_ms"]:
            r = (rebuilt["rows"].get(c) or {}).get(str(v))
            if r is not None and r["missed_end_max"]:
                problems.append(f"{c} at {v} ms: {r['missed_end_max']} utterance(s) whose end of input was missed")
    if md is None:
        problems.append(f"{name}.md is missing")
    else:
        firsts = {line.split("|")[1].strip() for line in md.splitlines() if line.startswith("|") and line.count("|") > 2}
        for v in prereg["values_ms"]:
            if str(v) not in firsts:
                problems.append(f"{name}.md has no row for {v}")
        pv = rebuilt["pick"].get("value_ms")
        if f"Picked: {'end_silence_ms = ' + str(pv) if pv is not None else 'none'}" not in md:
            problems.append(f"{name}.md does not state the pick {pv}")
        if guard.EVERYDAY_LABEL not in " ".join(md.split()):
            problems.append(f"{name}.md does not say these are everyday-use figures (guard.EVERYDAY_LABEL)")
    if latency_readme is None or f"{name}.md" not in latency_readme:
        problems.append(f"latency/README.md does not link {name}.md")
    return problems


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("export")
    ap.add_argument("--prereg", default=str(es.PREREG_PATH))
    ap.add_argument("--readme", default=str(HERE / "README.md"), help="latency/README.md")
    args = ap.parse_args(argv)
    path = Path(args.export)
    try:
        export = json.loads(path.read_text())
        prereg_bytes = Path(args.prereg).read_bytes()
        prereg = json.loads(prereg_bytes)
    except (OSError, json.JSONDecodeError) as e:
        print(f"FAIL: cannot read {e}")
        return 1
    stem = path.with_suffix("")
    md_path = Path(f"{stem}.md")
    md = md_path.read_text() if md_path.exists() else None
    readme = Path(args.readme).read_text() if Path(args.readme).exists() else None
    try:
        problems = check(export, prereg, hashlib.sha256(prereg_bytes).hexdigest(), md, readme, stem.name)
    except (KeyError, TypeError, ValueError, AttributeError, IndexError) as e:  # malformed: a failure, not a crash
        problems = [f"malformed export: {type(e).__name__}: {e}"]
    rows = export.get("rows") or {}
    for v in export.get("values_ms") or []:
        t, d = (rows.get("turn") or {}).get(str(v)), (rows.get("dictation") or {}).get(str(v))
        if t and d:
            print(f"{v:>5} ms: turn early {t['early_max']}/{t['pauses']} (inputs {t['inputs_ended_early_max']}/"
                  f"{t['utterances']}), wait {t['wait']['median']} [{t['wait']['p10']}, {t['wait']['p90']}]; "
                  f"dictation early {d['early_max']}/{d['pauses']} (natural {d['early_natural_max']}, inputs "
                  f"{d['inputs_ended_early_max']}/{d['utterances']}), wait {d['wait']['median']} "
                  f"[{d['wait']['p10']}, {d['wait']['p90']}]")
    pk = export.get("pick") or {}
    print(f"pick: {pk.get('value_ms')} ({pk.get('how')}); dictation: {pk.get('dictation')}")
    for p in problems:
        print(f"FAIL: {p}")
    if problems:
        print(f"{len(problems)} problem(s)")
        return 1
    print(f"m1-mini mode: {guard.EVERYDAY_LABEL}")
    print("PASS")
    return 0


if __name__ == "__main__":
    sys.exit(main())
