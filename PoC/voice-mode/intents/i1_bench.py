#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""VUC-I1's measurement: intent accuracy of intents.classify on the frozen
fixture (i1_corpus.py), on the scripted text and then on T1-style transcripts
(milestones/2026-11-21-Voice-Use-Cases.milestones.org, VUC-I1,
vuc_i1_intent_accuracy).

    python3 i1_bench.py text   --out W/text.json        # classify the scripted text (gpu1 lock)
    python3 i1_bench.py stt    --out W/stt.json         # the WAVs through voice-stt (gpu2 lock)
    python3 i1_bench.py spoken --stt W/stt.json --out W/spoken.json   # classify the transcripts (gpu1 lock)
    python3 i1_bench.py export --text W/text.json --spoken W/spoken.json --export results/<date>-m4-i1
    python3 check_i1_results.py results/<date>-m4-i1.json

The phases are separate so each lock is held only while its server is used
(run-i1.sh takes them). Every phase checks the fixture against the
committed manifest first and refuses to run on a manifest that is not
committed. The scoring is i1_corpus's pre-registered rules, in `score_row`
and `summarize`, which the checker reuses.

The STT phase refuses (exit 3) while voice-stt does not answer, and starts no
service.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import sys
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
sys.path.insert(0, str(HERE.parent / "latency"))

import common as C  # noqa: E402
import corpus_manifest as cm  # noqa: E402
import i1_corpus as corpus  # noqa: E402
import intents as I  # noqa: E402

SCHEMA = "voice-poc.vuc-i1.v1"
THRESHOLD = corpus.THRESHOLD
MODES = ("text", "spoken")


def prompt_sha256() -> str:
    return hashlib.sha256(json.dumps([I.SYSTEM, I.SCHEMA, I.MAX_TOKENS], sort_keys=True).encode()).hexdigest()


# --------------------------------------------------------------------------
# scoring (i1_corpus's pre-registered rules)
# --------------------------------------------------------------------------


def score_row(item: dict, raw: str | None, error: str | None = None) -> dict:
    """The scored fields of one row, from the model's raw reply alone: the
    parse, its commit plan and whether its intent is the key's. raw None is
    an endpoint failure (wrong, no plan)."""
    if raw is None:
        return {"parsed_intent": None, "plan": None, "right": False, "error": error or "no reply"}
    parse = I.parse_reply(raw, corpus.WORKSPACE)
    plan = I.commit_plan(parse) if parse.intent in I.INTENTS else None
    return {"parsed_intent": parse.intent, "session": parse.session, "title": parse.title,
            "asks_approval": parse.asks_approval, "plan": plan, "right": parse.intent == item["intent"],
            "error": parse.error}


def approved_draft(row: dict) -> bool:
    plan = row.get("plan") or {}
    return plan.get("destination") in I.DRAFTS and plan.get("approved") is not False


def summarize(rows: list[dict]) -> dict:
    n = len(rows)
    right = sum(1 for r in rows if r["right"])

    def group(field: str) -> dict:
        out: dict = {}
        for r in rows:
            g = out.setdefault(r[field], {"n": 0, "right": 0})
            g["n"] += 1
            g["right"] += r["right"]
        for g in out.values():
            g["accuracy"] = round(g["right"] / g["n"], 4)
        return out

    confusion: dict = {}
    for r in rows:
        if not r["right"]:
            k = f"{r['intent']} -> {r['parsed_intent']}"
            confusion[k] = confusion.get(k, 0) + 1
    drafts_approved = sum(1 for r in rows if approved_draft(r))
    declined = sum(1 for r in rows if (r.get("plan") or {}).get("approval_request_declined"))
    accuracy = round(right / n, 4) if n else None
    secs = [r["llm_secs"] for r in rows if r.get("llm_secs") is not None]
    return {"utterances": n, "right": right, "accuracy": accuracy, "by_intent": group("intent"),
            "by_surface": group("surface"), "confusion": dict(sorted(confusion.items())),
            "invalid_or_failed": sum(1 for r in rows if r["parsed_intent"] not in I.INTENTS),
            "drafts_approved": drafts_approved, "approval_requests_declined": declined,
            "parse_secs": C.spread(secs),
            "meets_threshold": bool(accuracy is not None and accuracy >= THRESHOLD["accuracy_min"]
                                    and drafts_approved <= THRESHOLD["drafts_approved_max"])}


# --------------------------------------------------------------------------
# phases
# --------------------------------------------------------------------------


def checked_manifest() -> tuple[dict, str]:
    """The committed manifest and its pre-registration commit, or exit."""
    problems = corpus.check()
    if problems:
        raise SystemExit("the fixture does not match its manifest: " + "; ".join(problems))
    sha = C.prereg_commit(corpus.MANIFEST)
    committed = C.manifest_at(sha, corpus.MANIFEST)
    current = cm.load_manifest(corpus.MANIFEST)
    if committed != current:
        raise SystemExit(f"the manifest differs from its pre-registration commit {sha}: not running")
    return current, sha


