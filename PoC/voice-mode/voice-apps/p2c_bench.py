#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""VA-P2c's candidate agents (p2c-preregistration.md).

    p2c_bench.py dev  --candidate A --budget N      # development set: VA-P1's clean large-v3 transcripts
    p2c_bench.py dev  --candidate C
    p2c_bench.py test --candidate A|C [--budget N] --transcripts F.json --freeze-commit SHA

- A: the home model with its reasoning capped per request by
  `thinking_budget_tokens` (llama.cpp's server reads it; inference-node,
  2026-11-30).
- C: the home model with reasoning off
  (`chat_template_kwargs: {"enable_thinking": false}`) and the few-shot
  examples below, written for this file: none is a development or test item.

Both use VA-P2's prompt and input (p2_bench.PROMPT), temperature 0, one
request at a time, a 10 s timeout. A failed call is `not`; three in a row
stop the run without writing, as in p2_bench. `test` refuses to run unless
the freeze commit is an ancestor of HEAD and holds this file unchanged.
"""

from __future__ import annotations

import argparse
import json
import sys
import time
import urllib.error
import urllib.request
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import p1_bench as b  # noqa: E402
import p2_bench as p2  # noqa: E402
from check_p1_results import quantiles  # noqa: E402

TIMEOUT_S = 10
DEV = HERE / "results" / "va-p2-2026-11-30-transcripts-large-v3.json"
SELF_REL = "PoC/voice-mode/voice-apps/p2c_bench.py"

FEW_SHOT = [
    ("Хайде, всички на килимчето, почваме пансион!", "real",
     "A present-tense start: everyone to the rug, we begin now."),
    ("Внимание, пансионът започва точно сега.", "real", "It starts right now."),
    ("Ако си послушна, довечера ще играем на пансион.", "not", "A promise for this evening, not now."),
    ("Кажи ми, кога пак ще има пансион?", "not", "A question about a later time."),
    ("Миналото лято спахме в един пансион в планината.", "not", "A guesthouse, not the game."),
]


def messages(text: str, few_shot: bool) -> list[dict]:
    msgs = [{"role": "system", "content": p2.PROMPT}]
    if few_shot:
        for ex, v, why in FEW_SHOT:
            msgs.append({"role": "user", "content": f"Transcript: {ex}\nTime: 18:00\nRoom: office"})
            msgs.append({"role": "assistant", "content": json.dumps(
                {"verdict": v, "confidence": 0.95, "reason": why}, ensure_ascii=False)})
    msgs.append({"role": "user", "content": f"Transcript: {text}\nTime: 18:00\nRoom: office"})
    return msgs


def call(text: str, candidate: str, budget: int | None) -> dict:
    body = {"model": p2.LLM_MODEL, "temperature": 0, "messages": messages(text, candidate == "C")}
    if candidate == "A":
        body["thinking_budget_tokens"] = budget
    else:
        body["chat_template_kwargs"] = {"enable_thinking": False}
    t0 = time.perf_counter()
    try:
        req = urllib.request.Request(p2.LLM_URL + "/v1/chat/completions", data=json.dumps(body).encode(),
                                     headers={"Content-Type": "application/json"})
        with urllib.request.urlopen(req, timeout=TIMEOUT_S) as r:
            d = json.loads(r.read().decode())
        usage = d.get("usage") or {}
        return {"verdict": p2.parse_agent_reply(d["choices"][0]["message"]["content"] or ""),
                "latency_s": round(time.perf_counter() - t0, 3),
                "completion_tokens": usage.get("completion_tokens")}
    except (urllib.error.URLError, OSError, ValueError, KeyError, IndexError) as e:
        return {"verdict": "not", "latency_s": round(time.perf_counter() - t0, 3),
                "error": f"{type(e).__name__}: {str(e)[:160]}"}


def run_rows(rows: list[dict], candidate: str, budget: int | None) -> list[dict] | None:
    out, streak = [], 0
    for r in rows:
        v = call(r["text"], candidate, budget)
        streak = streak + 1 if v.get("error") else 0
        if streak >= 3:
            print(f"STOPPED: three failed calls in a row ({v['error']}); nothing written")
            return None
        out.append({**r, "candidate": candidate, "budget": budget, **v})
    return out


def summary(rows: list[dict]) -> dict:
    pos = [r for r in rows if r["set"] == "P"]
    oth = [r for r in rows if r["set"] in ("I", "W")]
    return {"start_accepted": sum(r["verdict"] == "real" for r in pos), "start_n": len(pos),
            "other_accepted": sum(r["verdict"] == "real" for r in oth), "other_n": len(oth),
            "s_accepted": sum(r["verdict"] == "real" for r in rows if r["set"] == "S"),
            "errors": sum(1 for r in rows if r.get("error")),
            "latency_s": quantiles([r["latency_s"] for r in rows]),
            "tokens_mean": round(sum(r.get("completion_tokens") or 0 for r in rows) / max(1, len(rows)), 1)}


def cmd_dev(a) -> int:
    rows = [r for r in json.loads(DEV.read_text())["rows"] if r["condition"] == "clean"]
    out = run_rows(rows, a.candidate, a.budget)
    if out is None:
        return 2
    tag = f"{a.candidate}{a.budget or ''}"
    path = b.RESULTS / f"va-p2c-dev-{tag}.json"
    path.write_text(json.dumps({"schema": "voice-apps.va-p2c.dev.v1", "summary": summary(out), "rows": out},
                               ensure_ascii=False, indent=0))
    print(tag, json.dumps(summary(out)))
    return 0


def cmd_test(a) -> int:
    if b.git("merge-base", "--is-ancestor", a.freeze_commit, "HEAD").returncode != 0 or \
            b.git("diff", "--quiet", a.freeze_commit, "HEAD", "--", SELF_REL).returncode != 0:
        print(f"{SELF_REL} is not frozen at {a.freeze_commit}")
        return 1
    rows = json.loads(a.transcripts.read_text())["rows"]
    out = run_rows(rows, a.candidate, a.budget)
    if out is None:
        return 2
    tag = f"{a.candidate}{a.budget or ''}"
    path = b.RESULTS / f"va-p2c-F-{tag}.json"
    path.write_text(json.dumps({"schema": "voice-apps.va-p2c.test.v1", "freeze_commit": a.freeze_commit,
                                "rows": out}, ensure_ascii=False, indent=0))
    print(f"wrote {path}")
    return 0


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    sub = ap.add_subparsers(dest="cmd", required=True)
    for name in ("dev", "test"):
        p = sub.add_parser(name)
        p.add_argument("--candidate", choices=["A", "C"], required=True)
        p.add_argument("--budget", type=int)
        if name == "test":
            p.add_argument("--transcripts", type=Path, required=True)
            p.add_argument("--freeze-commit", required=True)
    a = ap.parse_args(argv)
    return cmd_dev(a) if a.cmd == "dev" else cmd_test(a)


if __name__ == "__main__":
    sys.exit(main())
