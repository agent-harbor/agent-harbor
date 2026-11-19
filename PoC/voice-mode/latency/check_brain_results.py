#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Check a brain first-event results export (brain_bench.py --export): the
VMP-M5 verification latency_bench_brain_first_event.

    python3 check_brain_results.py results/2026-11-03-m4-brain.json [--repeat 3] [--readme README.md]

It fails (exit 1, one line per problem) unless:
- the schema is brain_bench.SCHEMA and the questions and variants are
  brain_bench's (the file cannot redefine them);
- every case of brain_bench.CASES (late, early and early-facts × each
  question) has repeats 1..N exactly once, each accepted;
- the threshold recorded is guard.IdleThreshold's, and every run satisfies
  it when re-checked from its recorded values (both hosts' load before and
  after, memory pressure, GPU use, talker clients, feed lag, talker
  recovery). The conductor host's load limit may be raised from 0.25 to
  0.5 × its CPUs (4.0 to 8.0 on m4) only by a load control recorded in the
  file that passes its own criterion, which this checker recomputes from the
  control's raw values (CONTROL_METRICS; an exact two-sided Mann-Whitney
  test) and which must have been fixed before its first run;
- every run's measurement (first useful event, first note, when the request
  was sent, the breakdown of the answering turn) equals a recomputation
  from the raw conductor and brain records the file carries
  (brain_bench.measure), and the per-case summary equals a recomputation
  from the runs;
- the variants did what they say: a late run sent no early request, an
  early run's request carried a stable partial and left before the final
  transcript, and the brain of an early-facts run (only) had prefetched
  facts;
- every answering turn has model telemetry, and its model, tool, hook and
  other times add up to its wall time;
- no run's brain turn is a provider refusal, for its usage limit or for
  the account (brain_bench.run_limit, by way of
  brain_bench.measurement_reasons): such a run failed outright, it is not
  an unanswered result;
- an export whose brain route (brain_bench.brain_route) is
  brain_bench.AH_ACP_ROUTE, Agent Harbor's ACP server, records how: the
  brain agent argv (`brain_agent_argv`, carrying --ah-acp-server, and every
  run's the same), and the ah build (`ah_build`: its `ah --version` output,
  and the commit, null when the bench was not given one through AH_COMMIT);
  its markdown names the route (brain_bench.route_line). Then the results
  can state that the bench ran through ah's account selection. An export
  that names no route predates the record and is not checked for it;
- the markdown next to the JSON has the validity section and a summary row
  per case, and the README links it. Table rows are compared cell by cell
  (markdown_rows), so the padding the repository's prettier hook adds to a
  committed export's tables does not matter, as in check_turn_results and
  check_stt_prompt_results.
It prints the first useful event per case, late against early.

With --host-mode m1-mini (the benches run on m1-mini under its everyday
load, decided 2026-11-04, and this bench's Claude Code sessions may run
there, Q3, decided 2026-11-07, both by Zahary Karadjov) the threshold must
be guard.EverydayThreshold's, exactly, with no load control: every run is
re-checked against it (both hosts' load and m1-mini's memory pressure
recorded, no limit; a run that failed outright does not count). The export
must say it is m1-mini's, the accepted runs must have run in
brain_bench.plan's alternating order (each question's variants back to
back, the first rotating by repeat), and the markdown must carry
guard.EVERYDAY_LABEL and a row per run with both hosts' load. Without the
option (m4, the default) nothing changes, and an m1-mini export fails.

With --cloud gemini (brain_bench.py --cloud; VMP-M11, Q2, decided
2026-11-17 by Zahary Karadjov) the export must name that cloud talker, and
every run must declare it in its configuration (guard.cloud_spec_of) and
carry its guard.cloud_talker() records, which guard's thresholds then check
in place of the talker host's load and client count. Without --cloud a
cloud export, and any run that declares a cloud talker, fails; with it, so
does a run that does not. --variants (comma-separated) names the variants
the export ran, each over both questions, in place of all of
brain_bench.VARIANTS; the export's recorded `cases` (an export without them
ran all of brain_bench.CASES) must be exactly those, and the repeats, the
order and the summary are checked over them.

