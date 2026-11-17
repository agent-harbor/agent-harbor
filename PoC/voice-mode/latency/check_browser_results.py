#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Check a browser voice bench export (browser_bench.py; VMP-M7).

    python3 check_browser_results.py results/2026-11-03-m4-browser-local.json
    python3 check_browser_results.py --host-mode m1-mini results/2026-11-17-m1-mini-browser-grok.json

Exit 0 when every check holds, 1 with the problems listed otherwise. The
checks, each against browser_bench's own definitions (the file cannot loosen
them):
- schema, criterion, idle threshold and utterances are the bench's, and the
  kind matches the service (local-test: functional; a provider: measurement,
  or diagnostic when run with --any-load);
- every utterance x repeat has exactly one accepted run, and each run's
  service and name are the export's;
- each run is clean (ok, no problems, driver exit 0) and isolated: its
  microphone labels are the fake device's, no process of the browser ran
  CoreAudio IO (no_real_audio_device, with the per-process source sampled),
  the browser had the silent-output switches;
- the stages are complete and in order (microphone open < speech onset <
  true end < first audible reply < last audible reply), the true end is the
  onset plus the utterance's speech, and every "from the true end" value
  equals a recomputation from the stages;
- the conductor host's load is recorded before and after every run; for a
  measurement each is within guard.IdleThreshold; a functional or diagnostic
  export says it is not a latency measurement (note and markdown);
- a provider run's page was signed in (the driver's login check), and no
  transcript carries an e-mail address (account identifiers stay out of the
  repository);
- local-test only: the captured reply matches the page's reply (spectrogram
  correlation >= the criterion) and the page's assistant caption is its reply
  text;
- the summary equals a recomputation (browser_bench.summarize);
- the markdown has a row per utterance and per run (found by the first
  cell), says "Not a latency measurement" for a functional export, and
  latency/README.md links it.

