#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""VA-P2's verifier bench (p2-preregistration.md).

    p2_bench.py transcripts --from-c4 RUN_C4.json --out T.json             # large-v3, already made
    p2_bench.py turbo --prereg-commit SHA --out T.json                     # under the GPU lock
    p2_bench.py verify --transcripts T.json --mode M --p2-commit SHA       # M: rules|agent|rules-then-agent

`verify` writes one row per item and condition: the verdict, which stage
decided it (`rules` or `agent`), and for the agent its wall time and token
counts. It refuses to run unless p2-preregistration.md is committed
unchanged at the named commit, and that commit's text records the
operator's approval of the thresholds. The bench never scores anything
before then; check_p2_results.py does the scoring.

The rules and the agent prompt are the ones p2-preregistration.md fixes,
copied from voice-apps question 2 § 3.4. The agent is any OpenAI-compatible
chat endpoint (https://platform.openai.com/docs/api-reference/chat): the home
model at VA_P2_LLM_URL, one request at a time, temperature 0, a 10 s timeout.
A timeout, an error or a reply that is not the required JSON is `not`, as
Voice-Apps.md § The verifier says.
"""

from __future__ import annotations

import argparse
import json
import os
import re
import sys
import time
import urllib.error
import urllib.request
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import p1_bench as b  # noqa: E402

PREREG_REL = "PoC/voice-mode/voice-apps/p2-preregistration.md"
APPROVED_MARK = "**The thresholds below were approved"
LLM_URL = os.environ.get("VA_P2_LLM_URL", "http://gpu-server-001.home.arpa:8080")
LLM_MODEL = os.environ.get("VA_P2_LLM_MODEL", "local-default")
TURBO = "deepdml/faster-whisper-large-v3-turbo-ct2"
TIMEOUT_S = {"off": 10, "on": 30}    # p2-preregistration.md § The agent's reasoning (ZK, q10)
CONDITIONS = ("clean", "snr10", "snr5")
MAX_ERROR_STREAK = 3

REJECT = re.compile(r"пансион(а|ът)? (в|на) [а-я]")
ACCEPT = re.compile(r"(започваме|почваме|хайде да играем|да играем) .{0,20}(играта на )?пансион")
PROMPT = ("Is the speaker starting the family game Пансион now? Not talking about a boarding house, "
          "not quoting the TV. Answer only with JSON: {\"verdict\": \"real\" or \"not\", "
          "\"confidence\": 0-1, \"reason\": \"…\"}")


def normalise(text: str) -> str:
    text = re.sub(r"[^\w\s]", " ", text.lower())
    return re.sub(r"\s+", " ", text).strip()


def rules_verdict(text: str) -> str | None:
    """'not' on a reject match, 'real' on an accept match, None when no pattern matches."""
    t = normalise(text)
    if REJECT.search(t):
        return "not"
    if ACCEPT.search(t):
        return "real"
    return None


def parse_agent_reply(content: str) -> str:
    """The verdict from the model's reply; anything but the required JSON is 'not'."""
    m = re.search(r"\{.*\}", content, re.S)
    try:
        d = json.loads(m.group(0)) if m else {}
    except ValueError:
        return "not"
    return "real" if d.get("verdict") == "real" else "not"


def agent_verdict(text: str, reasoning: str) -> dict:
    req_body = {"model": LLM_MODEL, "temperature": 0, "messages": [
        {"role": "system", "content": PROMPT},
        {"role": "user", "content": f"Transcript: {text}\nTime: 18:00\nRoom: office"}]}
    if reasoning == "off":
        # llama-server passes these to the chat template; Qwen's template then skips its reasoning.
        req_body["chat_template_kwargs"] = {"enable_thinking": False}
    body = json.dumps(req_body).encode()
    t0 = time.perf_counter()
    try:
        req = urllib.request.Request(LLM_URL + "/v1/chat/completions", data=body,
                                     headers={"Content-Type": "application/json"})
        with urllib.request.urlopen(req, timeout=TIMEOUT_S[reasoning]) as r:
            d = json.loads(r.read().decode())
        usage = d.get("usage") or {}
        return {"verdict": parse_agent_reply(d["choices"][0]["message"]["content"]),
                "latency_s": round(time.perf_counter() - t0, 3),
                "prompt_tokens": usage.get("prompt_tokens"), "completion_tokens": usage.get("completion_tokens"),
                "model": d.get("model")}
    except (urllib.error.URLError, OSError, ValueError, KeyError, IndexError) as e:
        return {"verdict": "not", "latency_s": round(time.perf_counter() - t0, 3),
                "error": f"{type(e).__name__}: {str(e)[:200]}", "outage": is_outage(e)}


def is_outage(e: BaseException) -> bool:
    """True when the server isn't there to judge: refused or reset, or a 5xx while it restarts.

    A timeout is not an outage: the model was answering, too slowly, and that is a `not`
    verdict (Voice-Apps.md § The verifier)."""
    if isinstance(e, urllib.error.HTTPError):
        return e.code >= 500
    reason = getattr(e, "reason", e)
    return isinstance(reason, (ConnectionRefusedError, ConnectionResetError, ConnectionAbortedError,
                               BrokenPipeError)) or "Connection refused" in str(reason)


def wait_for_server(poll_s: int = 60) -> float:
    """Block until the model server lists its models again; return the seconds waited."""
    t0 = time.time()
    while True:
        try:
            with urllib.request.urlopen(LLM_URL + "/v1/models", timeout=10) as r:
                if r.status == 200:
                    return time.time() - t0
        except (urllib.error.URLError, OSError):
            pass
        print(f"PAUSED: {LLM_URL} is not answering; checking again in {poll_s} s", flush=True)
        time.sleep(poll_s)


def verdict(mode: str, text: str, reasoning: str = "off") -> dict:
    if mode in ("rules", "rules-then-agent"):
        v = rules_verdict(text)
        if v is not None:
            return {"verdict": v, "by": "rules"}
        if mode == "rules":
            return {"verdict": "not", "by": "rules"}
    return {**agent_verdict(text, reasoning), "by": "agent"}


def transcripts_from_c4(run: dict) -> list[dict]:
    """The C4 run's segment texts, joined per item, for the P, I, W and S sets."""
    return [{"condition": r["condition"], "id": r["id"], "set": r["set"],
             "text": " ".join(s["text"] for s in r["segments"]).strip()}
            for r in run["rows"] if r["set"] in "PIWS" and r["condition"] in CONDITIONS]


def p2_problems(sha: str) -> list[str]:
    top = b.git("rev-parse", "--show-toplevel").stdout.strip()
    shown = b.git("-C", top, "show", f"{sha}:{PREREG_REL}")
    if shown.returncode != 0:
        return [f"{PREREG_REL} is not in {sha}"]
    out = []
    if APPROVED_MARK not in shown.stdout:
        out.append(f"{PREREG_REL} at {sha} does not record the operator's approval of the thresholds")
    if b.git("-C", top, "diff", "--quiet", sha, "HEAD", "--", PREREG_REL).returncode != 0:
        out.append(f"{PREREG_REL} changed since {sha}")
    return out


def cmd_transcripts(a) -> int:
    run = json.loads(a.from_c4.read_text())
    rows = transcripts_from_c4(run)
    a.out.write_text(json.dumps({"schema": "voice-apps.va-p2.transcripts.v1", "source": "large-v3",
                                 "from": a.from_c4.name, "corpus_sha256": run["corpus_sha256"], "rows": rows},
                                ensure_ascii=False, indent=0))
    print(f"wrote {a.out} ({len(rows)} rows)")
    return 0


def cmd_turbo(a) -> int:
    import p1_hub as hub
    manifest = b.cm.load_manifest(b.MANIFEST)
    problems = hub.lock_problems("va-p2") + b.cm.wav_problems(manifest, a.wav_dir) + b.prereg_problems(a.prereg_commit)
    if problems:
        print("\n".join(problems))
        return 1
    rows = []
    for cond, e, samples in b.conditions(b.items_by_set(manifest), a.wav_dir):
        if e["set"] in "PIWS" and cond in CONDITIONS:
            r = hub.transcribe(samples, model=TURBO)
            rows.append({"condition": cond, "id": e["id"], "set": e["set"], "text": r["text"],
                         "secs": r["secs"], "error": r.get("error")})
    a.out.write_text(json.dumps({"schema": "voice-apps.va-p2.transcripts.v1", "source": "turbo", "model": TURBO,
                                 "corpus_sha256": manifest["corpus_sha256"], "rows": rows},
                                ensure_ascii=False, indent=0))
    print(f"wrote {a.out} ({len(rows)} rows)")
    return 0


def cmd_verify(a) -> int:
    problems = p2_problems(a.p2_commit)
    if problems:
        print("\n".join(problems))
        return 1
    t = json.loads(a.transcripts.read_text())
    rows, streak = [], 0
    pauses = []
    for r in t["rows"]:
        row = {**r, "source": t["source"], "mode": a.mode,
               "reasoning": None if a.mode == "rules" else a.reasoning, **verdict(a.mode, r["text"], a.reasoning)}
        # The reasoning-on arm outlasts inference-node's maintenance windows (voice-mgr,
        # 2026-11-30): on an outage it waits for the server and asks the same item again, so a
        # window is never scored. The gated arm stops instead (below).
        while a.reasoning == "on" and row.get("outage"):
            waited = wait_for_server()
            pauses.append({"id": r["id"], "condition": r["condition"], "waited_s": round(waited)})
            print(f"RESUMED after {waited:.0f} s at {r['id']} {r['condition']}", flush=True)
            row = {**r, "source": t["source"], "mode": a.mode, "reasoning": a.reasoning,
                   **verdict(a.mode, r["text"], a.reasoning)}
        row.pop("outage", None)
        # A failed call is a `not` verdict (Voice-Apps.md § The verifier), but a run of them means the
        # model server is down, not that it judged: stop without writing, so no outage is scored.
        streak = streak + 1 if row.get("error") else 0
        if streak >= MAX_ERROR_STREAK:
            print(f"STOPPED: {streak} agent calls in a row failed ({row['error']}); the server at {LLM_URL} "
                  f"looks down. Nothing was written.")
            return 2
        rows.append(row)
    arm = "" if a.mode == "rules" else f"-reasoning-{a.reasoning}"
    out = b.RESULTS / f"va-p2-{time.strftime('%Y-%m-%d')}-{t['source']}-{a.mode}{arm}.json"
    out.write_text(json.dumps({"schema": "voice-apps.va-p2.verdicts.v1", "p2_commit": a.p2_commit,
                               "llm_url": LLM_URL, "llm_model": LLM_MODEL, "pauses": pauses, "rows": rows},
                              ensure_ascii=False, indent=0))
    print(f"wrote {out} ({len(rows)} rows)")
    return 0


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    sub = ap.add_subparsers(dest="cmd", required=True)
    t = sub.add_parser("transcripts")
    t.add_argument("--from-c4", type=Path, required=True)
    t.add_argument("--out", type=Path, required=True)
    u = sub.add_parser("turbo")
    u.add_argument("--prereg-commit", required=True)
    u.add_argument("--wav-dir", type=Path, default=b.WAV_DIR)
    u.add_argument("--out", type=Path, required=True)
    v = sub.add_parser("verify")
    v.add_argument("--transcripts", type=Path, required=True)
    v.add_argument("--mode", choices=["rules", "agent", "rules-then-agent"], required=True)
    v.add_argument("--p2-commit", required=True)
    v.add_argument("--reasoning", choices=["off", "on"], default="off")
    a = ap.parse_args(argv)
    return {"transcripts": cmd_transcripts, "turbo": cmd_turbo, "verify": cmd_verify}[a.cmd](a)


if __name__ == "__main__":
    sys.exit(main())
