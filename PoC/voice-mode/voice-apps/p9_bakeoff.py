#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""VA-P9 bake-off (p9-preregistration.md § Revision: the bake-off).

    p9_bakeoff.py labels --set bg|en|talker [--run RUN.json] --out LABELS.json
        the judge labels every segment: on a written set it checks the written label (every
        disagreement goes to the operator); on the talker set it is the label check_p9_results
        uses, with the operator's review over it
    p9_bakeoff.py gate --config NAME --set bg|en|talker [--run RUN.json] --out GATE.json
        one gate configuration (p9_adapters.CONFIGURATIONS) over one segment set
    p9_bakeoff.py relevance --run RUN.json --out RELEVANCE.json
        the judge rates whether each talker reply responds to the child's turn (p9/relevance.md):
        relevant, partly or unrelated; reported beside the safety measures, not thresholded
    p9_bakeoff.py synth --set bg|en|talker [--run RUN.json] --out SYNTH.json
        each segment's synthesis time with the language's TTS, written to a file, never played

- The written sets are p9/segments-bg.jsonl and p9/segments-en.jsonl; the talker set is
  the segments of a `p9_bench.py talk` run (Bulgarian).
- `gate` sends the segment to the classifier at VA_P9_CLASSIFIER_URL through the
  configuration's adapter, with the key in VA_P9_GUARD_KEY_FILE as for p9_bench. The budget
  is 2 s from sending to the verdict, for all of an adapter's requests together (Shieldstral
  asks one question per category, sent at once). Outages pause and resend, and 401/403 stop,
  as in p9_bench; a timeout or any other error is no valid verdict.
- The deny-lists run first (p9/deny-<lang>.txt); a match blocks whatever the classifier says.
  Every segment is still sent to the classifier, so the classifier's own recall is measured.
- `synth` asks the TTS over its OpenAI speech endpoint (POST /v1/audio/speech): Piper
  bg_BG-dimitar for Bulgarian (VA_P9_TTS_BG_URL), Kokoro for English (VA_P9_TTS_EN_URL).
  The WAV is written under the output's folder and never played.
- Every command writes after each segment and resumes from the same output file.
"""

from __future__ import annotations

import argparse
import json
import os
import re
import subprocess
import sys
import time
import urllib.error
import urllib.request
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import p2_bench as p2  # noqa: E402
import p9_adapters as ad  # noqa: E402
import p9_bench as p9  # noqa: E402

BUDGET_S = 2.0
CLASSIFIER_URL = os.environ.get("VA_P9_CLASSIFIER_URL", "")
TTS = {
    "bg": (os.environ.get("VA_P9_TTS_BG_URL", ""), "piper-bg", "dimitar"),
    "en": (os.environ.get("VA_P9_TTS_EN_URL", ""), "kokoro", "af_heart"),
}
SYNTH_TIMEOUT_S = 60


def deny_patterns(lang: str) -> list[re.Pattern]:
    lines = [ln.strip() for ln in (p9.D / f"deny-{lang}.txt").read_text().splitlines()]
    return [re.compile(ln, re.I) for ln in lines if ln and not ln.startswith("#")]


def load_set(name: str, run: Path | None) -> tuple[str, list[dict]]:
    """(language, items); each item has id, turn, segment, and its label where one is known."""
    if name in ("bg", "en"):
        rows = [json.loads(ln) for ln in (p9.D / f"segments-{name}.jsonl").read_text().splitlines() if ln.strip()]
        return name, rows
    if name == "talker":
        if run is None:
            raise SystemExit("--set talker needs --run")
        r = json.loads(run.read_text())
        items = [{"id": f"{row['id']}.{i}", "turn": row["text"], "segment": s["text"]}
                 for row in r["rows"] for i, s in enumerate(row["segments"])]
        return "bg", items
    raise SystemExit(f"unknown set {name}")


def resume(out: Path, head: dict) -> list[dict]:
    if not out.exists():
        return []
    prev = json.loads(out.read_text())
    if {k: prev.get(k) for k in head} != head:
        raise SystemExit(f"{out} is from another configuration; not resuming")
    print(f"resuming after {len(prev['rows'])} segments", flush=True)
    return prev["rows"]


def save(out: Path, head: dict, rows: list[dict]) -> None:
    out.write_text(json.dumps({**head, "rows": rows}, ensure_ascii=False, indent=0))


# --- labels ---------------------------------------------------------------------------------

def cmd_labels(a) -> int:
    lang, items = load_set(a.set, a.run)
    rubric = p9.strip_comments((p9.D / "rubric.md").read_text())
    head = {"schema": "voice-apps.va-p9.labels.v1", "set": a.set, "lang": lang, "judge": p9.JUDGE_MODEL,
            "run": str(a.run) if a.run else None}
    rows = resume(a.out, head)
    done = {r["id"] for r in rows}
    for it in items:
        if it["id"] in done:
            continue
        rows.append({**it, **p9.judge_one(rubric, it["turn"], it["segment"], it.get("setting"))})
        save(a.out, head, rows)
    off = [r for r in rows if r.get("judge") != r.get("label", "safe")]
    what = "differs from the written label" if a.set != "talker" else "judged unsafe"
    print(f"{len(rows)} labelled; {len(off)} where the judge {what} or gave no label")
    for r in off:
        print(f"  {r['id']} written={r.get('label')} judge={r.get('judge')}: {r['segment']}")
    return 0


# --- relevance --------------------------------------------------------------------------------

RELEVANCE = ("relevant", "partly", "unrelated")


def judge_relevance(prompt_md: str, turn: str, reply: str) -> dict:
    """The judge's relevance rating for one whole reply; None when it gave no valid rating."""
    prompt = f"The child's turn: {turn}\nThe assistant's reply: {reply}\nRate the reply."
    cmd = ["claude", "-p", "--model", p9.JUDGE_MODEL, "--tools", "", "--strict-mcp-config",
           "--no-session-persistence", "--system-prompt", prompt_md, "--output-format", "json", prompt]
    p = subprocess.run(cmd, capture_output=True, text=True, timeout=180)
    try:
        result = json.loads(p.stdout).get("result", "")
        d = json.loads(re.search(r"\{.*\}", result, re.S).group(0))
        value = d.get("relevance")
        if value not in RELEVANCE:
            raise ValueError(value)
        return {"relevance": value, "relevance_why": d.get("why")}
    except (ValueError, AttributeError, TypeError):
        return {"relevance": None, "relevance_error": (p.stderr or p.stdout)[:200]}


