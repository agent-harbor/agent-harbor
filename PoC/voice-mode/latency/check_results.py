#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Check a latency bench results export (bench.py --export) for completeness
and validity: the VMP-M2 verification (latency_bench_idle_baseline_m4).

    python3 check_results.py results/2026-11-02-m4-gpu-server-002.json [--repeat 5] [--readme README.md]

It fails (exit 1, one line per problem) unless:
- the JSON has every gpu preset × variant × utterance of bench.PRESETS
  (the `local` preset needs a talker on the conductor host and is not part of
  the gpu baseline), each repeat 1..N exactly once, accepted;
- the threshold recorded is guard.IdleThreshold's, unloosened, and every
  accepted run satisfies it when re-checked from its recorded values: the
  conductor host's and the talker host's load before and after the run,
  memory pressure, GPU utilisation, the talker's client count before
  (0) and during (1) the run, the conductor's feed lag, and the talker's
  recovery: no accepted run may have found the talker still recovering from
  an earlier run's GPU out-of-memory (`oom_recovery` / `replay` with no OOM
  failure of its own), and the recorded counts may not be fewer than the
  run's own talker timings and failures show;
- the per-stage breakdown from the true end of speech is present for every
  group and matches a recomputation from the runs (a group whose every run
  the talker failed must record those failures instead);
- the markdown next to the JSON has the validity section, the breakdown
  table with a row per group and a section per preset, and the README links
  it and carries the breakdown.