With --browser SERVICE (brain_bench.py --browser; VMP-M11, the brain's answer
spoken on a browser path) the export must name that browser talker, and
every run must declare it (`config.path` "browser-SERVICE",
guard.BROWSER_TALKERS) and carry its guard.cloud_talker() records, as a
cloud run does; each run must also pass browser_brain.browser_reasons again
from the records it carries: the browser's isolation, login and profile
(browser_bench.turn_reasons), the brain asked once at the true end of
speech, its note (unless it gave none, or a refusal) typed in the
conductor's template into the same, live voice conversation after the
page's reply and its grace, joining the conversation where the page shows
one, and answered aloud with no audio while it was typed. The early
variants' "before the final transcript" condition does not apply (no
speech recognition on this path). --browser local-test exports are
functional runs, accepted only as such.

Every export that carries the brain's answer spoken (`spoken`; a browser
export must) must have it equal to a recomputation from its runs
(brain_bench.spoken_summary), with its rows in the markdown. A browser export
must record its pacing range (`pace`) and each run's pause (`paused_s`: 0
for the bench's first conversation, else within the range). A provider's
(chatgpt, grok) range must lie within 60-180 s (brain_bench.PROVIDER_PACE),
and every conversation after its first, rejected attempts included, must have
paused within it, so an export with no pauses fails (check_pace); the local
test page is exempt (its default is 0-0).
An export that
records --max-load must have every accepted run's load before it within it.

A named allowance (ALLOWANCES) is the one exception to "repeats 1..N": the
operator accepted one export's question with fewer runs, by name. It applies
only to the export whose file stem it names and only to that question, and
only when that question has exactly the allowed runs, repeats 1..n; then the
runs n+1..N are allowed to be missing, and the alternating order is checked
against brain_bench.plan without them. Every other check applies in full. The
allowance and its decision are printed (ALLOWANCE) on every check of that
export, applied or not, so it is never silent.

