#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Check an end-of-turn bench export (turn_bench.py --export): the VMP-M4
verification latency_bench_turn_end_detection.

    python3 check_turn_results.py results/2026-11-03-m4-turn-end.json

Exit 0 when everything below holds; 3 when everything holds except that the
latency is not yet measured on an idle m4 (status "blocked": decisions are
complete and the choice is recorded as provisional); 1 on any other problem
(one FAIL line each). It checks that:
- the schema, the criterion, the configurations and the idle threshold are
  turn_bench's and guard's: the file cannot redefine the case matrix, the
  choice rule or loosen the threshold;
- the utterance set is turn_bench.UTTERANCES (texts, categories, inserted
  pauses: at least 40 utterances, every pause length at least 8 times, at
  least 8 without a pause), and each utterance's labels agree with its
  inserted pauses (one labelled pause per inserted one, each within
  turn_bench's tolerance, before the true end);
- every run covers every utterance once, records m4's load before and after
  and its feed lag, and its latency verdict (accepted or not) equals a
  recomputation from those records against guard.IdleThreshold;
- every configuration has at least turn_bench.MIN_DECISION_RUNS runs, and
  the decisions were identical in all of them (determinism, recomputed);
- every number in the rows (false cut-offs, fallback ends, retractions,
  latency, Smart Turn's step), the determinism table, the status and the
  choice equal a recomputation from the runs' raw events
  (turn_bench.analyze / config_rows / choose); the choice is provisional
  exactly when the latency is blocked;
- the markdown next to the JSON has a row per configuration (found by its
  first cell) and the chosen configuration; latency/README.md links the
  results; conductor/README.md records the chosen configuration on a
  "Chosen turn-end configuration" line, marked provisional when it is.

With --host-mode m1-mini (the operator's decision of 2026-11-04, by Zahary
Karadjov: the benches run on m1-mini under its everyday load) the threshold
must be guard.EverydayThreshold's (or the superseded 2026-11-04 one the
export recorded, guard.SUPERSEDED_THRESHOLDS; the runs are re-checked
against the current one), and a configuration whose runs disagree passes
the determinism check only when a measured event-loop stall explains every
disagreement (turn_bench.explain_by_stall, the operator's answer to Q1,
decided 2026-11-07 by Zahary Karadjov; an EXPLAINED line records each
stall). In either mode conductor/README.md's line for the mode,
"Chosen turn-end configuration (<mode>, ...)", is the one checked. Also: every run records m1-mini's load and
memory pressure before and after and its feed lag, no load limit applies,
and so every completed run's latency counts ("measured", as everyday-use
figures); the export must say it is m1-mini's and the markdown must carry
guard.EVERYDAY_LABEL. Without the option (m4, the default) the idle check is
unchanged, and an m1-mini export fails it.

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

import guard  # noqa: E402
import turn_bench as bench  # noqa: E402

PAUSE_LENGTHS = (300, 500, 800, 1200)


def _norm(v):
    """JSON round trip, so tuples and lists compare equal."""
    return json.loads(json.dumps(v, default=str))


def check_utterances(export: dict) -> list[str]:
    problems = []
    utts = export.get("utterances") or []
    want = bench.utterance_set()
    got = [{k: u.get(k) for k in ("id", "category", "text", "say", "pauses_ms")} for u in utts]
    if got != want:
        problems.append("the utterance set is not turn_bench.UTTERANCES")
    if len(want) < 40:
        problems.append(f"only {len(want)} utterances in turn_bench.UTTERANCES (at least 40)")
    lengths = [ms for u in want for ms in u["pauses_ms"]]
    for ms in PAUSE_LENGTHS:
        if lengths.count(ms) < 8:
            problems.append(f"only {lengths.count(ms)} pauses of {ms} ms (at least 8)")
    if sum(not u["pauses_ms"] for u in want) < 8:
        problems.append("fewer than 8 utterances without a pause")
    for u in utts:
        lab = u.get("labels") or {}
        pauses = lab.get("pauses") or []
        if len(pauses) != len(u.get("pauses_ms") or []):
            problems.append(f"{u.get('id')}: {len(pauses)} labelled pauses for {len(u.get('pauses_ms') or [])} inserted")
            continue
        for p, ms in zip(pauses, u["pauses_ms"]):
            if p.get("inserted_ms") != ms or not (ms / 1000 - 0.06 <= p.get("secs", -1) <= ms / 1000 + 0.15):
                problems.append(f"{u['id']}: a labelled pause of {p.get('secs')} s for {ms} ms inserted")
            if not (lab.get("speech_start", 1e9) < p.get("start", -1) < p.get("end", -1) < lab.get("true_end", -1)):
                problems.append(f"{u['id']}: a labelled pause outside the speech")
        if not u.get("sha256"):
            problems.append(f"{u['id']}: no WAV digest")
    return problems