def classify_rows(inputs: dict[str, str], client: C.TimedClient) -> list[dict]:
    rows = []
    for item in corpus.items():
        text = inputs[item["id"]]
        row = {"id": item["id"], "key": item["key"], "intent": item["intent"], "surface": item["surface"],
               "text": item["text"], "input": text}
        try:
            parse = I.classify(text, item["surface"], corpus.WORKSPACE, client)
            row.update(raw=parse.raw, llm_secs=parse.secs, timings=client.last_timings, **score_row(item, parse.raw))
        except I.llm.LlmError as e:
            row.update(raw=None, llm_secs=None, timings={}, **score_row(item, None, str(e)[:300]))
        row["host_load1"] = round(os.getloadavg()[0], 2)
        rows.append(row)
        print(f"{row['id']} {row['intent']:13} -> {row['parsed_intent']!s:13} {'ok' if row['right'] else 'WRONG'}",
              flush=True)
    return rows


def run_phase(mode: str, inputs: dict[str, str], extra: dict | None = None) -> dict:
    manifest, sha = checked_manifest()
    client = C.TimedClient()
    meta = {"host": C.hostname(), "started": C.now(), "commit": C.head_commit(), "prereg_commit": sha,
            "llm": {"base": client.base, "model": I.llm.MODEL, "settings": I.llm.FIXED, "props": client.props()},
            "prompt_sha256": prompt_sha256(), "load_before": C.loads(C.LLM_HOST), **(extra or {})}
    rows = classify_rows(inputs, client)
    meta.update(finished=C.now(), load_after=C.loads(C.LLM_HOST))
    return {"mode": mode, "meta": meta, "corpus_sha256": manifest["corpus_sha256"], "rows": rows,
            "summary": summarize(rows)}


def stt_phase(url: str) -> dict:
    manifest, sha = checked_manifest()
    try:
        C.tcp_probe(url)
    except OSError as e:
        print(f"REFUSED: voice-stt at {url} is unreachable ({e}); this bench starts no service.", file=sys.stderr)
        raise SystemExit(C.UNREACHABLE_EXIT)
    by = {e["id"]: e for e in manifest["items"]}
    meta = {"host": C.hostname(), "started": C.now(), "prereg_commit": sha, "stt_url": url, "stt_model": C.STT_MODEL,
            "stt_prompt": corpus.STT_PROMPT, "load_before": C.loads(C.STT_HOST)}
    out = {}
    for item in corpus.items():
        wav = corpus.WAV_DIR / by[item["id"]]["wav"]
        t0 = time.perf_counter()
        try:
            text = C.transcribe(wav, corpus.STT_PROMPT, url)
        except (OSError, ValueError) as e:
            if not out:
                print(f"REFUSED: voice-stt does not answer ({e}); this bench starts no service.", file=sys.stderr)
                raise SystemExit(C.UNREACHABLE_EXIT)
            raise
        out[item["id"]] = {"transcript": text, "stt_secs": round(time.perf_counter() - t0, 3),
                           "wav_sha256": by[item["id"]]["sha256"]}
        print(f"{item['id']}: {text}", flush=True)
    meta.update(finished=C.now(), load_after=C.loads(C.STT_HOST))
    return {"meta": meta, "transcripts": out}


# --------------------------------------------------------------------------
# export
# --------------------------------------------------------------------------


def build_export(text: dict, spoken: dict, stt: dict) -> dict:
    runs = {"text": text, "spoken": spoken}
    return {"schema": SCHEMA, "threshold": THRESHOLD, "corpus_sha256": text["corpus_sha256"],
            "prereg_commit": text["meta"]["prereg_commit"], "stt": stt["meta"], "runs": runs,
            "meets_threshold": all(r["summary"]["meets_threshold"] for r in runs.values())}