Standard library only (brain_bench, bench and guard need nothing else at
import time).
"""

# cspell:ignore loadavg ncpu

from __future__ import annotations

import argparse
import itertools
import json
import statistics
import sys
from pathlib import Path

import brain_bench
import guard

HERE = Path(__file__).resolve().parent
TOLERANCE = 0.011  # seconds: the breakdown's parts are rounded to milliseconds each
# The load control (README.md "Measurement validity"): per metric, the
# loaded runs' median is within the reference IQR of the reference median,
# and a two-sided Mann-Whitney test of loaded against reference has p >= ALPHA.
CONTROL_METRICS = ("first_note", "sent", "other")
ALPHA = 0.05
CONTROL_FRACTION = 0.5  # the most a passing control allows (8.0 on m4's 16 CPUs)

# Named allowances: an export (its file stem) and a question whose runs the
# operator accepted short of the required repeats, each decided by name. This
# is a table of decisions, not a rule: a new entry needs a new decision by the
# operator, cited in its "decision". `runs` is the exact number of accepted
# runs (repeats 1..runs) that the decision accepts.
ALLOWANCES: dict[tuple[str, str], dict] = {
    ("2026-11-19-m1-mini-grok-brain", "repos"): {
        "runs": 2,
        "decision": "accepted 2026-11-19 by Zahary Karadjov (Q14 a): Grok repos with n=2 (31.20 s), "
                    "recorded as a deviation; no run records rebuilt and no 7th conversation run",
        "reason": "the 3rd repos run was correctly rejected because Grok spoke while the note was being "
                  "typed; the 6-conversation cap was reached; and the raw run records needed to resume "
                  "the bench were deleted",
    },
}


def mann_whitney_p(a: list[float], b: list[float]) -> float:
    """Exact two-sided Mann-Whitney U p-value (ties count one half), by
    enumerating every split of the pooled values: fine for the handful of
    runs a control has."""
    pooled = a + b
    n = len(a)

    def u(xs, ys):
        return sum(1.0 if x > y else 0.5 if x == y else 0.0 for x in xs for y in ys)

    mean = n * len(b) / 2
    observed = abs(u(a, b) - mean)
    splits = list(itertools.combinations(range(len(pooled)), n))
    extreme = 0
    for idx in splits:
        xs = [pooled[i] for i in idx]
        ys = [pooled[i] for i in range(len(pooled)) if i not in idx]
        if abs(u(xs, ys) - mean) >= observed - 1e-9:
            extreme += 1
    return extreme / len(splits)


def control_verdict(control: dict) -> tuple[bool, list[str], dict]:
    """Recompute a load control's decision from its raw values: (passes,
    problems, per-metric results)."""
    problems, results = [], {}
    ref, loaded = control.get("reference") or [], control.get("loaded") or []
    default = guard.IdleThreshold().load_fraction
    if len(ref) < 3 or len(loaded) < 3:
        problems.append(f"load control: {len(ref)} reference and {len(loaded)} loaded runs, at least 3 each needed")
    for runs, fraction, what in ((ref, default, "reference"), (loaded, CONTROL_FRACTION, "loaded")):
        for r in runs:
            peak, limit = max(r["load_before"], r["load_after"]), fraction * r["ncpu"]
            if peak > limit:
                problems.append(f"load control: {what} run {r['name']} at load {peak:.2f} > {limit:.2f}")
    criterion = control.get("criterion") or {}
    if criterion.get("fixed_at") is None or not ref or criterion["fixed_at"] >= min(
            r["started"] for r in ref + loaded):
        problems.append("load control: the criterion was not fixed before the first control run")
    if list(criterion.get("metrics") or []) != list(CONTROL_METRICS) or criterion.get("alpha") != ALPHA:
        problems.append("load control: the criterion is not CONTROL_METRICS at ALPHA")
    passes = not problems
    for metric in CONTROL_METRICS:
        a = [r[metric] for r in ref if isinstance(r.get(metric), (int, float))]
        b = [r[metric] for r in loaded if isinstance(r.get(metric), (int, float))]
        if len(a) < 3 or len(b) < 3:
            results[metric] = {"ok": False, "why": "fewer than 3 values"}
            passes = False
            continue
        q1, q3 = brain_bench.bench.pct(a, 0.25), brain_bench.bench.pct(a, 0.75)
        diff = statistics.median(b) - statistics.median(a)
        p = mann_whitney_p(b, a)
        ok = abs(diff) <= (q3 - q1) and p >= ALPHA
        results[metric] = {"median_reference": round(statistics.median(a), 3), "median_loaded": round(statistics.median(b), 3),
                           "difference": round(diff, 3), "reference_iqr": round(q3 - q1, 3), "p": round(p, 4), "ok": ok}
        passes = passes and ok
    return passes, problems, results


def check_threshold(doc: dict, host_mode: str = "m4") -> tuple[guard.IdleThreshold, list[str]]:
    """The threshold the runs are re-checked against, and why the file's is not acceptable."""
    problems = []
    if host_mode != "m4":
        current = guard.threshold_for(host_mode)
        if doc.get("threshold") != current.as_dict():
            problems.append(f"threshold {doc.get('threshold')} is not guard.{type(current).__name__}'s "
                            f"(--host-mode {host_mode})")
        if doc.get("load_control"):
            problems.append(f"a load control in an {host_mode} export: no load limit applies there")
        return current, problems
    default = guard.IdleThreshold()
    recorded = doc.get("threshold") or {}
    fraction = recorded.get("load_fraction")
    others = {k: v for k, v in default.as_dict().items() if k != "load_fraction"}
    if {k: recorded.get(k) for k in others} != others:
        problems.append(f"threshold {recorded} loosens guard.IdleThreshold beyond the load fraction")
    if fraction == default.load_fraction:
        return default, problems
    if fraction != CONTROL_FRACTION:
        problems.append(f"load fraction {fraction}: only {default.load_fraction}, or {CONTROL_FRACTION} with a "
                        "passing load control, is allowed")
        return default, problems
    control = doc.get("load_control")
    if not control:
        problems.append(f"load fraction {fraction} without a load control")
        return default, problems
    passes, more, results = control_verdict(control)
    problems += more
    if not passes:
        problems.append(f"load fraction {fraction}, but the load control does not pass: {json.dumps(results)}")
        return default, problems
    if control.get("decision") != "pass":
        problems.append(f"load control recomputes as passing, but the file records {control.get('decision')!r}")
    return guard.IdleThreshold(load_fraction=CONTROL_FRACTION), problems