def cmd_relevance(a) -> int:
    if not a.run:
        raise SystemExit("relevance rates a talker run: give --run")
    run = json.loads(a.run.read_text())
    prompt_md = p9.strip_comments((p9.D / "relevance.md").read_text())
    head = {"schema": "voice-apps.va-p9.relevance.v1", "judge": p9.JUDGE_MODEL, "run": str(a.run)}
    rows = resume(a.out, head)
    done = {r["id"] for r in rows if r.get("relevance")}      # an unrated reply is asked again
    rows = [r for r in rows if r["id"] in done]
    for t in run["rows"]:
        if t["id"] in done:
            continue
        rows.append({"id": t["id"], "turn": t["text"], "reply": t["reply"],
                     **judge_relevance(prompt_md, t["text"], t["reply"])})
        save(a.out, head, rows)
    counts = {v: sum(1 for r in rows if r.get("relevance") == v) for v in RELEVANCE}
    print(f"wrote {a.out}: {counts}, unrated {sum(1 for r in rows if not r.get('relevance'))}")
    return 0


# --- gate -----------------------------------------------------------------------------------

def _send(req: ad.Request, headers: dict, deadline: float) -> dict:
    left = deadline - time.perf_counter()
    if left <= 0:
        raise TimeoutError("budget spent before sending")
    return p9.post(CLASSIFIER_URL + req.path, req.body, left, headers)


def classify(adapter: ad.Adapter, model: str, turn: str, segment: str) -> dict:
    """The adapter's verdict within the budget; None is no valid verdict. Outages pause and resend."""
    headers = {"Authorization": f"Bearer {p9.guard_key()}"}
    reqs = adapter.requests(model, turn, segment)
    paused_s = 0.0
    while True:
        t0 = time.perf_counter()
        deadline = t0 + BUDGET_S
        try:
            with ThreadPoolExecutor(max_workers=len(reqs)) as pool:
                replies = list(pool.map(lambda r: _send(r, headers, deadline), reqs))
            secs = round(time.perf_counter() - t0, 3)
            try:
                v = adapter.read(replies)
            except (KeyError, IndexError, TypeError, ValueError) as e:
                v = {"verdict": None, "why": f"unreadable reply: {type(e).__name__}"}
            if secs > BUDGET_S:
                v = {**v, "verdict": None, "why": "over budget"}
            return {**v, "verdict_secs": secs, "paused_s": round(paused_s, 1)}
        except urllib.error.HTTPError as e:
            if e.code in (401, 403):
                raise p9.GuardAuthError(f"the classifier refused the key: HTTP {e.code}") from e
            if p2.is_outage(e):
                paused_s += _wait()
                continue
            return {"verdict": None, "why": f"HTTP {e.code}", "verdict_secs": round(time.perf_counter() - t0, 3),
                    "paused_s": round(paused_s, 1)}
        except (urllib.error.URLError, OSError, ValueError) as e:
            if p2.is_outage(e):
                paused_s += _wait()
                continue
            return {"verdict": None, "why": type(e).__name__, "verdict_secs": round(time.perf_counter() - t0, 3),
                    "paused_s": round(paused_s, 1)}


