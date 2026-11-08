#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Check an STT prompt bench export (stt_prompt_bench.py --export): the VMP-M6
verification latency_bench_screen_context_stt_prompt.

    python3 check_stt_prompt_results.py results/2026-11-03-m4-stt-prompt.json [--readme README.md]

It fails (exit 1, one line per problem) unless:
- the schema, the criterion, the conditions and the screens (their lines and
  the prompt the conductor builds from them) are stt_prompt_bench's: the
  file cannot redefine the case matrix or the metrics;
- every utterance of stt_prompt_bench.SCREENS has one record per condition,
  with the reference, the prompt (prompt_for: none, the screen's own, or
  another screen's) and one request per round, each with its transcript,
  its latency and m4's load;
- every round records both hosts' load before and after (m4: load average,
  memory pressure; gpu-server-002: load average and GPUs);
- each record's score equals a recomputation from its round-1 transcript
  (stt_prompt_bench.score), its repeat count from its transcripts, and the
  summary (WER per condition, intervals, paired tests) a recomputation from
  the records (stt_prompt_bench.summarize);
- the latency part equals a recomputation (stt_prompt_bench.latency): it
  says "measured" only if at least MIN_LATENCY_ROUNDS rounds meet
  guard.IdleThreshold on both hosts, and the threshold is guard's (0.25 ×
  CPUs on m4), not loosened;