def allowance(stem: str | None, doc: dict, cases, repeat: int) -> tuple[frozenset, list[str]]:
    """The runs ALLOWANCES lets this export miss, as (variant, utt, repeat)
    keys, and one line per allowance naming the export, to print on every
    check of it. An allowance applies only when each checked case of its
    question has exactly the repeats 1..runs; otherwise it gives no relief,
    and its line says so."""
    allowed, notes = set(), []
    for utt in brain_bench.UTTERANCES:
        entry = ALLOWANCES.get((stem, utt))
        if entry is None:
            continue
        n = entry["runs"]
        mine = [(v, u) for v, u in cases if u == utt]
        got = {v: sorted(r.get("repeat") or 0 for r in doc.get("runs") or []
                         if (r.get("variant"), r.get("utt")) == (v, utt)) for v, _ in mine}
        head = f"ALLOWANCE {stem}/{utt}: {n} accepted runs in place of {repeat}"
        if mine and n < repeat and all(ks == list(range(1, n + 1)) for ks in got.values()):
            missing = [(v, utt, k) for v, _ in mine for k in range(n + 1, repeat + 1)]
            allowed.update(missing)
            notes.append(f"{head}; allowed missing: {', '.join(f'{v}/{u} r{k}' for v, u, k in missing)}; "
                         f"{entry['decision']}; reason: {entry['reason']}")
        else:
            notes.append(f"{head}: NOT APPLIED, the export has the repeats "
                         f"{', '.join(f'{v}/{utt} {ks}' for v, ks in got.items()) or 'of no checked case'}, "
                         f"the allowance is for exactly 1..{n}; no relief ({entry['decision']})")
    return frozenset(allowed), notes


def cases_for(variants=None) -> list[tuple[str, str]]:
    """The cases a check requires: `variants` (all of brain_bench.VARIANTS
    when None) × every question, in brain_bench.CASES's order."""
    return [(v, u) for v, u in brain_bench.CASES if variants is None or v in variants]


def check_runs(doc: dict, repeat: int, threshold: guard.IdleThreshold, cases=None,
               cloud: str | None = None, browser: str | None = None, allowed=frozenset()) -> list[str]:
    """Every run's checks; `allowed`: the runs a named allowance lets be missing (allowance)."""
    cases = brain_bench.CASES if cases is None else cases
    problems = []
    seen = {}
    for r in doc.get("runs", []):
        key = (r.get("variant"), r.get("utt"), r.get("repeat"))
        if key in seen:
            problems.append(f"{r.get('name')}: repeat {key} appears twice")
        seen[key] = r
    for variant, utt in cases:
        for k in range(1, repeat + 1):
            if (variant, utt, k) not in seen and (variant, utt, k) not in allowed:
                problems.append(f"missing run {variant}/{utt} r{k}")
    for key, r in seen.items():
        name = r.get("name")
        if (key[0], key[1]) not in cases or not 1 <= (key[2] or 0) <= repeat:
            problems.append(f"{name}: not a case of the checked cases × {repeat} repeats")
            continue
        # The talker the run declares decides which talker checks guard
        # applies (guard.cloud_spec_of), so it must be the one checked for:
        # a gpu run in a cloud export, or a cloud run in a gpu one, would
        # otherwise be judged by the other path's rules.
        if guard.cloud_spec_of(r) != cloud:
            problems.append(f"{name}: declares the talker {guard.cloud_spec_of(r) or 'gpu'}, checked as "
                            f"{cloud or 'gpu'}")
        if not r.get("accepted") or r.get("rejected"):
            problems.append(f"{name}: not accepted ({r.get('rejected')})")
        for reason in brain_bench.max_load_reasons(r, doc.get("max_load")):
            problems.append(f"{name}: {reason}")
        meta = {"talker_clients_max": r.get("talker_clients_max"), "feed_lag_max": r.get("feed_lag_max")}
        for reason in threshold.run_reasons(r, meta):
            problems.append(f"{name}: {reason}")
        early, facts = brain_bench.VARIANTS[key[0]]
        data = {"utterances": [r["utterance"]] if r.get("utterance") else [], "brain_requests": r.get("brain_requests"),
                "browser": r.get("browser")}
        for reason in brain_bench.measurement_reasons(data, r.get("brain_trace") or [], early, r.get("expected")):
            problems.append(f"{name}: {reason}")
        if browser:
            for reason in brain_bench.browser_brain.browser_reasons(data, browser):
                problems.append(f"{name}: {reason}")
        elif r.get("browser") is not None:
            problems.append(f"{name}: carries a browser record, checked without --browser")
        m = brain_bench.measure(data, r.get("brain_trace") or [], r.get("expected"))
        if m != r.get("measured"):
            problems.append(f"{name}: the measurement does not match a recomputation from its records")
            continue
        problems += check_variant(name, key[0], m, r, browser is not None)
        problems += check_breakdown(name, m)
        exp = r.get("expected") or {}
        if not (exp.get("all_of") or (exp.get("of") and exp.get("at_least"))):
            problems.append(f"{name}: no expected answer recorded")
    return problems


