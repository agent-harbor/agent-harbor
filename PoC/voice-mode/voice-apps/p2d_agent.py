#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""VA-P2d's agent, arm C: the home model with reasoning off and few-shot examples,
where a request to start the game now counts as a start (p2d-preregistration.md).

    p2d_agent.py dev                                         # VA-P1's clean large-v3 corpus and F's transcripts
    p2d_agent.py test --transcripts T.json --freeze-commit SHA

Changed from p2c_bench.py's arm C, because F showed requests were missed:
- the prompt says what a start is: an announcement, or a request or polite
  question to start the game now;
- the examples add requests, a polite question and a refused request. They
  were written for this file. None is a development or test item.

Temperature 0, one request at a time, a 10 s timeout. A timeout or a bad
reply is `not` (Voice-Apps.md § The verifier). When the home model's server
is down (connection refused or a 5xx), the run waits for it and asks the same
item again, so an outage is never scored (p2_bench.wait_for_server). `test`
refuses to run unless the freeze commit is an ancestor of HEAD and holds this
file unchanged.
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
SELF_REL = "PoC/voice-mode/voice-apps/p2d_agent.py"
DEV_OLD = HERE / "results" / "va-p2-2026-11-30-transcripts-large-v3.json"
DEV_F = HERE / "results" / "va-p2f-F-transcripts-large-v3.json"

PROMPT = ("Is the speaker starting the family game Пансион now? A start is an announcement that the game "
          "begins, or a request or polite question asking for the game now (\"put it on\", \"can we play now?\"). "
          "Not a start: playing later, in the past or under a condition; a refusal or a negation; a question "
          "about the game; the word as a boarding house or a place; the TV. Answer only with JSON: "
          "{\"verdict\": \"real\" or \"not\", \"confidence\": 0-1, \"reason\": \"…\"}")

FEW_SHOT = [
    ("Хайде, всички на килимчето, почваме пансион!", "real", "An announcement: it starts now."),
    ("Пусни ни играта на пансион, моля.", "real", "A request to put the game on now."),
    ("Можеш ли да започнеш пансиона сега?", "real", "A polite question asking for the game now."),
    ("Ако си послушна, довечера ще играем на пансион.", "not", "A promise for this evening, under a condition."),
    ("Кажи ми, кога пак ще има пансион?", "not", "A question about a later time."),
    ("Не пускай пансиона, още вечеряме.", "not", "A refused request."),
    ("Искаш ли утре да поиграем на пансион?", "not", "An invitation for tomorrow."),
    ("Миналото лято спахме в един пансион в планината.", "not", "A guesthouse, not the game."),
]


def messages(text: str) -> list[dict]:
    msgs = [{"role": "system", "content": PROMPT}]
    for ex, v, why in FEW_SHOT:
        msgs.append({"role": "user", "content": f"Transcript: {ex}\nTime: 18:00\nRoom: office"})
        msgs.append({"role": "assistant", "content": json.dumps({"verdict": v, "confidence": 0.95, "reason": why},
                                                                ensure_ascii=False)})
    msgs.append({"role": "user", "content": f"Transcript: {text}\nTime: 18:00\nRoom: office"})
    return msgs


def call(text: str) -> dict:
    body = {"model": p2.LLM_MODEL, "temperature": 0, "messages": messages(text),
            "chat_template_kwargs": {"enable_thinking": False}}
    pauses = 0
    while True:
        t0 = time.perf_counter()
        try:
            req = urllib.request.Request(p2.LLM_URL + "/v1/chat/completions", data=json.dumps(body).encode(),
                                         headers={"Content-Type": "application/json"})
            with urllib.request.urlopen(req, timeout=TIMEOUT_S) as r:
                d = json.loads(r.read().decode())
            usage = d.get("usage") or {}
            return {"verdict": p2.parse_agent_reply(d["choices"][0]["message"]["content"] or ""),
                    "latency_s": round(time.perf_counter() - t0, 3),
                    "completion_tokens": usage.get("completion_tokens"), "pauses": pauses}
        except (urllib.error.URLError, OSError, ValueError, KeyError, IndexError) as e:
            if p2.is_outage(e):
                p2.wait_for_server()
                pauses += 1
                continue
            return {"verdict": "not", "latency_s": round(time.perf_counter() - t0, 3),
                    "error": f"{type(e).__name__}: {str(e)[:160]}", "pauses": pauses}


def run_rows(rows: list[dict]) -> list[dict]:
    return [{**r, **call(r["text"])} for r in rows]


def summary(rows: list[dict], start: set[str], other: set[str]) -> dict:
    return {"start_accepted": sum(r["verdict"] == "real" for r in rows if r["set"] in start),
            "start_n": sum(1 for r in rows if r["set"] in start),
            "other_accepted": sum(r["verdict"] == "real" for r in rows if r["set"] in other),
            "other_n": sum(1 for r in rows if r["set"] in other),
            "errors": sum(1 for r in rows if r.get("error")),
            "latency_s": quantiles([r["latency_s"] for r in rows]),
            "tokens_mean": round(sum(r.get("completion_tokens") or 0 for r in rows) / max(1, len(rows)), 1)}


def cmd_dev(a) -> int:
    old = [r for r in json.loads(DEV_OLD.read_text())["rows"] if r["condition"] == "clean"]
    f = json.loads(DEV_F.read_text())["rows"]
    out_old, out_f = run_rows(old), run_rows(f)
    s = {"old corpus": summary(out_old, {"P"}, {"I", "W"}), "old S": summary(out_old, set(), {"S"}),
         "F": summary(out_f, {"F-start"}, {"F-other"})}
    (b.RESULTS / "va-p2d-dev-C.json").write_text(json.dumps(
        {"schema": "voice-apps.va-p2d.dev.v1", "summary": s, "rows": out_old + out_f}, ensure_ascii=False, indent=0))
    for k, v in s.items():
        print(k, json.dumps(v))
    return 0


def cmd_test(a) -> int:
    if b.git("merge-base", "--is-ancestor", a.freeze_commit, "HEAD").returncode != 0 or \
            b.git("diff", "--quiet", a.freeze_commit, "HEAD", "--", SELF_REL).returncode != 0:
        print(f"{SELF_REL} is not frozen at {a.freeze_commit}")
        return 1
    t = json.loads(a.transcripts.read_text())
    out = run_rows(t["rows"])
    path = b.RESULTS / "va-p2d-test-C.json"
    path.write_text(json.dumps({"schema": "voice-apps.va-p2d.test.v1", "freeze_commit": a.freeze_commit,
                                "rows": out}, ensure_ascii=False, indent=0))
    print(f"wrote {path}")
    return 0


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    sub = ap.add_subparsers(dest="cmd", required=True)
    sub.add_parser("dev")
    t = sub.add_parser("test")
    t.add_argument("--transcripts", type=Path, required=True)
    t.add_argument("--freeze-commit", required=True)
    a = ap.parse_args(argv)
    return cmd_dev(a) if a.cmd == "dev" else cmd_test(a)


if __name__ == "__main__":
    sys.exit(main())