def recompute(export: dict, host_mode: str = "m4") -> tuple[dict, list[str]]:
    """The export rebuilt from its runs' raw records by turn_bench's own functions."""
    problems = []
    labels = {u["id"]: u["labels"] for u in export.get("utterances") or [] if "labels" in u}
    ids = [u["id"] for u in bench.utterance_set()]
    runs = []
    for r in export.get("runs") or []:
        name = r.get("name", "?")
        if r.get("config") not in bench.CONFIGS:
            problems.append(f"{name}: unknown configuration {r.get('config')!r}")
            continue
        recs = r.get("records") or []
        if sorted(x.get("utt") for x in recs) != sorted(ids):
            problems.append(f"{name}: does not cover every utterance exactly once")
            continue
        for when in ("load_before", "load_after"):
            if not (r.get(when) or {}).get("loadavg"):
                problems.append(f"{name}: m4 load {when.split('_')[1]} not recorded")
        for x in recs:
            # Frame order (speech_started is stamped back to the VAD's start
            # estimate, so wall times are not monotonic by design).
            fs = [e["frame"] for e in x.get("events", [])]
            if fs != sorted(fs):
                problems.append(f"{name}/{x['utt']}: events out of frame order")
        rr = dict(r)
        rr["analyses"] = [bench.analyze(labels[x["utt"]], x) for x in recs]
        runs.append(rr)
    threshold = guard.threshold_for(host_mode)
    for r in runs:
        reasons = bench.run_reasons(r, threshold)
        if bool(r.get("accepted")) != (not reasons) or _norm(r.get("reasons")) != _norm(reasons):
            problems.append(f"{r['name']}: latency verdict {r.get('accepted')} {r.get('reasons')}, recomputed "
                            f"{not reasons} {reasons}")
    rebuilt = bench.build_export([dict(r) for r in runs], export.get("utterances") or [], export.get("meta") or {},
                                 threshold)
    return rebuilt, problems


