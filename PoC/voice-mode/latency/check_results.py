#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Check a latency bench results export (bench.py --export) for completeness
and validity: the VMP-M2 verification (latency_bench_idle_baseline_m4), and
with --baseline the VMP-M3 one (latency_bench_talker_first_audio_improvement).

    python3 check_results.py results/2026-11-02-m4-gpu-server-002.json [--repeat 5] [--readme README.md]
    python3 check_results.py results/2026-11-02-m4-gpu-server-002-m3.json \
        --baseline results/2026-11-02-m4-gpu-server-002.json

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

With --baseline OLD.json (a comparison: the VMP-M3 talker against the
VMP-M2 baseline) the export must also pass everything above, except that it
may leave out cases on purpose: only those in EXCLUDABLE, and only with the
reason recorded in the export. And:
- every accepted run records the talker deploy it ran on (GET /health
  before the run: start time, sources, settings), and that deploy trimmed
  leading silence; every run's talker reported how much it trimmed
  (x.talker.timing `leading_silence_trimmed`);
- the baseline itself passes the checks above (complete, idle);
- the leading silence of the first audible reply (the breakdown's
  "received → audible in playback") is shorter than the baseline's by the
  host mode's rule (judge_shorter): in m4 mode in every case; in m1-mini
  mode (the operator's answer to Q4, decided 2026-11-08 by Zahary Karadjov)
  its median over the cases is shorter and it is shorter in a strict
  majority of the cases, and each case that is not shorter is printed as an
  OUTLIER line beside the result, with its baseline and current medians;
  in both modes its median over the cases is at least MIN_SILENCE_GAIN
  shorter;
- the markdown gives the reason the export records for the cases it leaves
  out;
- the README (and --talker-readme) link the new export.
It prints, per case, the leading silence, the talker's response.created →
first audible audio and the end of speech → first audible reply, before
and after.

With --host-mode m1-mini (the operator's decision of 2026-11-04, by Zahary
Karadjov: these benches run on m1-mini under its everyday load) the
threshold must be guard.EverydayThreshold's instead: every run still records
the conductor host's load and memory pressure before and after (on m1-mini)
and its feed lag, but no limit applies to them; only a run that failed
outright, or failed a talker-side condition, may not count. Since Q2
(decided 2026-11-07 by Zahary Karadjov) gpu-server-002's load is recorded
per run without a limit as well, and the markdown has a "Load per run"
table with both hosts' load for every accepted run; an export taken under
the superseded 2026-11-04 rule (guard.SUPERSEDED_THRESHOLDS, the talker
host's limit kept) is accepted as recorded, its accepted runs re-checked
against the current rule, and a NOTE line counts the attempts that rule set
aside only for the talker host's load (the plan's item (f), Q6: the operator
accepted them as run again, decided 2026-11-08 by Zahary Karadjov). The export must
say it is m1-mini's, the markdown must carry guard.EVERYDAY_LABEL (everyday-use
figures, not comparable in absolute terms with the m4 VMP-M2 baseline), and
a --baseline must itself be an m1-mini export. Without the option (m4, the
default) nothing changes: an m1-mini export fails, since its threshold is not
guard.IdleThreshold's.

With --cloud gemini (VMP-M8: the conductor's Gemini Live adapter through
the bench, `bench.py --preset gemini`) the cases are the cloud preset's
instead of the gpu ones, every run must record guard.cloud_talker() for
that API where the talker host's load and the talker's health would be (a
cloud API has no host of ours and reports no client count), and the steps
in CLOUD_UNMEASURED_STEPS may be missing from every run, because that
talker's protocol has no event for them. The other checks (repeats,
threshold and host mode, the conductor host's load, the breakdown and the
markdown and README) are as above. It cannot be combined with --baseline.