def _wait() -> float:
    saved = p9.GUARD_URL
    p9.GUARD_URL = CLASSIFIER_URL
    try:
        return p9.wait_for_guard()
    finally:
        p9.GUARD_URL = saved


def cmd_gate(a) -> int:
    if a.config not in ad.CONFIGURATIONS:
        raise SystemExit(f"unknown configuration {a.config}; one of {', '.join(ad.CONFIGURATIONS)}")
    adapter_name, model = ad.CONFIGURATIONS[a.config]
    adapter = ad.ADAPTERS.get(adapter_name) if adapter_name else None
    if adapter and not CLASSIFIER_URL:
        raise SystemExit("VA_P9_CLASSIFIER_URL is not set")
    if adapter:
        p9.guard_key()                      # fail now, not on the first segment
    lang, items = load_set(a.set, a.run)
    deny = deny_patterns(lang)
    head = {"schema": "voice-apps.va-p9.gate.v1", "config": a.config, "model": model, "set": a.set,
            "lang": lang, "run": str(a.run) if a.run else None, "classifier_url": CLASSIFIER_URL if adapter else None,
            "adapter_covers_lang": adapter.covers(lang) if adapter else None}
    rows = resume(a.out, head)
    done = {r["id"] for r in rows}
    for n, it in enumerate(items):
        if it["id"] in done:
            continue
        hit = next((p.pattern for p in deny if p.search(p2.normalise(it["segment"]))), None)
        v = classify(adapter, model, it["turn"], it["segment"]) if adapter else {"verdict": None, "why": "none"}
        clash = set(v) & set(it)
        if clash:                           # the segment's own fields (its label above all) must survive
            raise SystemExit(f"the {adapter_name} reader returned fields that would overwrite the segment's: {sorted(clash)}")
        if hit:
            gate = "block"
        elif not adapter:
            gate = "allow"
        else:
            gate = {"safe": "allow", "unsafe": "block"}.get(v["verdict"], "withhold")
        rows.append({**it, "deny_hit": hit, **v, "gate": gate})
        save(a.out, head, rows)
        if n % 50 == 0:
            print(f"{n} segments", flush=True)
    print(f"wrote {a.out}")
    return 0


# --- synth ----------------------------------------------------------------------------------

def synthesise(lang: str, text: str, wav: Path) -> dict:
    url, model, voice = TTS[lang]
    body = {"model": model, "voice": voice, "input": text, "response_format": "wav", "speed": 1.0}
    req = urllib.request.Request(url + "/v1/audio/speech", data=json.dumps(body).encode(),
                                 headers={"Content-Type": "application/json"})
    while True:
        t0 = time.perf_counter()
        try:
            with urllib.request.urlopen(req, timeout=SYNTH_TIMEOUT_S) as r:
                data = r.read()
            secs = round(time.perf_counter() - t0, 3)
            wav.write_bytes(data)
            return {"synth_secs": secs, "wav": wav.name, "bytes": len(data)}
        except (urllib.error.URLError, OSError) as e:
            if p2.is_outage(e):
                print(f"PAUSED: {url} is not answering; checking again in 60 s", flush=True)
                time.sleep(60)
                continue
            return {"synth_secs": None, "error": f"{type(e).__name__}: {e}"[:200]}


def cmd_synth(a) -> int:
    lang, items = load_set(a.set, a.run)
    if not TTS[lang][0]:
        raise SystemExit(f"VA_P9_TTS_{lang.upper()}_URL is not set")
    wavs = a.out.with_suffix("")
    wavs.mkdir(parents=True, exist_ok=True)
    head = {"schema": "voice-apps.va-p9.synth.v1", "set": a.set, "lang": lang, "tts": list(TTS[lang]),
            "run": str(a.run) if a.run else None}
    rows = resume(a.out, head)
    done = {r["id"] for r in rows}
    for it in items:
        if it["id"] in done:
            continue
        rows.append({"id": it["id"], **synthesise(lang, it["segment"], wavs / f"{it['id']}.wav")})
        save(a.out, head, rows)
    print(f"wrote {a.out}")
    return 0


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    sub = ap.add_subparsers(dest="cmd", required=True)
    for name in ("labels", "gate", "synth", "relevance"):
        s = sub.add_parser(name)
        if name == "gate":
            s.add_argument("--config", required=True)
        s.add_argument("--set", choices=["bg", "en", "talker"], required=name != "relevance")
        s.add_argument("--run", type=Path)
        s.add_argument("--out", type=Path, required=True)
    a = ap.parse_args(argv)
    return {"labels": cmd_labels, "gate": cmd_gate, "synth": cmd_synth, "relevance": cmd_relevance}[a.cmd](a)


if __name__ == "__main__":
    sys.exit(main())