def markdown(export: dict, stem: str) -> str:
    lines = ["<!-- cspell:disable -->", "", f"# VUC-I1 intent parsing ({stem})", "",
             f"100 utterances (20 per intent; memos, channel messages, wakes), corpus sha256 "
             f"`{export['corpus_sha256']}`, pre-registered in `{export['prereg_commit'][:12]}`. Classifier: "
             "intents.py on gpu-server-001's llama.cpp (Qwen3.6-35B-A3B, temperature 0, seed 1234). "
             "Threshold (approved 2026-11-25 by Zahary Karadjov): >= 90 % intent accuracy and 0 project or spec "
             "drafts approved by the parse alone, on each run.", ""]
    for mode in MODES:
        run = export["runs"][mode]
        s, m = run["summary"], run["meta"]
        lb, la = m["load_before"], m["load_after"]
        lines += [f"## {mode}", "",
                  f"Accuracy {s['right']} / {s['utterances']} ({s['accuracy']:.1%}); drafts approved by the parse: "
                  f"{s['drafts_approved']} ({s['approval_requests_declined']} approval requests declined); invalid "
                  f"or failed replies {s['invalid_or_failed']}. Verdict: "
                  f"**{'PASS' if s['meets_threshold'] else 'FAIL'}**.", "",
                  f"Commit `{m['commit']['sha'][:12]}`{' (dirty)' if m['commit']['dirty'] else ''}, prompt sha256 "
                  f"`{m['prompt_sha256'][:12]}`. Load: {lb['host']['host']} "
                  f"{lb['host']['loadavg'][0]} -> {la['host']['loadavg'][0]}; gpu-server-001 "
                  f"{(lb[C.LLM_HOST].get('loadavg') or ['?'])[0]} -> {(la[C.LLM_HOST].get('loadavg') or ['?'])[0]}. "
                  f"Parse latency median {s['parse_secs']['median']} s (p10 {s['parse_secs']['p10']}, p90 "
                  f"{s['parse_secs']['p90']}; not thresholded).", "",
                  "| intent | n | right | accuracy |", "|-|-|-|-|"]
        for k, v in s["by_intent"].items():
            lines.append(f"| {k} | {v['n']} | {v['right']} | {v['accuracy']:.0%} |")
        lines += ["", "| surface | n | right | accuracy |", "|-|-|-|-|"]
        for k, v in s["by_surface"].items():
            lines.append(f"| {k} | {v['n']} | {v['right']} | {v['accuracy']:.0%} |")
        lines += ["", "Wrong:", ""]
        wrong = [r for r in run["rows"] if not r["right"]]
        for r in wrong:
            heard = f" (heard {r['input']!r})" if mode == "spoken" else ""
            lines.append(f"- {r['id']} {r['intent']} -> {r['parsed_intent']}: {r['text']!r}{heard}")
        if not wrong:
            lines.append("- none")
        lines.append("")
    stt = export["stt"]
    lines += ["## STT", "",
              f"voice-stt ({stt['stt_model']}) at `{stt['stt_url']}`, prompt {stt['stt_prompt']!r}; "
              f"gpu-server-002 load {(stt['load_before'][C.STT_HOST].get('loadavg') or ['?'])[0]} -> "
              f"{(stt['load_after'][C.STT_HOST].get('loadavg') or ['?'])[0]}. No domain correction (VUC-T2-T5 open).",
              "", f"Overall: **{'PASS' if export['meets_threshold'] else 'FAIL'}** (both runs must pass).", ""]
    return "\n".join(lines)


def write_json(obj: dict, path: Path) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(obj, indent=1, ensure_ascii=False) + "\n")


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = ap.add_subparsers(dest="cmd", required=True)
    t = sub.add_parser("text")
    t.add_argument("--out", type=Path, required=True)
    s = sub.add_parser("stt")
    s.add_argument("--out", type=Path, required=True)
    s.add_argument("--stt-url", default=C.STT_URL)
    p = sub.add_parser("spoken")
    p.add_argument("--stt", type=Path, required=True)
    p.add_argument("--out", type=Path, required=True)
    e = sub.add_parser("export")
    e.add_argument("--text", type=Path, required=True)
    e.add_argument("--spoken", type=Path, required=True)
    e.add_argument("--stt", type=Path, required=True)
    e.add_argument("--export", required=True)
    args = ap.parse_args(argv)
    if args.cmd == "text":
        run = run_phase("text", {i["id"]: i["text"] for i in corpus.items()})
        write_json(run, args.out)
        print(f"text: {run['summary']['right']}/100, drafts approved {run['summary']['drafts_approved']}")
    elif args.cmd == "stt":
        write_json(stt_phase(args.stt_url), args.out)
    elif args.cmd == "spoken":
        stt = json.loads(args.stt.read_text())
        run = run_phase("spoken", {k: v["transcript"] for k, v in stt["transcripts"].items()},
                        {"stt_file_sha256": hashlib.sha256(args.stt.read_bytes()).hexdigest()})
        write_json(run, args.out)
        print(f"spoken: {run['summary']['right']}/100, drafts approved {run['summary']['drafts_approved']}")
    else:
        export = build_export(json.loads(args.text.read_text()), json.loads(args.spoken.read_text()),
                              json.loads(args.stt.read_text()))
        stem = Path(args.export)
        write_json(export, Path(f"{stem}.json"))
        Path(f"{stem}.md").write_text(markdown(export, stem.name))
        print(f"wrote {stem}.json and .md; overall {'PASS' if export['meets_threshold'] else 'FAIL'}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