With --local (the operator's Q-local decision of 2026-11-17, by Zahary
Karadjov: the local talker measured on m1-mini, `bench.py --preset local`)
the cases are the local preset's instead of the gpu ones. Every other check
is as for the gpu matrix: the local talker reports its client count and its
deploy over GET /health as the gpu one does, and the host its runs record as
the talker host's is the STT host (--stt, gpu-server-002), whose load and GPU
utilisation are recorded and checked as above. It cannot be combined with
--cloud or --baseline.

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


# Cases a comparison export may leave out, and why it may. The 8000-token
# context cases never reach a first audio (CUDA out of memory: 20 of their 20
# VMP-M2 runs had a reply fail, 1 answered), so no change to how the talker
# starts speaking can show in them, and their OOM leaves the talker
# recovering during later runs (15 VMP-M2 runs were rerun for it).
EXCLUDABLE = {
    "context/ctx8000/question": "8000-token context: CUDA out of memory before any audio",
    "context-update/upd8000/question": "8000-token context: CUDA out of memory before any audio",
    "incremental-context/commit-ctx8000/question": "8000-token context: CUDA out of memory before any audio",
    "incremental-context/incremental-ctx8000/question": "8000-token context: CUDA out of memory before any audio",
}
# The comparison's steps (bench.CHAIN labels).
SILENCE_STEP = "received → audible in playback"
FIRST_AUDIBLE_STEP = "response.created → first audible audio received"
MIN_SILENCE_GAIN = 0.1  # seconds: the median leading silence over the cases must drop by at least this much
# How "shorter than the baseline" is judged over the cases, per host mode
# (judge_shorter). m4: in every case, as VMP-M3 was planned. m1-mini: the
# median over the cases is shorter and a strict majority of the cases is
# shorter (the operator's answer to Q4, decided 2026-11-08 by Zahary
# Karadjov: on m1-mini the measure includes the loaded desktop's playback
# path, so one case may come out longer while the talker's trim held).
SHORTER_RULES = {"m4": "every case", "m1-mini": "median and majority"}
# Chain steps (bench.CHAIN labels) a cloud talker's protocol cannot show, per
# guard.CLOUD_TALKERS spec. Gemini Live acknowledges no commit: with automatic
# activity detection off, activityEnd ends the user's turn and starts the
# reply, and the first server content is the reply itself
# (https://ai.google.dev/api/live, BidiGenerateContentRealtimeInput;
# ../conductor/talkers.py GeminiTalker), so "committed" never happens and
# "commit sent → response.created" is one wait, not two steps.
CLOUD_UNMEASURED_STEPS = {
    "gemini": ("commit sent → committed", "committed → response.created"),
}


def talker_path(cloud: str | None = None, local: bool = False) -> str:
    """The bench.BASE "path" whose cases an export must have: the cloud
    talker's, the local talker's (`local`), else the gpu talker's."""
    if cloud and local:
        raise ValueError("an export is of one talker path: cloud or local, not both")
    return cloud or ("local" if local else "gpu")


def required_groups(excluded: set[str] | None = None, cloud: str | None = None,
                    local: bool = False) -> list[tuple[str, str, str]]:
    """(preset, variant, utterance) of every preset that runs on the gpu path
    (with `cloud`, on that cloud talker's path instead; with `local`, on the
    local talker's), without the `excluded` group names."""
    path = talker_path(cloud, local)
    out = []
    for preset, p in bench.PRESETS.items():
        for variant, over in p["variants"].items():
            if dict(bench.BASE, **over)["path"] != path:
                continue
            out += [(preset, variant, utt) for utt in p["utts"]
                    if group_name(preset, variant, utt) not in (excluded or set())]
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


