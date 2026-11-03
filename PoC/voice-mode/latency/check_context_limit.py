#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Check a context-limit export (context_limit.py; VMP-M6a's verification).

    python3 check_context_limit.py results/2026-11-03-gpu-server-002-context-limit.json

Exit 0 when every check holds, 1 with the problems listed otherwise. The
checks, each recomputed from the file with context_limit's own functions:
- the criterion and the idle threshold are the code's (the file cannot
  loosen them), and the context matrix (context_limit.DEFAULT_CONTEXTS, at
  least 3 repeats each) is complete, one trial per context and repeat;
- every trial started on a free talker (0 clients), GPU 0 holding only the
  talker, gpu-server-002 within guard.IdleThreshold (re-checked from the
  recorded probes), both hosts' load recorded before and after, and each
  session saw exactly one client;
- every trial ran on one deploy, the export's, and that deploy reports
  gpu_memory (the VMP-M6a talker);
- every trial is clean: the reply answered, or it failed with CUDA OOM and
  the talker reported gpu_state_released; GPU memory was back at its level
  before the session after the client left and after the follow-up; the
  follow-up session answered with no oom_recovery or replay;
- the summary (per-context counts, the limit) equals a recomputation;
- the markdown has a results row per context and the limit line, and
  latency/README.md and talker/README.md link it.
It prints the per-context table.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

import context_limit as cl  # noqa: E402
import guard  # noqa: E402

READMES = (HERE / "README.md", HERE.parent / "talker" / "README.md")


def check(path: Path, readmes=READMES) -> list[str]:
    try:
        doc = json.loads(path.read_text())
    except (OSError, ValueError) as e:
        return [f"cannot read {path}: {e}"]
    problems = []
    if doc.get("schema") != cl.SCHEMA:
        problems.append(f"schema {doc.get('schema')!r}, expected {cl.SCHEMA!r}")
    if doc.get("criterion") != cl.CRITERION:
        problems.append("the criterion is not context_limit.CRITERION")
    threshold = guard.IdleThreshold()
    if doc.get("threshold") != threshold.as_dict():
        problems.append("the idle threshold is not guard.IdleThreshold's")
    if "stopped" in doc:
        problems.append(f"the run stopped: {doc['stopped']}")
    tolerance = cl.CRITERION["memory_tolerance_bytes"]
    repeat = doc.get("repeat") if isinstance(doc.get("repeat"), int) else 0
    if repeat < 3:
        problems.append(f"{repeat} repeats per context, need at least 3")
    trials = doc.get("trials") or []
    seen: dict[tuple, int] = {}
    for t in trials:
        key = (t.get("context"), t.get("rep"))
        seen[key] = seen.get(key, 0) + 1
    for ctx in cl.DEFAULT_CONTEXTS:
        for rep in range(1, max(repeat, 3) + 1):
            n = seen.get((ctx, rep), 0)
            if n != 1:
                problems.append(f"context {ctx} repeat {rep}: {n} trials, expected 1")
    deploy = doc.get("deploy") or {}
    if not isinstance(deploy.get("gpu_memory"), dict):
        problems.append("the deploy does not report gpu_memory (not the VMP-M6a talker)")
    for t in trials:
        name = f"context {t.get('context')} r{t.get('rep')}"
        if t.get("reasons"):
            problems.append(f"{name}: not run ({'; '.join(t['reasons'])})")
            continue
        for r in cl.trial_reasons(threshold, t.get("server_before"), t.get("health_before") or {},
                                  t.get("gpu0_apps") or {"error": "not recorded"}):
            problems.append(f"{name}: {r}")
        for k in ("load_before", "load_after"):
            if "loadavg" not in (t.get(k) or {}):
                problems.append(f"{name}: m4 {k} not recorded")
        if "loadavg" not in (t.get("server_after") or {}):
            problems.append(f"{name}: gpu-server-002 load after not recorded")
        for part in ("session", "follow_up"):
            if (t.get(part) or {}).get("clients_max") != 1:
                problems.append(f"{name}: {part} saw {(t.get(part) or {}).get('clients_max')} clients, expected 1")
        for k in ("health_before", "health_after", "health_final"):
            if (t.get(k) or {}).get("started") != deploy.get("started"):
                problems.append(f"{name}: {k} is another deploy ({(t.get(k) or {}).get('started')})")
        v = cl.verdict(t, tolerance)
        if not (v["answered"] or v["oom"]):
            problems.append(f"{name}: the reply neither answered nor ran out of memory "
                            f"({(t.get('session') or {}).get('status')}: {(t.get('session') or {}).get('error')})")
        if v["oom"] and not v["released"]:
            problems.append(f"{name}: CUDA OOM without gpu_state_released")
        if not v["memory_back"]:
            problems.append(f"{name}: GPU memory not back at its level before the session "
                            f"({v['allocated_before']} / {v['allocated_after']} / {v['allocated_final']} bytes)")
        if not v["follow_up_clean"]:
            problems.append(f"{name}: the follow-up session was not clean "
                            f"({(t.get('follow_up') or {}).get('status')}, stages {cl.stages(t.get('follow_up'))})")
    if doc.get("summary") != cl.summarize(trials, tolerance):
        problems.append("the summary does not match a recomputation")
    md = path.with_suffix(".md")
    try:
        text = md.read_text()
    except OSError:
        problems.append(f"{md.name} is missing")
        text = None
    if text is not None:
        summary = cl.summarize(trials, tolerance)
        rows = {ln.split("|")[1].strip() for ln in text.splitlines() if ln.startswith("|") and ln.count("|") >= 9}
        for c in summary["contexts"]:
            if c not in rows:
                problems.append(f"{md.name} has no results row for context {c}")
        if f"Limit: {summary['limit']} tokens" not in text:
            problems.append(f"{md.name} does not state the limit ({summary['limit']})")
    for readme in readmes:
        try:
            if md.name not in Path(readme).read_text():
                problems.append(f"{Path(readme).parent.name}/README.md does not link {md.name}")
        except OSError:
            problems.append(f"{readme} is missing")
    return problems


def main(argv=None) -> int:
    argv = sys.argv[1:] if argv is None else argv
    if len(argv) != 1:
        print(__doc__, file=sys.stderr)
        return 2
    path = Path(argv[0])
    problems = check(path)
    try:
        doc = json.loads(path.read_text())
        s = cl.summarize(doc.get("trials") or [], cl.CRITERION["memory_tolerance_bytes"])
        print("context  runs  answered  oom  clean  follow-up clean  memory back  KV tokens")
        for c, p in s["contexts"].items():
            print(f"{c:>7}  {p['runs']:>4}  {p['answered']:>8}  {p['oom']:>3}  {p['clean']:>5}  "
                  f"{p['follow_up_clean']:>15}  {p['memory_back']:>11}  {p['kv_tokens']}")
        print(f"limit {s['limit']}, first failing {s['first_failing']}, all clean {s['all_clean']}")
    except (OSError, ValueError):
        pass
    for p in problems:
        print(f"FAIL: {p}")
    print("PASS" if not problems else f"{len(problems)} problems")
    return 0 if not problems else 1


if __name__ == "__main__":
    sys.exit(main())