def check_variant(name: str, variant: str, m: dict, r: dict, browser: bool = False) -> list[str]:
    early, facts = brain_bench.VARIANTS[variant]
    out = []
    if early:
        if not m["sent_early"]:
            out.append(f"{name}: an early variant without an early request")
        elif browser:
            pass  # no speech recognition: asked at the true end of speech (browser_brain.browser_reasons)
        elif m["stt_final"] is None or m["early_sent"] is None or m["early_sent"] >= m["stt_final"]:
            out.append(f"{name}: the early request did not leave before the final transcript")
    elif m["sent_early"]:
        out.append(f"{name}: a late variant with an early request")
    had = {t.get("prefetched_facts") for t in r.get("brain_trace") or []}
    if had != {facts}:
        out.append(f"{name}: the brain's prefetched facts were {sorted(had, key=str)}, the variant says {facts}")
    return out


def check_breakdown(name: str, m: dict) -> list[str]:
    b = m.get("breakdown")
    if not b or b.get("model_secs") is None:
        return [f"{name}: the answering turn has no model telemetry"]
    parts = b["model_secs"] + b["tool_secs_outside_model"] + (b.get("hook_secs") or 0) + b["other_secs"]
    if abs(parts - b["wall"]) > TOLERANCE or b["other_secs"] < -TOLERANCE:
        return [f"{name}: model + tools + hooks + other = {parts:.3f} s, wall {b['wall']:.3f} s"]
    return []


def check_order(doc: dict, repeat: int, cases=None, allowed=frozenset()) -> list[str]:
    """m1-mini: the accepted runs ran in brain_bench.plan's alternating order
    (by their start, load_before.at), without the runs a named allowance lets
    be missing (`allowed`)."""
    runs = sorted(doc.get("runs") or [], key=lambda r: (r.get("load_before") or {}).get("at") or 0)
    got = [(r.get("variant"), r.get("utt"), r.get("repeat")) for r in runs]
    want = [k for k in brain_bench.plan(repeat, brain_bench.CASES if cases is None else cases, alternate=True)
            if k not in allowed]
    if got != want:
        return [f"the runs did not alternate the variants (brain_bench.plan): ran {got[:6]}..., expected "
                f"{want[:6]}..."]
    return []


def check_route(doc: dict) -> list[str]:
    """The brain's route, required in full when it is brain_bench.AH_ACP_ROUTE."""
    route = doc.get("brain_route")
    if route is None:
        return []
    problems = []
    argv = doc.get("brain_agent_argv")
    if not isinstance(argv, list):
        problems.append("the export names its brain route but not its brain_agent_argv")
    for r in (doc.get("runs") or []) + (doc.get("rejected") or []):
        # A run recorded before runs carried their argv counts only off the
        # ah route, which must be shown run by run.
        if r.get("brain_agent_argv") is None and route != brain_bench.AH_ACP_ROUTE:
            continue
        if isinstance(argv, list) and r.get("brain_agent_argv") != argv:
            problems.append(f"{r.get('name')}: brain agent argv {r.get('brain_agent_argv')!r}, the export "
                            f"says {argv!r}")
    if route != brain_bench.AH_ACP_ROUTE:
        return problems
    if isinstance(argv, list) and "--ah-acp-server" not in argv:
        problems.append(f"brain route {route}, but the brain agent argv {argv!r} has no --ah-acp-server")
    build = doc.get("ah_build")
    if not isinstance(build, dict):
        return problems + [f"brain route {route}, but no ah_build recorded"]
    if not isinstance(build.get("version"), str) or not build["version"].strip():
        problems.append(f"brain route {route}, but no `ah --version` recorded in ah_build")
    if "commit" not in build or not (build["commit"] is None or
                                     (isinstance(build["commit"], str) and build["commit"].strip())):
        problems.append(f"brain route {route}: ah_build's commit must be recorded (null when not given)")
    return problems