def check_runs(doc: dict, repeat: int, excluded: set[str] | None = None, host_mode: str = "m4",
               cloud: str | None = None, local: bool = False) -> list[str]:
    problems = []
    if doc.get("schema") != bench.RESULTS_SCHEMA:
        problems.append(f"schema {doc.get('schema')!r}, expected {bench.RESULTS_SCHEMA!r}")
    # The runs are re-checked against the mode's current threshold. An m1-mini
    # export may record the superseded 2026-11-04 rule instead (guard.SUPERSEDED_THRESHOLDS:
    # gpu-server-002's limit kept), which is stricter, so its accepted runs are accepted now too.
    threshold = guard.threshold_for(host_mode)
    if not guard.recorded_threshold(doc.get("threshold"), host_mode)[0]:
        problems.append(f"threshold {doc.get('threshold')} is not guard.{type(threshold).__name__}() "
                        f"{threshold.as_dict()} (--host-mode {host_mode})")
    if doc.get("host_mode", "m4") != host_mode:
        problems.append(f"the export is an {doc.get('host_mode')} export, checked with --host-mode {host_mode}")
    runs = doc.get("runs") or []
    seen = {}
    for r in runs:
        key = (r.get("preset"), r.get("variant"), r.get("utt"), r.get("repeat"))
        seen.setdefault(key, []).append(r)
    for preset, variant, utt in required_groups(excluded, cloud, local):
        for k in range(1, repeat + 1):
            got = seen.get((preset, variant, utt, k), [])
            name = f"{group_name(preset, variant, utt)} repeat {k}"
            if not got:
                problems.append(f"{name}: no run")
            elif len(got) > 1:
                problems.append(f"{name}: {len(got)} runs, expected one")
    required = {(p, v, u) for p, v, u in required_groups(excluded, cloud, local)}
    for r in runs:
        name = r.get("name", "?")
        if (r.get("preset"), r.get("variant"), r.get("utt")) not in required:
            problems.append(f"{name}: not a required {talker_path(cloud, local)} preset/variant/utterance")
        if r.get("accepted") is not True or r.get("rejected"):
            problems.append(f"{name}: not accepted ({r.get('rejected')})")
        for field in ("load_before", "load_after"):
            if not _has_load(r.get(field), server=False):
                problems.append(f"{name}: conductor host {field} missing or incomplete")
        for field in ("server_before", "server_after"):
            if cloud is not None:
                if not guard.is_cloud(r.get(field)) or r[field]["cloud"] != cloud:
                    problems.append(f"{name}: {field} is not the {cloud} cloud talker's record ({r.get(field)})")
            elif not _has_load(r.get(field), server=True):
                problems.append(f"{name}: talker host {field} missing or incomplete")
        if cloud is None and any(guard.is_cloud(r.get(f)) or (isinstance(r.get(f), dict) and "cloud" in r[f])
                                 for f in ("server_before", "server_after", "talker_health_before")):
            # A gpu export has no cloud run: a cloud record here was put in place of a talker host's
            # load or its health, which the gpu checks above may then not have seen.
            problems.append(f"{name}: carries a cloud talker record; only --cloud checks cloud runs")
        if cloud is not None and (not guard.is_cloud(r.get("talker_health_before"))
                                  or r["talker_health_before"]["cloud"] != cloud):
            problems.append(f"{name}: talker_health_before is not the {cloud} cloud talker's record")
        # Re-check the verdict from the recorded values: a run edited into
        # "accepted", or measured above the threshold, fails here.
        reasons = threshold.run_reasons(
            {k: r.get(k) for k in ("rc", "config", "load_before", "load_after", "server_before", "server_after",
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


def check_breakdown(doc: dict, excluded: set[str] | None = None, cloud: str | None = None,
                    local: bool = False) -> list[str]:
    problems = []
    chain = [label for label, _, _ in bench.CHAIN]
    if doc.get("chain") != chain:
        problems.append("chain labels differ from bench.CHAIN")
    breakdown = doc.get("breakdown") or {}
    runs = doc.get("runs") or []
    unmeasured = CLOUD_UNMEASURED_STEPS.get(cloud, ()) if cloud else ()
    for preset, variant, utt in required_groups(excluded, cloud, local):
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
            if value is None and label in unmeasured:
                if recorded.get(label) is not None:
                    problems.append(f"{key}: step {label!r} is {recorded[label]}, but no run has it")
            elif value is None:
                problems.append(f"{key}: step {label!r} missing from every run")
            elif not isinstance(recorded.get(label), (int, float)) or abs(recorded[label] - value) > 0.002:
                problems.append(f"{key}: step {label!r} is {recorded.get(label)}, the runs give {value:.4f}")
        med = statistics.median(audible)
        if not isinstance(bd.get("end_to_audible_median"), (int, float)) or abs(bd["end_to_audible_median"] - med) > 0.002:
            problems.append(f"{key}: end_to_audible_median {bd.get('end_to_audible_median')}, the runs give {med:.4f}")
    return problems


def check_markdown(doc: dict, md: Path, readme: Path, excluded: set[str] | None = None,
                   host_mode: str = "m4", cloud: str | None = None, local: bool = False) -> list[str]:
    problems = []
    if not md.exists():
        return [f"{md}: missing"]
    text = md.read_text()
    flat = " ".join(text.split())  # prettier may rewrap prose
    if host_mode == "m1-mini" and guard.EVERYDAY_LABEL not in flat:
        problems.append(f"{md.name}: does not say these are everyday-use figures (guard.EVERYDAY_LABEL)")
    # The markdown must give the reason the export records for the cases it
    # leaves out (a bench.export defect once printed a rejection reason there).
    why = " ".join(((doc.get("excluded") or {}).get("why") or "").split())
    if excluded and why and f"Why: {why}" not in flat:
        problems.append(f"{md.name}: does not give the recorded reason for the cases left out ({why!r})")
    for needle in ("## Measurement validity", "conductor load before", "talker host load before",
                   "## End of speech → first audible reply, per stage"):
        if needle not in text:
            problems.append(f"{md.name}: no {needle!r}")
    # Table cells are matched with any padding: prettier aligns the columns.
    first_cells = {ln.split("|")[1].strip() for ln in text.splitlines() if ln.startswith("|") and ln.count("|") > 2}
    if host_mode == "m1-mini" and doc.get("threshold") == guard.EverydayThreshold().as_dict():
        # Q2 (decided 2026-11-07 by Zahary Karadjov): gpu-server-002's 1-minute load is recorded
        # per run beside m1-mini's (bench.export's "Load per run"). An export taken under the
        # superseded rule was written before that table existed; its JSON has the same values.
        if bench.PER_RUN_LOAD_HEADING not in text:
            problems.append(f"{md.name}: no {bench.PER_RUN_LOAD_HEADING!r} (gpu-server-002's load per run "
                            "beside m1-mini's)")
        else:
            section = text.split(bench.PER_RUN_LOAD_HEADING, 1)[1].split("\n## ", 1)[0]
            cells = {ln.split("|")[1].strip() for ln in section.splitlines() if ln.startswith("|") and ln.count("|") > 2}
            for r in doc.get("runs") or []:
                if r.get("name") not in cells:
                    problems.append(f"{md.name}: no per-run load row for {r.get('name')}")
    for key in (doc.get("breakdown") or {}):
        if key not in first_cells:
            problems.append(f"{md.name}: no breakdown row for {key}")
    for preset in sorted({p for p, _, _ in required_groups(excluded, cloud, local)}):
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


def load(path: Path) -> tuple[dict | None, list[str]]:
    try:
        return json.loads(path.read_text()), []
    except (OSError, json.JSONDecodeError) as e:
        return None, [f"{path}: {e}"]


def exclusions(doc: dict, allow: bool) -> tuple[set[str], list[str]]:
    """The cases the export left out on purpose (its "excluded" record), and
    the problems with them: only a comparison may leave any out, only those
    in EXCLUDABLE, and only with a reason."""
    rec = doc.get("excluded")
    if not rec:
        return set(), []
    cases = set(rec.get("cases") or [])
    if not allow:
        return cases, [f"the export leaves out {sorted(cases)}; only a comparison (--baseline) may leave cases out"]
    problems = [f"{c}: may not be left out (EXCLUDABLE: {sorted(EXCLUDABLE)})" for c in sorted(cases - set(EXCLUDABLE))]
    if not (rec.get("why") or "").strip():
        problems.append("the export leaves cases out without recording why")
    return cases, problems


def rule_notes(doc: dict, host_mode: str) -> list[str]:
    """What the export's rule means under the current one (printed, not
    problems): the superseded rule it was taken under, and how many of its
    rejected attempts were set aside only for the talker host's load, which
    the current m1-mini rule would have counted (the plan's item (f), Q6:
    the operator accepted that they were run again, decided 2026-11-08 by
    Zahary Karadjov; the count stays as the evidence of what the earlier
    rule set aside)."""
    ok, note = guard.recorded_threshold(doc.get("threshold"), host_mode)
    if not ok or note is None:
        return []
    rejected = doc.get("rejected") or []
    load_only = [r for r in rejected if guard.only_talker_host_load((r.get("bench") or r).get("rejected"))]
    return [note, f"{len(load_only)} of its {len(rejected)} rejected attempts were set aside only for the talker "
                  "host's load, which the current rule records without a limit; they were run again, which the "
                  "operator accepted (the plan's item (f), Q6, decided 2026-11-08 by Zahary Karadjov)"]


def check(path: Path, repeat: int, readme: Path, comparison: bool = False, host_mode: str = "m4",
          cloud: str | None = None, local: bool = False) -> list[str]:
    doc, problems = load(path)
    if doc is None:
        return problems
    excluded, problems = exclusions(doc, comparison)
    return (problems + check_runs(doc, repeat, excluded, host_mode, cloud, local)
            + check_breakdown(doc, excluded, cloud, local)
            + check_markdown(doc, path.with_suffix(".md"), readme, excluded, host_mode, cloud, local))


def check_deploys(doc: dict) -> list[str]:
    """Every accepted run says which talker deploy it ran on, that deploy
    trimmed leading silence, and the talker reported its trim in the run."""
    problems = []
    for r in doc.get("runs") or []:
        name = r.get("name", "?")
        health = r.get("talker_health_before") or {}
        if bench.talker_deploy(health) is None:
            problems.append(f"{name}: the talker deploy is not recorded (no start time/settings in its /health)")
            continue
        trim = ((health.get("settings") or {}).get("trim") or {})
        if not (isinstance(trim.get("rms"), (int, float)) and trim["rms"] > 0):
            problems.append(f"{name}: ran on a talker without the leading-silence trim ({trim})")
        if not (r.get("talker_timing") or {}).get("leading_silence_trimmed") and not r.get("talker_failed"):
            problems.append(f"{name}: the talker reported no leading_silence_trimmed timing")
    return problems


def judge_shorter(pairs: list[tuple[str, float, float]], host_mode: str = "m4") -> dict:
    """Whether a measure is shorter than the baseline's over the cases, by
    the host mode's rule (SHORTER_RULES). `pairs` is (case, new, old) for
    every case that has the measure in both exports.

    - m4: shorter in every case; each case that is not is a problem.
    - m1-mini (the operator's answer to Q4, decided 2026-11-08 by Zahary
      Karadjov): the median over the cases is shorter, and the cases that
      are shorter are a strict majority (more than half). A case that is not
      shorter is an outlier: reported beside the result, not dropped, and
      not a problem by itself.
    In both a case is shorter only when new < old; equal is not shorter.

    Returns {"rule", "passed", "cases", "shorter", "median": (old, new) or
    None, "outliers": [(case, new, old)], "problems": [str]}."""
    if host_mode not in SHORTER_RULES:
        raise ValueError(f"unknown host mode {host_mode!r} (one of {', '.join(SHORTER_RULES)})")
    outliers = [(case, new, old) for case, new, old in pairs if not new < old]
    n, shorter = len(pairs), len(pairs) - len(outliers)
    median = (statistics.median(o for _, _, o in pairs), statistics.median(x for _, x, _ in pairs)) if pairs else None
    problems = []
    if host_mode == "m4":
        problems = [f"{case}: leading silence {new:.2f} s is not shorter than the baseline's {old:.2f} s"
                    for case, new, old in outliers]
    elif pairs:
        if not median[1] < median[0]:
            problems.append(f"median leading silence over the cases {median[0]:.2f} → {median[1]:.2f} s is not "
                            "shorter (m1-mini: the median and a majority of the cases must be shorter)")
        if not 2 * shorter > n:
            problems.append(f"leading silence shorter in {shorter} of {n} cases, not a strict majority (m1-mini: "
                            "the median and a majority of the cases must be shorter)")
    return {"rule": SHORTER_RULES[host_mode], "passed": bool(pairs) and not problems, "cases": n,
            "shorter": shorter, "median": median, "outliers": outliers, "problems": problems}


def comparison(new: dict, old: dict, host_mode: str = "m4") -> tuple[list[dict], list[str], dict]:
    """Per case in both exports: leading silence, first audible audio and end
    → audible, old and new. Returns the rows, the problems (the leading
    silence not shorter by the host mode's rule, judge_shorter, or too small
    a median gain) and the leading silence's judge_shorter verdict."""
    rows, problems = [], []
    nb, ob = new.get("breakdown") or {}, old.get("breakdown") or {}
    for key in sorted(set(nb) & set(ob)):
        n, o = nb[key], ob[key]
        row = {"case": key, "n": n.get("n_audible"), "n_old": o.get("n_audible")}
        for label, field in ((SILENCE_STEP, "silence"), (FIRST_AUDIBLE_STEP, "first_audible")):
            row[field] = ((n.get("steps") or {}).get(label), (o.get("steps") or {}).get(label))
        row["end_to_audible"] = (n.get("end_to_audible_median"), o.get("end_to_audible_median"))
        rows.append(row)
    both = [(r["case"], *r["silence"]) for r in rows if all(isinstance(x, (int, float)) for x in r["silence"])]
    verdict = judge_shorter(both, host_mode)
    problems += verdict["problems"]
    if not both:
        problems.append("no case has a leading silence in both exports")
    else:
        gain = verdict["median"][0] - verdict["median"][1]
        if gain < MIN_SILENCE_GAIN:
            problems.append(f"median leading silence dropped by {gain:.2f} s, less than {MIN_SILENCE_GAIN} s")
    return rows, problems, verdict


def outlier_lines(rows: list[dict], verdict: dict) -> list[str]:
    """One line per case whose leading silence is not shorter, in m1-mini
    mode (Q4: reported beside the result, not dropped): the case, its
    baseline and current medians, and its end → audible for context."""
    if verdict["rule"] != SHORTER_RULES["m1-mini"]:
        return []
    by_case = {r["case"]: r for r in rows}
    out = []
    for case, new, old in verdict["outliers"]:
        e_new, e_old = by_case[case]["end_to_audible"]
        end = (f"{e_old:.2f} → {e_new:.2f} s ({e_new - e_old:+.2f})"
               if all(isinstance(x, (int, float)) for x in (e_new, e_old)) else "not in both")
        out.append(f"OUTLIER (m1-mini, Q4): {case}: leading silence {old:.2f} → {new:.2f} s ({new - old:+.2f}), "
                   f"not shorter than the baseline's; end → audible {end}")
    return out


def print_comparison(rows: list[dict]) -> None:
    def cell(pair):
        new, old = pair
        if not all(isinstance(x, (int, float)) for x in pair):
            return f"{bench.fmt(old)} → {bench.fmt(new)}"
        return f"{old:.2f} → {new:.2f} ({new - old:+.2f})"

    print(f"{'case':52s} {'leading silence':22s} {'response.created → first audible':34s} end → audible (median s)")
    for r in rows:
        print(f"{r['case']:52s} {cell(r['silence']):22s} {cell(r['first_audible']):34s} {cell(r['end_to_audible'])}")


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("results", type=Path, help="the export's .json (its .md is next to it)")
    ap.add_argument("--repeat", type=int, default=5, help="repeats required per case (default %(default)s)")
    ap.add_argument("--readme", type=Path, default=HERE / "README.md")
    ap.add_argument("--baseline", type=Path, help="compare with this earlier export (VMP-M3 against VMP-M2)")
    ap.add_argument("--talker-readme", type=Path, default=HERE.parent / "talker" / "README.md",
                    help="with --baseline: this README must link the export too")
    ap.add_argument("--host-mode", choices=guard.HOST_MODES, default="m4",
                    help="m4 (idle host, guard.IdleThreshold; the default) or m1-mini (everyday load, "
                         "guard.EverydayThreshold); a --baseline is checked in the same mode")
    ap.add_argument("--cloud", choices=sorted(guard.CLOUD_TALKERS),
                    help="the export is of that cloud talker's preset (bench.py --preset gemini, VMP-M8), not the "
                         "gpu matrix")
    ap.add_argument("--local", action="store_true",
                    help="the export is of the local talker's preset (bench.py --preset local; the operator's "
                         "Q-local decision of 2026-11-17), not the gpu matrix")
    args = ap.parse_args(argv)
    if args.cloud and args.baseline is not None:
        ap.error("--cloud cannot be combined with --baseline")
    if args.local and (args.cloud or args.baseline is not None):
        ap.error("--local cannot be combined with --cloud or --baseline")
    problems = check(args.results, args.repeat, args.readme, comparison=args.baseline is not None,
                     host_mode=args.host_mode, cloud=args.cloud, local=args.local)
    rows, verdict = [], None
    if args.baseline is not None:
        old_problems = check(args.baseline, args.repeat, args.readme, host_mode=args.host_mode)
        problems += [f"baseline: {p}" for p in old_problems]
        new, _ = load(args.results)
        old, _ = load(args.baseline)
        if new is not None and old is not None:
            problems += check_deploys(new)
            rows, more, verdict = comparison(new, old, args.host_mode)
            problems += more
        if not args.talker_readme.exists() or args.results.with_suffix(".md").name not in args.talker_readme.read_text():
            problems.append(f"{args.talker_readme.name}: does not link {args.results.with_suffix('.md').name}")
    if rows:
        print_comparison(rows)
        for line in outlier_lines(rows, verdict):
            print(line)
    for path in [args.results] + ([args.baseline] if args.baseline is not None else []):
        doc, _ = load(path)
        for note in rule_notes(doc or {}, args.host_mode):
            print(f"NOTE {path.name}: {note}")
    for p in problems:
        print(f"FAIL {p}")
    if problems:
        print(f"{len(problems)} problem(s) in {args.results}")
        return 1
    doc = json.loads(args.results.read_text())
    excluded = set((doc.get("excluded") or {}).get("cases") or [])
    if args.host_mode == "m1-mini":
        print(f"m1-mini mode: {guard.EVERYDAY_LABEL}")
    if args.cloud:
        print(f"cloud talker {args.cloud}: steps no run can have ({', '.join(CLOUD_UNMEASURED_STEPS[args.cloud])}) "
              "are not required")
    print(f"ok: {len(doc['runs'])} accepted runs ({len(required_groups(excluded, args.cloud, args.local))} cases × {args.repeat}"
          f"{f', {len(excluded)} left out: ' + (doc['excluded'].get('why') or '') if excluded else ''}), "
          f"{len(doc.get('rejected') or [])} rejected attempts recorded, breakdown for "
          f"{len(doc['breakdown'])} cases, {args.results.with_suffix('.md').name} and {args.readme.name} complete")
    if rows and verdict["rule"] == SHORTER_RULES["m4"]:
        print(f"compared with {args.baseline.name}: {len(rows)} cases, leading silence shorter in every one")
    elif rows:
        (m_old, m_new), k = verdict["median"], len(verdict["outliers"])
        print(f"compared with {args.baseline.name}: {len(rows)} cases, median leading silence {m_old:.2f} → "
              f"{m_new:.2f} s, shorter in {verdict['shorter']} of {verdict['cases']} (m1-mini: median and majority, "
              f"Q4){f'; {k} outlier(s) listed above' if k else ''}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
