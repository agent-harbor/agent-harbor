#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""VUC-R3's measurement: the answer-pattern parser (answers.py) on the frozen
answer corpus (r3_corpus.py), read through T1's STT, and on its scripted text
(milestones/2026-11-21-Voice-Use-Cases.milestones.org, VUC-R3,
vuc_r3_answer_pattern_accuracy).

    python3 r3_bench.py --text --export results/<date>-r3-text      # the upper bound, no STT
    python3 r3_bench.py --dry-run                                   # the corpus against its manifest
    ../latency/run.sh vuc-r3 --export results/<date>-m4-r3-spoken   # through voice-stt

The spoken run transcribes each answer's WAV with voice-stt, T1's STT (the
conductor's client stt.HttpSTT, stt_prompt_bench.STT_URL and STT_MODEL),
with the prompt Voice-Read-Back.md § Answering a Read-Back gives an answer:
the read-back text plus the original prompt. The corpus's read-backs have no
earlier utterance, so their original prompt is the read-back's marked words
(the corrections' corrected text), and the prompt is "<read-back text>
<marked words, comma separated>". It parses each transcript against its
pending read-back and scores it by r3_corpus's pre-registered rules.

The threshold (approved 2026-11-22 by Zahary Karadjov) applies to the spoken
run only: at least 90 % parsed right and a median of at most 1 round to OK.
The text run is reported beside it and does not replace it.

Like vuc_t1_bench, the spoken run checks the corpus against the committed
manifest first, refuses (exit 3, with a message) while voice-stt does not
answer, and never starts, restarts or stops a service.
"""

from __future__ import annotations

import argparse
import asyncio
import json
import math
import os
import statistics
import sys
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
sys.path.insert(0, str(HERE.parent / "latency"))

import answers as A  # noqa: E402
import corpus_manifest as cm  # noqa: E402
import r3_corpus as corpus  # noqa: E402
import vuc_t1_bench as t1  # noqa: E402

SCHEMA = "voice-poc.vuc-r3.v1"
THRESHOLD = {"parsed_right_min": 0.90, "median_rounds_max": 1, "applies_to": "spoken"}
UNREACHABLE_EXIT = t1.UNREACHABLE_EXIT
FAILED = math.inf  # a wrong commit or lost input: infinitely many rounds


# --------------------------------------------------------------------------
# scoring (r3_corpus's pre-registered rules)
# --------------------------------------------------------------------------


def parsed_right(result: A.Answer, expected: dict) -> bool:
    if result.kind != expected["kind"]:
        return False
    kind = expected["kind"]
    if kind == "replace":
        return result.target == expected["target"] and A.alnum_key(result.replacement) == A.alnum_key(expected["replacement"])
    if kind == "spell":
        return result.target == expected["target"] and result.spelled == expected["spelled"]
    if kind == "drop_item":
        return result.item == expected["item"]
    if kind == "reanchor_item":
        if result.item != expected["item"] or result.line != expected["line"]:
            return False
        return A.alnum_key(result.about or "") == A.alnum_key(expected["about"] or "")
    if kind == "scratch":
        return A.alnum_key(result.new_text or "") == A.alnum_key(expected["new_text"] or "")
    return True  # confirm, cancel, ambiguous, no_match: the kind alone


def measured_rounds(result: A.Answer, expected: dict, implied: int | None, right: bool) -> float | None:
    """Rounds to OK given the parse; None for a cancel answer (left out of the median)."""
    if expected["kind"] == "cancel":
        return None
    if right:
        return implied
    if result.kind in ("confirm", "cancel"):
        return FAILED
    if result.kind in ("ambiguous", "no_match"):
        return implied + 1
    return implied + 2


def pct(vals: list[float], q: float) -> float:
    return t1.pct(sorted(vals), q)


def summarize(rows: list[dict]) -> dict:
    n = len(rows)
    right = sum(1 for r in rows if r["right"])
    rounds = [math.inf if r["rounds"] == "failed" else r["rounds"] for r in rows if r["rounds"] is not None]
    kinds: dict = {}
    for r in rows:
        kd = kinds.setdefault(r["expected"]["kind"], {"n": 0, "right": 0})
        kd["n"] += 1
        kd["right"] += r["right"]

    def num(x):
        return "failed" if x == math.inf else round(x, 3)

    med = statistics.median(rounds) if rounds else None
    share = round(right / n, 4) if n else None
    return {"answers": n, "parsed_right": right, "share_right": share,
            "rounds": {"n": len(rounds), "median": num(med) if med is not None else None,
                       "p10": num(pct(rounds, 0.1)) if rounds else None, "p90": num(pct(rounds, 0.9)) if rounds else None,
                       "failed": sum(1 for x in rounds if x == math.inf)},
            "by_kind": kinds,
            "meets_threshold": bool(share is not None and med is not None and share >= THRESHOLD["parsed_right_min"]
                                    and med <= THRESHOLD["median_rounds_max"])}


def score_row(item: dict, transcript: str) -> dict:
    rb = corpus.READBACKS[item["readback"]]
    result = A.parse(transcript, rb, A.Config(confirm_words=corpus.CONFIRM_WORDS))
    right = parsed_right(result, item["expected"])
    rounds = measured_rounds(result, item["expected"], item["rounds"], right)
    return {"id": item["id"], "readback": item["readback"], "text": item["text"], "transcript": transcript,
            "expected": item["expected"], "parsed": result.to_dict(), "right": right,
            "rounds": "failed" if rounds == math.inf else rounds}


def answer_prompt(rb: A.ReadBack) -> str:
    """The answer's ASR prompt: the read-back text plus the original prompt (here its marked words)."""
    marked = ", ".join(c.corrected_text for c in rb.corrections)
    return f"{rb.corrected} {marked}".strip()


# --------------------------------------------------------------------------
# export
# --------------------------------------------------------------------------


def build_export(rows: list[dict], mode: str, meta: dict, manifest: dict | None) -> dict:
    return {"schema": SCHEMA, "mode": mode, "meta": meta, "threshold": THRESHOLD,
            "rounds_rule": corpus.ROUNDS, "corpus_sha256": (manifest or {}).get("corpus_sha256"),
            "rows": rows, "summary": summarize(rows)}


def markdown(export: dict, stem: str) -> str:
    s = export["summary"]
    spoken = export["mode"] == "spoken"
    verdict = ("**PASS**" if s["meets_threshold"] else "**FAIL**") if spoken else \
        "not the threshold's run (text: the upper bound with perfect transcription)"
    lines = ["<!-- cspell:disable -->", "", f"# VUC-R3 answer patterns, {export['mode']} ({stem})", "",
             f"{s['answers']} answers, corpus sha256 `{export['corpus_sha256']}`; bench: r3_bench.py.", "",
             "## Result", "",
             f"Parsed right: {s['parsed_right']} / {s['answers']} ({s['share_right']:.1%}); rounds to OK: median "
             f"{s['rounds']['median']}, p10 {s['rounds']['p10']}, p90 {s['rounds']['p90']} over {s['rounds']['n']} "
             f"answers (cancel left out), {s['rounds']['failed']} failed. Threshold (spoken run: >= 90 % and median "
             f"<= 1): {verdict}.", "", "| expected kind | answers | parsed right |", "|-|-|-|"]
    for kind, v in s["by_kind"].items():
        lines.append(f"| {kind} | {v['n']} | {v['right']} |")
    lines += ["", "## Misparsed", ""]
    for r in export["rows"]:
        if not r["right"]:
            lines.append(f"- {r['id']} ({r['readback']}): {r['transcript']!r} expected {r['expected']}, "
                         f"parsed {r['parsed']}")
    return "\n".join(lines) + "\n"


def write_export(export: dict, stem: Path) -> None:
    stem.parent.mkdir(parents=True, exist_ok=True)
    Path(f"{stem}.json").write_text(json.dumps(export, indent=1, ensure_ascii=False) + "\n")
    Path(f"{stem}.md").write_text(markdown(export, stem.name))


# --------------------------------------------------------------------------
# runs
# --------------------------------------------------------------------------


def text_rows() -> list[dict]:
    return [score_row(i, i["text"]) for i in corpus.items()]


def corpus_or_exit(wav_dir: Path, manifest_path: Path) -> dict:
    problems = corpus.check(wav_dir, manifest_path)
    if problems:
        for p in problems:
            print(f"FAIL: {p}", file=sys.stderr)
        raise SystemExit(f"the corpus does not match {manifest_path}: not running "
                         "(python3 r3_corpus.py --restore re-makes missing WAVs)")
    return cm.load_manifest(manifest_path)


async def spoken_rows(args, manifest: dict) -> list[dict]:
    t1.tcp_probe(args.stt_url)
    from stt import HttpSTT  # the conductor's client (the conductor venv)

    stt = HttpSTT(args.stt_url, args.stt_model)
    rows = []
    try:
        await t1.warm_or_raise(stt)
        by = {e["id"]: e for e in manifest["items"]}
        for item in corpus.items():
            pcm, _ = t1.pcm_of(Path(args.wav_dir) / by[item["id"]]["wav"])
            rb = corpus.READBACKS[item["readback"]]
            t0 = time.perf_counter()
            text = await stt.transcribe(pcm, prompt=answer_prompt(rb))
            row = score_row(item, text)
            row["stt_secs"] = round(time.perf_counter() - t0, 4)
            row["host_load1"] = round(os.getloadavg()[0], 2)
            rows.append(row)
    finally:
        await stt.close()
    return rows


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--text", action="store_true", help="parse the scripted text (no STT)")
    ap.add_argument("--dry-run", action="store_true", help="check the corpus against the manifest and stop")
    ap.add_argument("--export", metavar="STEM")
    ap.add_argument("--stt-url", default=t1.STT_URL)
    ap.add_argument("--stt-model", default=t1.STT_MODEL)
    ap.add_argument("--wav-dir", type=Path, default=corpus.WAV_DIR)
    ap.add_argument("--manifest", type=Path, default=corpus.MANIFEST)
    args = ap.parse_args(argv)
    meta = {"host": os.uname().nodename, "started": round(time.time(), 3),
            "argv": sys.argv[1:] if argv is None else list(argv)}
    if args.text:
        manifest = cm.load_manifest(args.manifest)
        problems = corpus.manifest_problems(manifest)
        if problems:
            raise SystemExit("the corpus does not match its manifest: " + "; ".join(problems))
        export = build_export(text_rows(), "text", meta, manifest)
    else:
        manifest = corpus_or_exit(args.wav_dir, args.manifest)
        if args.dry_run:
            print(f"dry run: corpus OK ({manifest['count']} answers, sha256 {manifest['corpus_sha256']}); "
                  "no connection was opened.")
            return 0
        if not args.export:
            ap.error("--export is required for a run")
        try:
            rows = asyncio.run(spoken_rows(args, manifest))
        except t1.SttUnreachable as e:
            print(f"REFUSED: {e}. voice-stt is down pending the operator's decision; this bench starts no "
                  "service. Run it again once voice-stt is back.", file=sys.stderr)
            return UNREACHABLE_EXIT
        meta.update(stt_url=args.stt_url, stt_model=args.stt_model, finished=round(time.time(), 3))
        export = build_export(rows, "spoken", meta, manifest)
    s = export["summary"]
    print(f"{export['mode']}: parsed right {s['parsed_right']}/{s['answers']} ({s['share_right']:.1%}), rounds to OK "
          f"median {s['rounds']['median']} (p10 {s['rounds']['p10']}, p90 {s['rounds']['p90']}), "
          f"failed {s['rounds']['failed']}")
    if args.export:
        write_export(export, Path(args.export))
        print(f"wrote {args.export}.json and .md")
    return 0


if __name__ == "__main__":
    sys.exit(main())