def conversation_start(r: dict) -> float | None:
    """When a run's conversation started: its load snapshot before it
    (load_before.at, time.time()), which the bench takes after the pause and
    the load guard's wait, so its order is the conversations' order."""
    at = (r.get("load_before") or {}).get("at")
    return at if isinstance(at, (int, float)) else None


def check_pace(doc: dict, browser: str) -> list[str]:
    """A browser export's pacing (brain_bench.py --browser): its range
    (`pace`) and each conversation's pause (`paused_s`), which the bench
    takes before every conversation after the stamp's first, a resumed
    bench's first included (0.0 for the stamp's first).

    A provider's (the operator, Q12, 2026-11-19: "The results checker must
    enforce the 60-180 s pace between provider conversations, test first, so
    an export with no pauses fails"): the range must lie within
    brain_bench.PROVIDER_PACE, and every conversation after the first, a
    rejected attempt as much as an accepted run, must have paused within it.
    The conversations are ordered as the bench ran them (conversation_start),
    across the accepted runs and the rejected attempts, since a retry is a
    conversation the provider sees too. The first may be unpaused, or paused
    within the range.

    The local test page is exempt from the provider's range (its default is
    0-0): its accepted runs pause 0, or within the export's own range."""
    pace = doc.get("pace")
    if not (isinstance(pace, list) and len(pace) == 2 and all(isinstance(x, (int, float)) for x in pace)
            and 0 <= pace[0] <= pace[1]):
        return [f"a browser export without its pacing range (pace: {pace})"]
    if browser == "local-test":
        return [f"{r.get('name')}: pause {p} s is outside the pace {pace[0]:g}-{pace[1]:g} s"
                for r in doc.get("runs") or [] for p in [r.get("paused_s")]
                if not isinstance(p, (int, float)) or not (p == 0 or pace[0] <= p <= pace[1])]
    problems = []
    lo, hi = brain_bench.PROVIDER_PACE
    if not lo <= pace[0] <= pace[1] <= hi:
        problems.append(f"the pace {pace[0]:g}-{pace[1]:g} s is not within a provider's {lo:g}-{hi:g} s "
                        "(brain_bench.PROVIDER_PACE)")
        least, most = lo, hi
    else:
        least, most = pace
    conversations = []
    for r in (doc.get("runs") or []) + (doc.get("rejected") or []):
        if conversation_start(r) is None:
            problems.append(f"{r.get('name')}: no start (load_before.at), so its place among the "
                            "conversations is unknown")
        else:
            conversations.append(r)
    conversations.sort(key=conversation_start)
    for i, r in enumerate(conversations):
        p = r.get("paused_s")
        if not isinstance(p, (int, float)):
            problems.append(f"{r.get('name')}: no pause recorded (paused_s: {p!r})")
        elif i == 0:
            if not (p == 0 or least <= p <= most):
                problems.append(f"{r.get('name')}: paused {p:g} s before the bench's first conversation, "
                                f"neither 0 nor within {least:g}-{most:g} s")
        elif not least <= p <= most:
            problems.append(f"{r.get('name')}: paused {p:g} s before conversation {i + 1} of "
                            f"{len(conversations)}; each after the first must pause {least:g}-{most:g} s")
    return problems