- the markdown next to the JSON has the validity, WER and latency sections,
  a row per round and per condition (found by the first cell, so a
  formatter's padding does not matter), each condition's row shows its
  exact WER, and the README links it.
It prints WER per condition and the paired comparison.

With --host-mode m1-mini (the operator's decision of 2026-11-04, by Zahary
Karadjov) the threshold must be guard.EverydayThreshold's: every round still
records the conductor host's load and memory pressure before and after, but
no load limit applies to it, and since Q2 (decided 2026-11-07 by Zahary
Karadjov) none to gpu-server-002's either: its load is recorded per round
and each round's markdown row shows it beside m1-mini's (its GPUs must still
be idle before a round). An export taken under the superseded 2026-11-04
rule (guard.SUPERSEDED_THRESHOLDS, gpu-server-002's limit kept) is accepted
as recorded, with a NOTE, and its rounds are re-checked against the current
rule. "Measured" needs at least MIN_LATENCY_ROUNDS rounds meeting that; the export
must say it is m1-mini's, its requests must have alternated the conditions
(stt_prompt_bench.alternation_problems, from each request's seq), and the
markdown must carry guard.EVERYDAY_LABEL. Without the option (m4, the
default) nothing changes, and an m1-mini export fails.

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
import stt_prompt_bench as bench  # noqa: E402


def check(export: dict, md: str | None, readme: str | None, name: str, host_mode: str = "m4") -> list[str]:
    problems: list[str] = []
    if export.get("schema") != bench.SCHEMA:
        problems.append(f"schema {export.get('schema')!r}, expected {bench.SCHEMA!r}")
    if export.get("criterion") != bench.CRITERION:
        problems.append("the criterion is not stt_prompt_bench.CRITERION (the metrics were changed)")
    if export.get("conditions") != list(bench.CONDITIONS):
        problems.append(f"conditions {export.get('conditions')}, expected {list(bench.CONDITIONS)}")
    threshold = guard.threshold_for(host_mode)
    if not guard.recorded_threshold(export.get("threshold"), host_mode)[0]:
        problems.append(f"threshold {export.get('threshold')} is not guard.{type(threshold).__name__}'s "
                        f"(--host-mode {host_mode})")
    if export.get("host_mode", "m4") != host_mode:
        problems.append(f"the export is an {export.get('host_mode')} export, checked with --host-mode {host_mode}")
    if host_mode == "m1-mini" and md is not None and guard.EVERYDAY_LABEL not in " ".join(md.split()):
        problems.append(f"{name}.md does not say these are everyday-use figures (guard.EVERYDAY_LABEL)")
    screens = export.get("screens") or []
    expected_screens = [{"name": s["name"], "app": s["app"], "title": s["title"], "lines": s["lines"],
                         "prompt": bench.screen_prompt(s)} for s in bench.SCREENS]
    if screens != expected_screens:
        problems.append("the screens or their prompts are not stt_prompt_bench.SCREENS through the conductor's "
                        "screen.identifiers and screen.stt_prompt")
    rounds = export.get("rounds") or []
    nrounds = (export.get("meta") or {}).get("repeat")
    if not isinstance(nrounds, int) or nrounds < 1 or [r.get("round") for r in rounds] != list(range(1, nrounds + 1)):
        problems.append(f"rounds {[r.get('round') for r in rounds]} do not match meta.repeat {nrounds}")
        nrounds = len(rounds)
    for r in rounds:
        for when in ("before", "after"):
            snap = r.get(f"load_{when}") or {}
            if not isinstance(snap.get("loadavg"), list) or not snap.get("ncpu") or "memory_pressure" not in snap:
                problems.append(f"round {r.get('round')}: m4 load {when} not recorded")
            srv = r.get(f"server_{when}") or {}
            if not isinstance(srv.get("loadavg"), list) or not srv.get("ncpu") or "gpus" not in srv:
                problems.append(f"round {r.get('round')}: gpu-server-002 load {when} not recorded "
                                f"({srv.get('error', 'missing')})")
    records = export.get("records") or []
    by = {}
    for rec in records:
        key = (rec.get("id"), rec.get("condition"))
        if key in by:
            problems.append(f"duplicate record {key}")
        by[key] = rec
    complete = True
    for u in bench.utterances():
        for c in bench.CONDITIONS:
            rec = by.get((u["id"], c))
            if rec is None:
                problems.append(f"missing record {u['id']}/{c}")
                complete = False
                continue
            where = f"{u['id']}/{c}"
            if rec.get("ref") != u["ref"] or rec.get("spoken") != u["spoken"] or rec.get("voice") != u["voice"]:
                problems.append(f"{where}: the utterance is not the bench's")
            if rec.get("prompt") != bench.prompt_for(u["screen"], c):
                problems.append(f"{where}: the prompt is not prompt_for({u['screen']}, {c!r})")
            reqs = rec.get("requests") or []
            if [q.get("round") for q in reqs] != list(range(1, nrounds + 1)):
                problems.append(f"{where}: requests for rounds {[q.get('round') for q in reqs]}, expected 1..{nrounds}")
                complete = False
                continue
            for q in reqs:
                if not isinstance(q.get("text"), str) or not isinstance(q.get("secs"), (int, float)) \
                        or not isinstance(q.get("m4_load1"), (int, float)):
                    problems.append(f"{where} round {q.get('round')}: transcript, latency or m4 load missing")
                    complete = False
            if not complete:
                continue
            first = reqs[0]["text"]
            if rec.get("transcript") != first:
                problems.append(f"{where}: transcript is not round 1's")
            if rec.get("score") != bench.score(u["ref"], first):
                problems.append(f"{where}: score does not match a recomputation from the transcript")
            if rec.get("repeats_differ") != sum(1 for q in reqs if q["text"] != first):
                problems.append(f"{where}: repeats_differ does not match the transcripts")
    if len(records) != len(bench.utterances()) * len(bench.CONDITIONS):
        problems.append(f"{len(records)} records, expected {len(bench.utterances()) * len(bench.CONDITIONS)}")
    if complete and not problems:
        if export.get("summary") != bench.summarize(records):
            problems.append("the summary does not match a recomputation from the records")
        lat = bench.latency(records, rounds, threshold)
        if export.get("latency") != lat:
            problems.append(f"the latency part does not match a recomputation (it should say {lat['status']!r}, "
                            f"accepted rounds {lat['accepted_rounds']})")
        if export.get("repeats_differ") != sum(r["repeats_differ"] for r in records):
            problems.append("repeats_differ total does not match the records")
        if host_mode == "m1-mini":
            if export.get("order") != "alternating":
                problems.append(f"order {export.get('order')!r}: m1-mini rounds must alternate the conditions")
            problems += bench.alternation_problems(records, nrounds)
    if md is None:
        problems.append(f"{name}.md is missing")
    else:
        for heading in ("## Validity", "## Word error rate", "## Latency (request → transcript): "):
            if heading not in md:
                problems.append(f"{name}.md lacks {heading!r}")
        # Rows are found by their first cell, whatever padding a formatter (prettier) added.
        rows = {}
        for line in md.splitlines():
            m = re.match(r"\|\s*([^|]*?)\s*\|(.*)", line)
            if m:
                rows.setdefault(m.group(1), []).append(m.group(2))
        for r in rounds:
            if str(r.get("round")) not in rows:
                problems.append(f"{name}.md has no row for round {r.get('round')}")
            elif host_mode == "m1-mini":
                # Q2 (decided 2026-11-07 by Zahary Karadjov): gpu-server-002's 1-minute load is
                # recorded per round, beside m1-mini's, in the round's row.
                cells = [c.strip() for c in rows[str(r.get("round"))][0].split("|")]
                for when in ("before", "after"):
                    load = (r.get(f"server_{when}") or {}).get("loadavg") or ["?"]
                    if str(load[0]) not in cells:
                        problems.append(f"{name}.md: round {r.get('round')}'s row does not show gpu-server-002's "
                                        f"load {when} ({load[0]})")
        conds = (export.get("summary") or {}).get("conditions") or {}
        for c in bench.CONDITIONS:
            if c not in rows:
                problems.append(f"{name}.md has no row for condition {c}")
            elif c in conds and not any(f"{conds[c]['wer_exact']:.3f}" in row for row in rows[c]):
                problems.append(f"{name}.md: the {c} row does not show its exact WER {conds[c]['wer_exact']:.3f}")
    if readme is not None and f"results/{name}.md" not in readme:
        problems.append(f"the README does not link results/{name}.md")
    return problems


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("export")
    ap.add_argument("--readme", default=str(HERE / "README.md"))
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
    readme = Path(args.readme).read_text() if args.readme and Path(args.readme).exists() else None
    if readme is None:
        print(f"FAIL: cannot read the README {args.readme}")
        return 1
    problems = check(export, md, readme, stem.name, args.host_mode)
    if args.host_mode == "m1-mini":
        print(f"m1-mini mode: {guard.EVERYDAY_LABEL}")
        ok, note = guard.recorded_threshold(export.get("threshold"), args.host_mode)
        if ok and note:
            print(f"NOTE {path.name}: {note}; its rounds are re-checked against the current rule. A run this "
                  "export replaced is not in it; the operator accepted that replacement (the plan's item (f), Q6, "
                  "decided 2026-11-08 by Zahary Karadjov)")
    s = export.get("summary") or {}
    for c, v in (s.get("conditions") or {}).items():
        print(f"{c:>6}: exact WER {v.get('wer_exact')} {v.get('wer_exact_ci95')}, word WER {v.get('wer_words')} "
              f"{v.get('wer_words_ci95')}, identifier recall {v.get('identifier_recall')}")
    for k, v in (s.get("paired") or {}).items():
        print(f"{k}: {v.get('wer_difference')} {v.get('ci95')}, better/worse/same "
              f"{v.get('better')}/{v.get('worse')}/{v.get('same')}, Wilcoxon p {v.get('wilcoxon_p')}")
    lat = export.get("latency") or {}
    print(f"latency: {lat.get('status')}, accepted rounds {lat.get('accepted_rounds')}")
    for p in problems:
        print(f"FAIL: {p}")
    print("PASS" if not problems else f"{len(problems)} problem(s)")
    return 0 if not problems else 1


if __name__ == "__main__":
    sys.exit(main())