With --host-mode m1-mini (the operator's answer to Q15, decided 2026-11-16 by
Zahary Karadjov: the 2026-11-04 m1-mini decision applies to this bench) the
threshold must be guard.EverydayThreshold's exactly, and the export must be
an m1-mini one (`host_mode`): a provider export is then a measurement (no
--any-load diagnostic), every run's load record names m1-mini and carries its
1-minute load and memory pressure before and after (no load limit), the
note is browser_bench.EVERYDAY_NOTE, and the markdown carries
guard.EVERYDAY_LABEL and, in each run's row, its load and memory pressure
before and after. Without the option (m4, the default) nothing changes: the
idle threshold applies, and an m1-mini export fails (its mode and threshold
are not m4's). An export that records no host mode is an m4 one.

An m1-mini export taken with `--max-load L` (the operator's decision of
2026-11-17 by Zahary Karadjov, "load at most 16" for the Grok rerun) records
`max_load`; every accepted run's 1-minute load before it must then be at
most L (browser_bench.run_reasons). Only an m1-mini measurement may record
one, and it must be a positive number.
It prints the per-utterance table.
"""

from __future__ import annotations

import argparse
import json
import re
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

import browser_bench as bb  # noqa: E402
import guard  # noqa: E402

README = HERE / "README.md"
# An account identifier in a transcript (the page's own text may name the account).
EMAIL = re.compile(r"[A-Za-z0-9._%+-]+@[A-Za-z0-9-]+\.[A-Za-z0-9.-]+")


def everyday_row_problems(run: dict, row: list[str] | None) -> list[str]:
    """m1-mini: the run's markdown row shows the load and memory pressure the
    run recorded, before and after (browser_bench.markdown's columns)."""
    name = run.get("name", "?")
    if row is None:
        return []  # reported as a missing row
    want = [bb.fmt(bb.load_of(run, "load_before")), bb.fmt(bb.load_of(run, "load_after")), bb.pressure_cell(run)]
    if row[5:8] != want:
        return [f"{name}: its markdown row does not show its load and memory pressure before / after ({want})"]
    return []


def run_problems(doc: dict, run: dict, threshold: guard.IdleThreshold) -> list[str]:
    name = run.get("name", "?")
    max_load = doc.get("max_load")
    max_load = max_load if isinstance(max_load, (int, float)) and not isinstance(max_load, bool) else None
    out = [f"{name}: {r}" for r in bb.run_reasons(threshold, doc.get("kind"), run, max_load)]
    if run.get("rc") != 0:
        out.append(f"{name}: driver exit {run.get('rc')}")
    if run.get("service") != doc.get("service"):
        out.append(f"{name}: service {run.get('service')!r}, the export's is {doc.get('service')!r}")
    if name != f"{doc.get('stamp')}-{doc.get('service')}-{run.get('utt')}-r{run.get('repeat')}":
        out.append(f"{name}: not the bench's run name for its case")
    ev = run.get("evidence") or {}
    if ev.get("audio_processes_available") is not True or not ev.get("audio_process_samples"):
        out.append(f"{name}: the per-process audio monitor did not sample the run")
    s = run.get("stages") or {}
    missing = [k for k in bb.STAGE_KEYS if not isinstance(s.get(k), (int, float))]
    if missing:
        out.append(f"{name}: stages missing: {', '.join(missing)}")
        return out
    order = ("mic_opened", "input_onset", "true_speech_end", "reply_first_audible", "reply_last_audible")
    for a, b in zip(order, order[1:]):
        if not s[a] < s[b]:
            out.append(f"{name}: {a} ({s[a]}) is not before {b} ({s[b]})")
    tol = bb.CRITERION["stage_tolerance_s"]
    speech = run.get("speech_s")
    if not isinstance(speech, (int, float)) or abs(s["true_speech_end"] - s["input_onset"] - speech) > tol:
        out.append(f"{name}: true_speech_end is not input_onset + speech_s ({speech})")
    fe = run.get("from_true_end") or {}
    for k in bb.FROM_END_KEYS:
        want = s[k] - s["true_speech_end"]
        if not isinstance(fe.get(k), (int, float)) or abs(fe[k] - want) > tol:
            out.append(f"{name}: from_true_end.{k} {fe.get(k)} is not {want:.3f} (from the stages)")
    for side, text in (run.get("transcript") or {}).items():
        if isinstance(text, str) and EMAIL.search(text):
            out.append(f"{name}: the {side} transcript carries an e-mail address (strip account identifiers)")
    if doc.get("service") == "local-test":
        m = run.get("reply_match") or {}
        corr = m.get("correlation")
        if not isinstance(corr, (int, float)) or corr < bb.CRITERION["local_reply_min_correlation"]:
            out.append(f"{name}: the captured reply does not match the page's reply (correlation {corr})")
        if (run.get("transcript") or {}).get("assistant") != bb.LOCAL_REPLY:
            out.append(f"{name}: the page's assistant caption is not its reply text")
    return out


def check(path: Path, readme: Path = README, host_mode: str = "m4") -> list[str]:
    try:
        doc = json.loads(path.read_text())
    except (OSError, ValueError) as e:
        return [f"cannot read {path}: {e}"]
    problems = []
    if doc.get("schema") != bb.SCHEMA:
        problems.append(f"schema {doc.get('schema')!r}, expected {bb.SCHEMA!r}")
    if doc.get("criterion") != bb.CRITERION:
        problems.append("the criterion is not browser_bench.CRITERION")
    threshold = guard.threshold_for(host_mode)
    everyday = host_mode == "m1-mini"
    # Exactly the mode's current threshold: the browser bench never ran under
    # a superseded one (guard.SUPERSEDED_THRESHOLDS are the conductor bench's).
    if doc.get("threshold") != threshold.as_dict():
        problems.append(f"the threshold is not guard.{type(threshold).__name__}'s (--host-mode {host_mode})"
                        if everyday else "the idle threshold is not guard.IdleThreshold's")
    recorded_mode = doc.get("host_mode", "m4")  # an export that records none is an m4 one
    if recorded_mode != host_mode:
        problems.append(f"the export is an {recorded_mode} export, checked with --host-mode {host_mode}")
    max_load = doc.get("max_load")
    if max_load is not None:
        if isinstance(max_load, bool) or not isinstance(max_load, (int, float)) or not max_load > 0:
            problems.append(f"max_load {max_load!r} is not a positive load")
        elif not (everyday and doc.get("kind") == "measurement"):
            problems.append("max_load (--max-load) applies only to an m1-mini measurement")
    if doc.get("utterances") != bb.UTTERANCES:
        problems.append("the utterances are not browser_bench.UTTERANCES")
    service = doc.get("service")
    if service not in bb.SERVICES:
        problems.append(f"unknown service {service!r}")
    else:
        # m1-mini measures at any load, so it has no --any-load diagnostic.
        allowed = {bb.kind_of(service)} | (set() if everyday else {bb.kind_of(service, any_load=True)})
        if doc.get("kind") not in allowed:
            problems.append(f"kind {doc.get('kind')!r}, but {service} runs are {' or '.join(sorted(map(repr, allowed)))}")
    not_latency = doc.get("kind") in ("functional", "diagnostic")
    if not_latency and doc.get("note") != bb.NOTES.get(doc.get("kind")):
        problems.append(f"a {doc.get('kind')} export must say it is not a latency measurement (browser_bench.NOTES)")
    if everyday and doc.get("kind") == "measurement" and doc.get("note") != bb.EVERYDAY_NOTE:
        problems.append("an m1-mini measurement must say it was judged by guard.EverydayThreshold "
                        "(browser_bench.EVERYDAY_NOTE)")
    repeat = doc.get("repeat") if isinstance(doc.get("repeat"), int) else 0
    if repeat < 1:
        problems.append("no repeats")
    runs = doc.get("runs") or []
    seen: dict[tuple, int] = {}
    for r in runs:
        key = (r.get("utt"), r.get("repeat"))
        seen[key] = seen.get(key, 0) + 1
    for utt in bb.UTTERANCES:
        for rep in range(1, repeat + 1):
            n = seen.get((utt, rep), 0)
            if n != 1:
                problems.append(f"{utt} repeat {rep}: {n} accepted runs, expected 1")
    for r in runs:
        if not r.get("accepted"):
            problems.append(f"{r.get('name')}: listed as a run but not accepted")
        problems += run_problems(doc, r, threshold)
    if doc.get("summary") != bb.summarize(runs):
        problems.append("the summary does not match a recomputation")
    md = path.with_suffix(".md")
    try:
        text = md.read_text()
    except OSError:
        problems.append(f"{md.name} is missing")
        text = None
    if text is not None:
        rows = {}
        for ln in text.splitlines():
            if ln.startswith("|") and ln.count("|") >= 3:
                cells = [c.strip() for c in ln.split("|")[1:-1]]
                rows.setdefault(cells[0], cells)
        first_cells = set(rows)
        for utt in bb.UTTERANCES:
            if utt not in first_cells:
                problems.append(f"{md.name} has no row for utterance {utt}")
        for r in runs:
            if r.get("name") not in first_cells:
                problems.append(f"{md.name} has no row for run {r.get('name')}")
        if not_latency and "Not a latency measurement" not in text:
            problems.append(f"{md.name} does not say the {doc.get('kind')} run is not a latency measurement")
        if everyday:
            if guard.EVERYDAY_LABEL not in " ".join(text.split()):  # prettier may rewrap prose
                problems.append(f"{md.name} does not say these are everyday-use figures (guard.EVERYDAY_LABEL)")
            for r in runs:
                problems += everyday_row_problems(r, rows.get(r.get("name")))
    try:
        if md.name not in readme.read_text():
            problems.append(f"latency/README.md does not link {md.name}")
    except OSError:
        problems.append(f"{readme} is missing")
    return problems


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("export", type=Path, help="the export's .json")
    ap.add_argument("--host-mode", choices=guard.HOST_MODES, default="m4",
                    help="m4 (idle host, guard.IdleThreshold; the default) or m1-mini (everyday load, "
                         "guard.EverydayThreshold)")
    args = ap.parse_args(sys.argv[1:] if argv is None else argv)
    path = args.export
    problems = check(path, host_mode=args.host_mode)
    try:
        doc = json.loads(path.read_text())
        s = bb.summarize(doc.get("runs") or [])
        print(f"{doc.get('service')} ({doc.get('kind')}); end of speech -> first audible reply, seconds")
        print("utterance  runs  median   min    max")
        for utt, u in s["utterances"].items():
            print(f"{utt:<9}  {u['runs']:>4}  {bb.fmt(u['first_audible_median']):>6} "
                  f"{bb.fmt(u['first_audible_min']):>6} {bb.fmt(u['first_audible_max']):>6}")
        print(f"conductor host 1-min load {s['load_1min']}")
        if args.host_mode == "m1-mini":
            print(f"m1-mini mode: {guard.EVERYDAY_LABEL}")
    except (OSError, ValueError, KeyError, TypeError):
        pass
    for p in problems:
        print(f"FAIL: {p}")
    print("PASS" if not problems else f"{len(problems)} problems")
    return 0 if not problems else 1


if __name__ == "__main__":
    sys.exit(main())