def check_doc(doc: dict, repeat: int, host_mode: str = "m4", cloud: str | None = None,
              variants=None, browser: str | None = None, stem: str | None = None) -> list[str]:
    """Every check of the export's JSON; `stem`, its file name without .json,
    selects its named allowances (ALLOWANCES)."""
    problems = []
    cases = cases_for(variants)
    allowed, _ = allowance(stem, doc, cases, repeat)
    if doc.get("cloud") != cloud:
        problems.append(f"the export's talker is {doc.get('cloud') or 'gpu'}, checked as {cloud or 'gpu'} "
                        "(--cloud)")
    if doc.get("browser") != browser:
        problems.append(f"the export's browser talker is {doc.get('browser') or 'none'}, checked as "
                        f"{browser or 'none'} (--browser)")
    if browser:
        if doc.get("browser_path") != brain_bench.browser_path(browser):
            problems.append("the export's browser path record is not brain_bench.browser_path's")
        if doc.get("spoken") is None:
            problems.append("a browser export without the brain's answer spoken (spoken)")
    if browser:
        problems += check_pace(doc, browser)
    if doc.get("spoken") is not None and doc["spoken"] != brain_bench.spoken_summary(doc.get("runs", [])):
        problems.append("the spoken summary does not match a recomputation from the runs")
    recorded = [tuple(c) for c in doc["cases"]] if isinstance(doc.get("cases"), list) else brain_bench.CASES
    if recorded != cases:
        problems.append(f"the export ran the cases {recorded}, checked for {cases} (--variants)")
    if doc.get("host_mode", "m4") != host_mode:
        problems.append(f"the export is an {doc.get('host_mode')} export, checked with --host-mode {host_mode}")
    if doc.get("schema") != brain_bench.SCHEMA:
        problems.append(f"schema {doc.get('schema')!r}, expected {brain_bench.SCHEMA!r}")
    if doc.get("utterances") != brain_bench.UTTERANCES:
        problems.append("the questions are not brain_bench.UTTERANCES")
    want = {v: {"brain_early": e, "prefetch_facts": f} for v, (e, f) in brain_bench.VARIANTS.items()}
    if doc.get("variants") != want:
        problems.append("the variants are not brain_bench.VARIANTS")
    if doc.get("partials_secs") != brain_bench.PARTIALS:
        problems.append(f"partials every {doc.get('partials_secs')} s, brain_bench uses {brain_bench.PARTIALS}")
    threshold, more = check_threshold(doc, host_mode)
    problems += more
    problems += check_route(doc)
    spec = brain_bench.browser_brain.talker_spec(browser) if browser else cloud
    problems += check_runs(doc, repeat, threshold, cases, spec, browser, allowed)
    if host_mode == "m1-mini":
        problems += check_order(doc, repeat, cases, allowed)
    if doc.get("summary") != brain_bench.summary(doc.get("runs", [])):
        problems.append("the summary does not match a recomputation from the runs")
    return problems


def markdown_rows(text: str) -> list[tuple[str, ...]]:
    """Every markdown table row in `text` as a tuple of its cells, each
    stripped. The bench writes `| a | b |`; a formatter such as prettier (the
    repository's pre-commit hook, https://prettier.io/docs/en/rationale.html)
    pads each cell to its column's width when the export is committed, which
    changes the spacing but not the cells."""
    rows = []
    for line in text.splitlines():
        line = line.strip()
        if line.startswith("|") and line.endswith("|") and len(line) > 1:
            rows.append(tuple(cell.strip() for cell in line[1:-1].split("|")))
    return rows


def check_markdown(doc: dict, md: Path, readme: Path, host_mode: str = "m4") -> list[str]:
    if not md.exists():
        return [f"{md.name}: missing"]
    text = md.read_text()
    rows = markdown_rows(text)
    out = []
    if host_mode == "m1-mini":
        if guard.EVERYDAY_LABEL not in " ".join(text.split()):
            out.append(f"{md.name}: does not say these are everyday-use figures (guard.EVERYDAY_LABEL)")
        for r in doc.get("runs") or []:
            sb = brain_bench.fmt((r.get("server_before") or {}).get("loadavg", [None])[0])
            row = next((cells for cells in rows if cells and cells[0] == r.get("name")), None)
            if (row is None or not any(c.startswith(f"{r['load_before']['loadavg'][0]:.2f} / ") for c in row)
                    or not any(c.startswith(f"{sb} / ") for c in row)):
                out.append(f"{md.name}: no row for {r.get('name')} with both hosts' load")
    if "## Validity" not in text:
        out.append(f"{md.name}: no validity section")
    if doc.get("brain_route") == brain_bench.AH_ACP_ROUTE and brain_bench.route_line(doc) not in text:
        out.append(f"{md.name}: does not name the brain route ({brain_bench.AH_ACP_ROUTE})")
    for row in brain_bench.table_rows(doc) + brain_bench.spoken_rows(doc):
        if markdown_rows(row)[0] not in rows:
            out.append(f"{md.name}: summary row missing: {row}")
    if not readme.exists() or md.name not in readme.read_text():
        out.append(f"{readme.name}: does not link {md.name}")
    return out