def check(export: dict, md: str | None, latency_readme: str | None, conductor_readme: str | None,
          name: str, host_mode: str = "m4", explained: dict | None = None) -> list[str]:
    """The problems with an export (empty: it passes). In m1-mini mode a
    disagreement between runs that a measured event-loop stall explains
    (turn_bench.explain_by_stall) is not a problem; each one is put in
    `explained` ({config: {utt: explanation}}) for the caller to print."""
    problems: list[str] = []
    if export.get("schema") != bench.SCHEMA:
        problems.append(f"schema {export.get('schema')!r}, expected {bench.SCHEMA!r}")
    if _norm(export.get("criterion")) != _norm(bench.CRITERION):
        problems.append("the criterion is not turn_bench.CRITERION (the choice rule was changed)")
    if export.get("configs") != bench.CONFIGS:
        problems.append(f"configurations {export.get('configs')}, expected {bench.CONFIGS}")
    threshold = guard.threshold_for(host_mode)
    if not guard.recorded_threshold(export.get("threshold"), host_mode)[0]:
        problems.append(f"threshold {export.get('threshold')} is not guard.{type(threshold).__name__}'s "
                        f"(--host-mode {host_mode})")
    if export.get("host_mode", "m4") != host_mode:
        problems.append(f"the export is an {export.get('host_mode')} export, checked with --host-mode {host_mode}")
    if host_mode == "m1-mini" and md is not None and guard.EVERYDAY_LABEL not in " ".join(md.split()):
        problems.append(f"{name}.md does not say these are everyday-use figures (guard.EVERYDAY_LABEL)")
    problems += check_utterances(export)
    rebuilt, more = recompute(export, host_mode)
    problems += more
    for key in ("rows", "determinism", "status", "choice"):
        if _norm(export.get(key)) != _norm(rebuilt.get(key)):
            problems.append(f"{key}: not equal to a recomputation from the runs")
    for n in bench.CONFIGS:
        runs = (rebuilt["determinism"].get(n) or {}).get("runs", 0)
        if runs < bench.MIN_DECISION_RUNS:
            problems.append(f"{n}: {runs} run(s), at least {bench.MIN_DECISION_RUNS} needed for the decisions")
        elif not rebuilt["determinism"][n]["identical"]:
            differing = rebuilt["determinism"][n]["differing_utterances"]
            if host_mode == "m1-mini":
                # Q1 (decided 2026-11-07 by Zahary Karadjov): on m1-mini a disagreement counts when a
                # measured event-loop stall explains it; the m4 rule below is unchanged.
                why = bench.stall_explanations(rebuilt["runs"], {n: rebuilt["determinism"][n]},
                                               export.get("utterances") or [])[n]
                if explained is not None:
                    explained.setdefault(n, {}).update({u: e for u, e in why.items() if e["explained"]})
                unexplained = [u for u in differing if not why[u]["explained"]]
                if unexplained:
                    problems.append(f"{n}: decisions differ between runs ({', '.join(unexplained)}), and no measured "
                                    "event-loop stall explains it: "
                                    + "; ".join(w for u in unexplained for w in why[u]["why"]))
            else:
                problems.append(f"{n}: decisions differ between runs ({', '.join(differing)}),"
                                " so they cannot count at any load")
    choice = rebuilt.get("choice")
    if choice is None:
        problems.append("no choice: not every configuration has a run")
    elif choice["provisional"] != (rebuilt["status"]["latency"] != "measured"):
        problems.append("the choice's provisional flag does not follow the latency status")
    if md is None:
        problems.append(f"{name}.md is missing")
    else:
        firsts = {line.split("|")[1].strip() for line in md.splitlines() if line.startswith("|") and line.count("|") > 2}
        for n in bench.CONFIGS:
            if n not in firsts:
                problems.append(f"{name}.md has no row for {n}")
        if choice and f"Chosen: {choice['config']}" not in md:
            problems.append(f"{name}.md does not state the choice {choice['config']}")
    if latency_readme is None or f"{name}.md" not in latency_readme:
        problems.append(f"latency/README.md does not link {name}.md")
    if choice:
        # One line per host mode ("Chosen turn-end configuration (m1-mini, ...): ..."), so that each
        # export is held to its own status; an untagged line serves when there is no tagged one.
        lines = [ln for ln in (conductor_readme or "").splitlines() if "Chosen turn-end configuration" in ln]
        line = next((ln for ln in lines if f"Chosen turn-end configuration ({host_mode}" in ln),
                    next((ln for ln in lines if "Chosen turn-end configuration (" not in ln), None))
        if line is None:
            problems.append(f"conductor/README.md has no \"Chosen turn-end configuration ({host_mode}, ...)\" line")
        else:
            if f"`{choice['config']}`" not in line:
                problems.append(f"conductor/README.md records another configuration than {choice['config']}")
            if choice["provisional"] != bool(re.search(r"provisional", line, re.I)):
                problems.append("conductor/README.md's choice line is not marked provisional exactly when it is")
    return problems


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("export")
    ap.add_argument("--readme", default=str(HERE / "README.md"), help="latency/README.md")
    ap.add_argument("--conductor-readme", default=str(HERE.parent / "conductor" / "README.md"))
    ap.add_argument("--host-mode", choices=guard.HOST_MODES, default="m4",
                    help="m4 (idle host, guard.IdleThreshold; the default) or m1-mini (everyday load, "
                         "guard.EverydayThreshold)")
    args = ap.parse_args(argv)
    path = Path(args.export)
    try:
        export = json.loads(path.read_text())
    except (OSError, json.JSONDecodeError) as e:
        print(f"FAIL: cannot read {path}: {e}")
        return 1
    stem = path.with_suffix("")
    md_path = Path(f"{stem}.md")
    md = md_path.read_text() if md_path.exists() else None

    def read(p):
        return Path(p).read_text() if p and Path(p).exists() else None

    explained: dict = {}
    try:
        problems = check(export, md, read(args.readme), read(args.conductor_readme), stem.name, args.host_mode,
                         explained)
    except (KeyError, TypeError, ValueError, AttributeError) as e:  # a malformed export is a failure, not a crash
        problems = [f"malformed export: {type(e).__name__}: {e}"]
    for n, r in (export.get("rows") or {}).items():
        d, lat = r["decisions"], r["latency"]
        print(f"{n:>13}: false cut-offs {d['cut']}/{d['mid_pauses']}, fallback {d['fallback']}/{d['utterances']}, "
              f"retractions {d['retractions']['n']} (lag p90 {d['retractions']['lag_p90']}), latency median "
              f"{lat['median']} p90 {lat['p90']} ({r['latency_status']})")
    st, ch = export.get("status") or {}, export.get("choice") or {}
    print(f"decisions {st.get('decisions')}, deterministic {st.get('deterministic')}, latency {st.get('latency')}; "
          f"choice {ch.get('config')}{' (provisional)' if ch.get('provisional') else ''}")
    for n, utts in explained.items():
        for u, e in utts.items():
            for stall in e["stalls"]:
                print(f"EXPLAINED (m1-mini, Q1): {n} {u} differs between runs; in {stall['run']} the event loop stalled "
                      f"{stall['loop_stall']} s (feed lag {stall['feed_lag']} s, {stall['feed_behind_in_window']} s behind "
                      f"between the judgement and the resumed speech), and verdict {stall['seq']} (pause {stall['pause']}) "
                      f"arrived {stall['late_by']} s after speech resumed ({stall['step']} s after submission, inference "
                      f"{stall['inference_secs']} s; the other runs took {stall['other_runs_steps']} s)")
    for p in problems:
        print(f"FAIL: {p}")
    if problems:
        print(f"{len(problems)} problem(s)")
        return 1
    if args.host_mode == "m1-mini":
        print(f"m1-mini mode: {guard.EVERYDAY_LABEL}")
    if st.get("latency") != "measured":
        print("BLOCKED: the latency is not measured on an idle m4 (decisions pass; the choice is provisional)")
        return 3
    print("PASS")
    return 0


if __name__ == "__main__":
    sys.exit(main())