Standard library only (bench.py and guard.py are imported for the matrix and
the threshold; neither needs the conductor's venv at import time).
"""

# cspell:ignore loadavg ncpu

from __future__ import annotations

import argparse
import json
import statistics
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

import bench  # noqa: E402
import guard  # noqa: E402


def required_groups() -> list[tuple[str, str, str]]:
    """(preset, variant, utterance) of every preset that runs on the gpu path."""
    out = []
    for preset, p in bench.PRESETS.items():
        for variant, over in p["variants"].items():
            if dict(bench.BASE, **over)["path"] != "gpu":
                continue
            out += [(preset, variant, utt) for utt in p["utts"]]
    return out


def group_name(preset, variant, utt) -> str:
    return "/".join(k or "base" for k in (preset, variant, utt))


def _has_load(snap, server: bool) -> bool:
    if not isinstance(snap, dict):
        return False
    load = snap.get("loadavg")
    ok = isinstance(load, list) and len(load) == 3 and all(isinstance(x, (int, float)) for x in load)
    ok = ok and isinstance(snap.get("ncpu"), int)
    if server:
        gpus = snap.get("gpus")
        ok = ok and isinstance(gpus, list) and bool(gpus) and all(isinstance(g.get("util_pct"), int) for g in gpus)
    else:
        ok = ok and snap.get("memory_pressure") in guard.MEMORY_PRESSURE.values()
    return ok


def check_runs(doc: dict, repeat: int) -> list[str]:
    problems = []
    if doc.get("schema") != bench.RESULTS_SCHEMA:
        problems.append(f"schema {doc.get('schema')!r}, expected {bench.RESULTS_SCHEMA!r}")
    threshold = guard.IdleThreshold()
    if doc.get("threshold") != threshold.as_dict():
        problems.append(f"threshold {doc.get('threshold')} is not guard.IdleThreshold() {threshold.as_dict()}")
    runs = doc.get("runs") or []
    seen = {}
    for r in runs:
        key = (r.get("preset"), r.get("variant"), r.get("utt"), r.get("repeat"))
        seen.setdefault(key, []).append(r)
    for preset, variant, utt in required_groups():
        for k in range(1, repeat + 1):
            got = seen.get((preset, variant, utt, k), [])
            name = f"{group_name(preset, variant, utt)} repeat {k}"
            if not got:
                problems.append(f"{name}: no run")
            elif len(got) > 1:
                problems.append(f"{name}: {len(got)} runs, expected one")
    required = {(p, v, u) for p, v, u in required_groups()}
    for r in runs:
        name = r.get("name", "?")
        if (r.get("preset"), r.get("variant"), r.get("utt")) not in required:
            problems.append(f"{name}: not a required gpu preset/variant/utterance")
        if r.get("accepted") is not True or r.get("rejected"):
            problems.append(f"{name}: not accepted ({r.get('rejected')})")
        for field in ("load_before", "load_after"):
            if not _has_load(r.get(field), server=False):
                problems.append(f"{name}: conductor host {field} missing or incomplete")
        for field in ("server_before", "server_after"):
            if not _has_load(r.get(field), server=True):
                problems.append(f"{name}: talker host {field} missing or incomplete")
        # Re-check the verdict from the recorded values: a run edited into
        # "accepted", or measured above the threshold, fails here.
        reasons = threshold.run_reasons(
            {k: r.get(k) for k in ("rc", "load_before", "load_after", "server_before", "server_after",
                                   "talker_health_before", "talker_recovery")},
            {"talker_clients_max": r.get("talker_clients_max"), "feed_lag_max": r.get("feed_lag_max")})
        problems += [f"{name}: {why}" for why in reasons]
        problems += [f"{name}: {why}" for why in recovery_understated(r)]
    return problems


def recovery_understated(r: dict) -> list[str]:
    """The recorded talker_recovery counts cover the whole run, so they can be
    no fewer than what the measured utterance's talker timings and the run's
    failed replies show (an edited or dropped count fails here)."""
    rec = r.get("talker_recovery")
    if not isinstance(rec, dict):
        return []  # run_reasons already reports it as not recorded
    timing = r.get("talker_timing") or {}
    seen = {"oom_recoveries": len(timing.get("oom_recovery") or []), "replays": len(timing.get("replay") or []),
            "oom_failures": sum(1 for m in r.get("talker_failed") or [] if guard.is_oom(m))}
    return [f"talker_recovery {k} {rec.get(k)} < {n} in the run's own record"
            for k, n in seen.items() if isinstance(rec.get(k), int) and rec[k] < n]


def check_breakdown(doc: dict) -> list[str]:
    problems = []
    chain = [label for label, _, _ in bench.CHAIN]
    if doc.get("chain") != chain:
        problems.append("chain labels differ from bench.CHAIN")
    breakdown = doc.get("breakdown") or {}
    runs = doc.get("runs") or []
    for preset, variant, utt in required_groups():
        key = group_name(preset, variant, utt)
        rs = [r for r in runs if (r.get("preset"), r.get("variant"), r.get("utt")) == (preset, variant, utt)]
        bd = breakdown.get(key)
        if bd is None:
            problems.append(f"{key}: no per-stage breakdown")
            continue
        steps, total = bench.chain_steps(rs)
        audible = [r["from_true_end"]["audible_playback"] for r in rs
                   if "audible_playback" in (r.get("from_true_end") or {})]
        if not audible:
            if not rs or not all(r.get("talker_failed") for r in rs):
                problems.append(f"{key}: no run reached an audible reply and the talker failures are not recorded")
            continue
        recorded = bd.get("steps") or {}
        for label, value in zip(chain, steps):
            if value is None:
                problems.append(f"{key}: step {label!r} missing from every run")
            elif not isinstance(recorded.get(label), (int, float)) or abs(recorded[label] - value) > 0.002:
                problems.append(f"{key}: step {label!r} is {recorded.get(label)}, the runs give {value:.4f}")
        med = statistics.median(audible)
        if not isinstance(bd.get("end_to_audible_median"), (int, float)) or abs(bd["end_to_audible_median"] - med) > 0.002:
            problems.append(f"{key}: end_to_audible_median {bd.get('end_to_audible_median')}, the runs give {med:.4f}")
    return problems


def check_markdown(doc: dict, md: Path, readme: Path) -> list[str]:
    problems = []
    if not md.exists():
        return [f"{md}: missing"]
    text = md.read_text()
    for needle in ("## Measurement validity", "conductor load before", "talker host load before",
                   "## End of speech → first audible reply, per stage"):
        if needle not in text:
            problems.append(f"{md.name}: no {needle!r}")
    # Table cells are matched with any padding: prettier aligns the columns.
    first_cells = {ln.split("|")[1].strip() for ln in text.splitlines() if ln.startswith("|") and ln.count("|") > 2}
    for key in (doc.get("breakdown") or {}):
        if key not in first_cells:
            problems.append(f"{md.name}: no breakdown row for {key}")
    for preset in sorted({p for p, _, _ in required_groups()}):
        if f"### {preset}\n" not in text:
            problems.append(f"{md.name}: no section for preset {preset}")
    if not readme.exists():
        problems.append(f"{readme}: missing")
    else:
        rt = readme.read_text()
        if md.name not in rt:
            problems.append(f"{readme.name}: does not link {md.name}")
        if "true end → VAD pause" not in rt.split(md.name, 1)[-1]:
            problems.append(f"{readme.name}: no per-stage breakdown from the true end of speech after the link to "
                            f"{md.name}")
    return problems


def check(path: Path, repeat: int, readme: Path) -> list[str]:
    try:
        doc = json.loads(path.read_text())
    except (OSError, json.JSONDecodeError) as e:
        return [f"{path}: {e}"]
    return check_runs(doc, repeat) + check_breakdown(doc) + check_markdown(doc, path.with_suffix(".md"), readme)


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("results", type=Path, help="the export's .json (its .md is next to it)")
    ap.add_argument("--repeat", type=int, default=5, help="repeats required per case (default %(default)s)")
    ap.add_argument("--readme", type=Path, default=HERE / "README.md")
    args = ap.parse_args(argv)
    problems = check(args.results, args.repeat, args.readme)
    for p in problems:
        print(f"FAIL {p}")
    if problems:
        print(f"{len(problems)} problem(s) in {args.results}")
        return 1
    doc = json.loads(args.results.read_text())
    print(f"ok: {len(doc['runs'])} accepted runs ({len(required_groups())} cases × {args.repeat}), "
          f"{len(doc.get('rejected') or [])} rejected attempts recorded, breakdown for "
          f"{len(doc['breakdown'])} cases, {args.results.with_suffix('.md').name} and {args.readme.name} complete")
    return 0


if __name__ == "__main__":
    sys.exit(main())