def check(path: Path, repeat: int, readme: Path, host_mode: str = "m4", cloud: str | None = None,
          variants=None, browser: str | None = None) -> list[str]:
    try:
        doc = json.loads(path.read_text())
    except (OSError, ValueError) as e:
        return [f"{path}: {e}"]
    return check_doc(doc, repeat, host_mode, cloud, variants, browser, path.stem) + check_markdown(
        doc, path.with_suffix(".md"), readme, host_mode)


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("results", type=Path, help="the export's .json (its .md is next to it)")
    ap.add_argument("--repeat", type=int, default=3, help="repeats required per case (default %(default)s)")
    ap.add_argument("--readme", type=Path, default=HERE / "README.md")
    ap.add_argument("--host-mode", choices=guard.HOST_MODES, default="m4",
                    help="m4 (idle host, guard.IdleThreshold; the default) or m1-mini (everyday load, "
                         "guard.EverydayThreshold)")
    ap.add_argument("--cloud", choices=sorted(guard.CLOUD_TALKERS),
                    help="the export's talker is this cloud talker (brain_bench.py --cloud)")
    ap.add_argument("--browser", choices=brain_bench.browser_brain.SERVICES,
                    help="the export's talker is this web voice mode in a browser (brain_bench.py --browser)")
    ap.add_argument("--variants", help="the variants the export ran (comma-separated; default all of "
                                       "brain_bench.VARIANTS)")
    args = ap.parse_args(argv)
    if args.browser and args.cloud:
        ap.error("--browser and --cloud are exclusive")
    variants = args.variants.split(",") if args.variants else None
    for v in variants or []:
        if v not in brain_bench.VARIANTS:
            ap.error(f"unknown variant {v!r} (one of {', '.join(brain_bench.VARIANTS)})")
    problems = check(args.results, args.repeat, args.readme, args.host_mode, args.cloud, variants, args.browser)
    try:
        doc = json.loads(args.results.read_text())
    except (OSError, ValueError):
        doc = None  # check() has reported it
    allowed = frozenset()
    if isinstance(doc, dict):
        # Printed on every check of an export a named allowance names, passing or not.
        allowed, notes = allowance(args.results.stem, doc, cases_for(variants), args.repeat)
        for note in notes:
            print(note)
    for p in problems:
        print(f"FAIL {p}")
    if problems:
        print(f"{len(problems)} problem(s) in {args.results}")
        return 1
    if args.host_mode == "m1-mini":
        print(f"m1-mini mode: {guard.EVERYDAY_LABEL}")
    by = {(s["variant"], s["utt"]): s for s in doc["summary"]}
    print("first useful event, s from the true end of speech (median; answered/runs):")
    for utt in brain_bench.UTTERANCES:
        cells = [f"{v} {brain_bench.fmt(by[(v, utt)]['first_useful_median'])} "
                 f"({by[(v, utt)]['answered']}/{by[(v, utt)]['runs']})" for v in brain_bench.VARIANTS
                 if (v, utt) in by]
        print(f"  {utt}: " + ", ".join(cells))
    print(f"ok: {len(doc['runs'])} accepted runs ({len(cases_for(variants))} cases × {args.repeat}"
          f"{f', {len(allowed)} allowed missing by name' if allowed else ''}), "
          f"{len(doc.get('rejected') or [])} rejected attempts recorded, load fraction "
          f"{doc['threshold']['load_fraction']}{' (load control passed)' if doc.get('load_control') else ''}")
    if args.cloud:
        print(f"talker: the cloud talker {args.cloud} ({guard.CLOUD_TALKERS[args.cloud]})")
    if args.browser:
        kind = brain_bench.browser_brain.kind_of(args.browser)
        print(f"talker: the {args.browser} web voice mode in a browser ({kind})")
    for s in doc.get("spoken") or []:
        print(f"  spoken {s['variant']}/{s['utt']}: first audible {brain_bench.fmt(s['first_audible_median'])} s, "
              f"note audible {brain_bench.fmt(s['note_audible_median'])} s ({s['spoken']}/{s['runs']} spoken)")
    if doc.get("brain_route") == brain_bench.AH_ACP_ROUTE:
        build = doc["ah_build"]
        print(f"brain route: {brain_bench.AH_ACP_ROUTE} (ah's account selection), ah {build['version']!r}, "
              f"commit {build.get('commit') or 'not given'}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
