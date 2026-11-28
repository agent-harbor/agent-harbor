#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""VUC-T1's baseline: each surface context's prompt as the STT prompt, on the
frozen corpus of vuc_t1_corpus.py (milestones/2026-11-21-Voice-Use-Cases.milestones.org,
VUC-T1, vuc_t1_baseline_reproduces_f8; Voice-Transcription.md § Measurements).

    ./run.sh vuc-t1 --dry-run
    ./run.sh vuc-t1 --repeat 3 --export results/<date>-m4-vuc-t1

The same bench as stt_prompt_bench.py (its scoring, statistics, load
recording and request order are imported, not copied), over three contexts
of 40 utterances each, each under three conditions:

  none   no prompt
  own    the context's own prompt: the call's brief, the review page's
         on-screen text, the dictation's project vocabulary (each through
         the conductor's screen.identifiers → first 40 → screen.stt_prompt)
  other  another context's prompt (the next context in CONTEXTS, group
         OTHER_SHIFT on): a prompt of the same kind with the wrong
         identifiers, so a gain of `own` can be told from "any prompt"

Pre-registered (approved 2026-11-22 by Zahary Karadjov): 40 utterances per
context × 3 contexts, and the review page's `own` condition reproduces the
prototypes' F8 (exact-identifier WER 0.49, identifier recall 0.27) within
±0.05 each (F8 below). The metrics are stt_prompt_bench.CRITERION's; WER
and recall use each utterance's round-1 transcript.

Before any request the corpus on disk is checked against its committed
manifest (corpora/vuc-t1-manifest.json): a changed text or WAV refuses the
run. `--dry-run` does only that, and prints the plan; it opens no
connection. A real run first checks that voice-stt answers (a TCP connect,
then the conductor client's warm-up request) and refuses, with a message
and exit status 3, while it does not: this bench starts, restarts or stops
no service, ever. voice-stt on gpu-server-002 is down pending the
operator's decision (2026-11-22).

Load is recorded per round on both hosts as in stt_prompt_bench (WER counts
at any load; latency only from rounds meeting the host mode's threshold).
Latency is given as the median with p10 and p90 (the plan's measurement
rules).

check_vuc_t1_results.py checks an export against all of this.
"""

from __future__ import annotations

import argparse
import asyncio
import json
import os
import random
import socket
import statistics
import sys
import time
import wave
from pathlib import Path
from urllib.parse import urlparse

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

import corpus_manifest as cm  # noqa: E402
import guard  # noqa: E402
import stt_prompt_bench as proto  # noqa: E402
import vuc_t1_corpus as corpus  # noqa: E402

SCHEMA = "voice-poc.latency.vuc-t1.v1"
STT_URL = proto.STT_URL
STT_MODEL = proto.STT_MODEL
SERVER_HOST = proto.SERVER_HOST
CONDITIONS = ("none", "own", "other")
OTHER_SHIFT = proto.OTHER_SHIFT
MIN_LATENCY_ROUNDS = proto.MIN_LATENCY_ROUNDS
UNREACHABLE_EXIT = 3
# The pre-registered threshold (approved 2026-11-22 by Zahary Karadjov).
F8 = {"context": "review-page", "condition": "own", "wer_exact": 0.49, "identifier_recall": 0.27, "tolerance": 0.05}
CRITERION = {
    **proto.CRITERION,
    "primary": "exact WER and identifier recall per context and condition; the review page's own prompt against F8",
    "conditions": "none: no prompt; own: the context's prompt; other: the next context's prompt, group "
                  f"+{OTHER_SHIFT} (contexts in the order {', '.join(corpus.CONTEXTS)})",
    "corpus": f"vuc_t1_corpus, {corpus.PER_CONTEXT} utterances per context, checked against its manifest",
    "threshold": "review-page/own: |exact WER - 0.49| <= 0.05 and |identifier recall - 0.27| <= 0.05",
    "latency": f"request → transcript, rounds meeting the host mode's threshold only, at least {MIN_LATENCY_ROUNDS}; "
               "median with p10 and p90 per context and condition",
}


class SttUnreachable(RuntimeError):
    """voice-stt does not answer; the bench refuses to run (it starts nothing)."""


# --------------------------------------------------------------------------
# the case matrix
# --------------------------------------------------------------------------


def utterances(context: str | None = None) -> list[dict]:
    """The corpus's utterances (vuc_t1_corpus.items), all or one context's."""
    return [i for i in corpus.items() if context is None or i["context"] == context]


def prompt_for(context: str, group: int, condition: str) -> str | None:
    if condition == "none":
        return None
    if condition == "own":
        return corpus.material_prompt(corpus.groups(context)[group]["material"])
    if condition == "other":
        nxt = corpus.CONTEXTS[(corpus.CONTEXTS.index(context) + 1) % len(corpus.CONTEXTS)]
        gs = corpus.groups(nxt)
        return corpus.material_prompt(gs[(group + OTHER_SHIFT) % len(gs)]["material"])
    raise ValueError(condition)


# --------------------------------------------------------------------------
# results
# --------------------------------------------------------------------------


def summarize(records: list[dict], draws: int | None = None) -> dict:
    """stt_prompt_bench.summarize per context, and the F8 verdict."""
    out = {c: proto.summarize(records, utterances(c), CONDITIONS, draws) for c in corpus.CONTEXTS}
    return {"contexts": out, "f8": f8_verdict(out)}


def f8_verdict(by_context: dict) -> dict:
    v = by_context[F8["context"]]["conditions"][F8["condition"]]
    wer, rec = v["wer_exact"], v["identifier_recall"]
    wer_ok = abs(wer - F8["wer_exact"]) <= F8["tolerance"] + 1e-9
    rec_ok = rec is not None and abs(rec - F8["identifier_recall"]) <= F8["tolerance"] + 1e-9
    return {"wer_exact": wer, "identifier_recall": rec, "target": {k: F8[k] for k in ("wer_exact", "identifier_recall")},
            "tolerance": F8["tolerance"], "wer_ok": wer_ok, "recall_ok": rec_ok, "passes": wer_ok and rec_ok}


def pct(sorted_vals: list[float], q: float) -> float:
    """The q-quantile by linear interpolation (statistics.quantiles' 'inclusive' method)."""
    if len(sorted_vals) == 1:
        return sorted_vals[0]
    pos = q * (len(sorted_vals) - 1)
    lo = int(pos)
    hi = min(lo + 1, len(sorted_vals) - 1)
    return sorted_vals[lo] + (sorted_vals[hi] - sorted_vals[lo]) * (pos - lo)


def latency(records: list[dict], rounds: list[dict], threshold: guard.IdleThreshold) -> dict:
    """Request → transcript per context and condition, median with p10 and
    p90, from the rounds meeting the threshold (status "measured", at least
    MIN_LATENCY_ROUNDS) or else from every round as diagnostics ("blocked")."""
    ok = [r["round"] for r in rounds if not proto.round_reasons(r, threshold)]
    status = "measured" if len(ok) >= MIN_LATENCY_ROUNDS else "blocked"
    use = set(ok) if status == "measured" else {r["round"] for r in rounds}
    out: dict = {"status": status, "accepted_rounds": ok, "rounds_used": sorted(use),
                 "min_rounds": MIN_LATENCY_ROUNDS, "contexts": {}}
    for ctx in corpus.CONTEXTS:
        out["contexts"][ctx] = {}
        for c in CONDITIONS:
            vals = sorted(q["secs"] for r in records if r["context"] == ctx and r["condition"] == c
                          for q in r["requests"] if q["round"] in use)
            if vals:
                out["contexts"][ctx][c] = {"n": len(vals), "median": round(statistics.median(vals), 4),
                                           "p10": round(pct(vals, 0.1), 4), "p90": round(pct(vals, 0.9), 4)}
    return out


def finish_records(records: list[dict]) -> list[dict]:
    """Each record's round-1 transcript, its score and how many repeats differ."""
    for rec in records:
        first = next(r for r in rec["requests"] if r["round"] == 1)
        rec["transcript"] = first["text"]
        rec["score"] = proto.score(rec["ref"], rec["transcript"])
        rec["repeats_differ"] = sum(1 for r in rec["requests"] if r["text"] != first["text"])
    return records


def new_records() -> dict:
    return {(u["id"], c): {"id": u["id"], "context": u["context"], "group": u["group"], "condition": c,
                           "prompt": prompt_for(u["context"], u["group"], c), "ref": u["ref"], "spoken": u["spoken"],
                           "voice": u["voice"], "expected_identifiers": u["expected_identifiers"], "requests": []}
            for u in utterances() for c in CONDITIONS}


def build_export(records: list[dict], rounds: list[dict], meta: dict, manifest: dict,
                 threshold: guard.IdleThreshold | None = None, draws: int | None = None) -> dict:
    threshold = threshold or guard.IdleThreshold()
    everyday = isinstance(threshold, guard.EverydayThreshold)
    return {"schema": SCHEMA, "meta": meta, "criterion": dict(CRITERION), "threshold": threshold.as_dict(),
            "f8_threshold": dict(F8), "host_mode": "m1-mini" if everyday else "m4",
            "order": "alternating" if everyday else "shuffled",
            "corpus": {"manifest": str(corpus.MANIFEST.relative_to(HERE)), "corpus_sha256": manifest["corpus_sha256"],
                       "count": manifest["count"]},
            "contexts": corpus.context_table(), "conditions": list(CONDITIONS), "rounds": rounds,
            "records": records, "summary": summarize(records, draws), "latency": latency(records, rounds, threshold),
            "repeats_differ": sum(r["repeats_differ"] for r in records)}


def markdown(export: dict, stem: str) -> str:
    s, lat, m = export["summary"], export["latency"], export["meta"]
    f8 = s["f8"]
    thr = guard.threshold_from_dict(export["threshold"])
    lines = ["<!-- cspell:disable -->", "", f"# VUC-T1 baseline: the surface prompts ({stem})", "",
             f"voice-stt `{m['stt_url']}` ({m['stt_model']}), {export['corpus']['count']} utterances (macOS say, "
             f"Samantha and Daniel) in {len(export['contexts'])} contexts, {len(export['rounds'])} rounds; corpus "
             f"sha256 `{export['corpus']['corpus_sha256']}`; bench: vuc_t1_bench.py; check: check_vuc_t1_results.py.",
             "", *([f"**{guard.EVERYDAY_LABEL}**", ""] if export.get("host_mode") == "m1-mini" else []),
             "## Threshold", "",
             f"Review page, own prompt: exact WER {f8['wer_exact']:.3f} (target {F8['wer_exact']} ± {F8['tolerance']}), "
             f"identifier recall {f8['identifier_recall']:.3f} (target {F8['identifier_recall']} ± {F8['tolerance']}): "
             f"**{'PASS' if f8['passes'] else 'FAIL'}**.", "",
             "## Validity", "",
             "WER comes from the server's transcripts, which the conductor host's load cannot change; latency counts "
             f"only from rounds that meet the {export.get('host_mode', 'm4')} threshold, at least {MIN_LATENCY_ROUNDS}.",
             "", "| round | load before | load after | memory | gpu-server-002 load before | after | latency counts |",
             "|-|-|-|-|-|-|-|"]
    for r in export["rounds"]:
        why = proto.round_reasons(r, thr)
        lines.append(f"| {r['round']} | {r['load_before']['loadavg'][0]:.2f} | {r['load_after']['loadavg'][0]:.2f} | "
                     f"{r['load_before'].get('memory_pressure')}/{r['load_after'].get('memory_pressure')} | "
                     f"{r['server_before'].get('loadavg', ['?'])[0]} | {r['server_after'].get('loadavg', ['?'])[0]} | "
                     f"{'yes' if not why else 'no: ' + '; '.join(why)} |")
    lines += ["", f"Transcripts that differed between rounds: {export['repeats_differ']}.", "",
              "## Word error rate", "",
              "| context / condition | exact WER (95 % CI) | word WER (95 % CI) | identifier recall | utterances exact |",
              "|-|-|-|-|-|"]
    for ctx, cs in s["contexts"].items():
        for c, v in cs["conditions"].items():
            rec = "n/a" if v["identifier_recall"] is None else f"{v['identifier_recall']:.3f}"
            lines.append(f"| {ctx}/{c} | {v['wer_exact']:.3f} ({v['wer_exact_ci95'][0]:.3f}-{v['wer_exact_ci95'][1]:.3f}) | "
                         f"{v['wer_words']:.3f} ({v['wer_words_ci95'][0]:.3f}-{v['wer_words_ci95'][1]:.3f}) | "
                         f"{rec} ({v['identifiers']}) | {v['perfect_utterances']}/{cs['utterances']} |")
    lines += ["", "| paired against none | WER difference (95 % CI) | better / worse / same | Wilcoxon p |", "|-|-|-|-|"]
    for ctx, cs in s["contexts"].items():
        for k, v in cs["paired"].items():
            lines.append(f"| {ctx}: {k} | {v['wer_difference']:+.3f} ({v['ci95'][0]:+.3f} to {v['ci95'][1]:+.3f}) | "
                         f"{v['better']} / {v['worse']} / {v['same']} | {v['wilcoxon_p']:.4g} |")
    lines += ["", f"## Latency (request → transcript): {lat['status'].upper()}", ""]
    if lat["status"] == "blocked":
        lines += [f"Only {len(lat['accepted_rounds'])} of {len(export['rounds'])} rounds met the threshold; the numbers "
                  "below are from every round, diagnostics only.", ""]
    lines += ["| context / condition | requests | median s | p10 s | p90 s |", "|-|-|-|-|-|"]
    for ctx, cs in lat["contexts"].items():
        for c, v in cs.items():
            lines.append(f"| {ctx}/{c} | {v['n']} | {v['median']:.3f} | {v['p10']:.3f} | {v['p90']:.3f} |")
    return "\n".join(lines) + "\n"


def write_export(export: dict, stem: Path) -> None:
    stem.parent.mkdir(parents=True, exist_ok=True)
    Path(f"{stem}.json").write_text(json.dumps(export, indent=1, ensure_ascii=False) + "\n")
    Path(f"{stem}.md").write_text(markdown(export, stem.name))


# --------------------------------------------------------------------------
# the run
# --------------------------------------------------------------------------


def corpus_or_exit(wav_dir: Path, manifest_path: Path) -> dict:
    """The manifest, after the corpus on disk and in code matched it; else exit 2."""
    problems = corpus.check(wav_dir, manifest_path)
    if problems:
        for p in problems:
            print(f"FAIL: {p}", file=sys.stderr)
        raise SystemExit(f"the corpus does not match {manifest_path}: not running "
                         "(python3 vuc_t1_corpus.py --restore re-makes missing WAVs)")
    return cm.load_manifest(manifest_path)


def tcp_probe(url: str, timeout: float = 5.0) -> None:
    """Raise SttUnreachable unless url's host:port accepts a TCP connection."""
    u = urlparse(url)
    port = u.port or (443 if u.scheme == "https" else 80)
    try:
        with socket.create_connection((u.hostname, port), timeout=timeout):
            pass
    except OSError as e:
        raise SttUnreachable(f"voice-stt at {url} is unreachable ({type(e).__name__}: {e})") from e


async def warm_or_raise(stt) -> None:
    """The conductor client's warm-up request; any failure means voice-stt is not serving."""
    try:
        await stt.warm()
    except Exception as e:  # noqa: BLE001 - aiohttp, HTTP status and decode errors all mean "not serving"
        raise SttUnreachable(f"voice-stt at {stt.url} does not answer a transcription "
                             f"({type(e).__name__}: {str(e)[:200]})") from e


def pcm_of(path: Path) -> tuple[bytes, float]:
    with wave.open(str(path)) as w:
        if w.getframerate() != 16000 or w.getsampwidth() != 2 or w.getnchannels() != 1:
            raise ValueError(f"{path}: not 16 kHz mono PCM16")
        return w.readframes(w.getnframes()), w.getnframes() / w.getframerate()


async def run(args, manifest: dict, threshold: guard.IdleThreshold) -> dict:
    tcp_probe(args.stt_url)  # before anything else: an unreachable voice-stt refuses the run
    from stt import HttpSTT  # the conductor's client (numpy, aiohttp: the conductor venv)

    stt = HttpSTT(args.stt_url, args.stt_model)
    wav_dir = Path(args.wav_dir)
    audio = {e["id"]: pcm_of(wav_dir / e["wav"]) for e in manifest["items"]}
    records = new_records()
    for rec in records.values():
        rec["audio_secs"] = round(audio[rec["id"]][1], 3)
    utts = utterances()
    rounds = []
    rng = random.Random(proto.SEED)
    alternate = isinstance(threshold, guard.EverydayThreshold)
    try:
        await warm_or_raise(stt)
        for rnd in range(1, args.repeat + 1):
            await asyncio.sleep(proto.GPU_SETTLE)
            info = {"round": rnd, "load_before": guard.host_load(), "server_before": guard.server_load(SERVER_HOST),
                    "started": round(time.time(), 3)}
            stop = threshold.stop_reasons(info["load_before"])
            if stop:
                raise SystemExit(f"stopped before round {rnd}: {'; '.join(stop)}")
            print(f"round {rnd}: load {info['load_before']['loadavg'][0]:.2f}", flush=True)
            if alternate:
                plan = proto.alternating_plan(utts, rng, CONDITIONS)
            else:
                plan = [(u["id"], c) for u in utts for c in CONDITIONS]
                rng.shuffle(plan)
            for seq, (uid, c) in enumerate(plan):
                rec = records[(uid, c)]
                load1 = os.getloadavg()[0]
                t0 = time.perf_counter()
                text = await (stt.transcribe(audio[uid][0], prompt=rec["prompt"]) if rec["prompt"]
                              else stt.transcribe(audio[uid][0]))
                req = {"round": rnd, "secs": round(time.perf_counter() - t0, 4), "text": text,
                       "m4_load1": round(load1, 2)}
                if alternate:
                    req["seq"] = seq
                rec["requests"].append(req)
            info.update(load_after=guard.host_load(), server_after=guard.server_load(SERVER_HOST),
                        finished=round(time.time(), 3))
            rounds.append(info)
    finally:
        await stt.close()
    return {"records": finish_records(list(records.values())), "rounds": rounds}


def dry_run_report(manifest: dict, repeat: int) -> str:
    n = manifest["count"]
    per = {c: sum(1 for e in manifest["items"] if e["context"] == c) for c in corpus.CONTEXTS}
    return (f"dry run: corpus OK ({n} utterances: " + ", ".join(f"{c} {k}" for c, k in per.items())
            + f"; sha256 {manifest['corpus_sha256']}); a run makes {n * len(CONDITIONS) * repeat} requests "
            f"({len(CONDITIONS)} conditions × {repeat} rounds). No connection was opened.")


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--repeat", type=int, default=3)
    ap.add_argument("--stt-url", default=STT_URL)
    ap.add_argument("--stt-model", default=STT_MODEL)
    ap.add_argument("--wav-dir", type=Path, default=corpus.WAV_DIR)
    ap.add_argument("--manifest", type=Path, default=corpus.MANIFEST)
    ap.add_argument("--export", metavar="STEM", help="write STEM.json and STEM.md (required unless --dry-run)")
    ap.add_argument("--dry-run", action="store_true", help="check the corpus against the manifest and stop")
    ap.add_argument("--host-mode", choices=guard.HOST_MODES, default="m4")
    args = ap.parse_args(argv)
    if args.repeat < 1:
        ap.error("--repeat must be at least 1")
    manifest = corpus_or_exit(args.wav_dir, args.manifest)
    if args.dry_run:
        print(dry_run_report(manifest, args.repeat))
        return 0
    if not args.export:
        ap.error("--export is required for a run")
    threshold = guard.threshold_for(args.host_mode)
    try:
        with guard.BenchLock(proto.BENCH_LOCK, sys.argv):
            started = time.time()
            res = asyncio.run(run(args, manifest, threshold))
            meta = {"host": os.uname().nodename, "started": round(started, 3), "finished": round(time.time(), 3),
                    "stt_url": args.stt_url, "stt_model": args.stt_model, "repeat": args.repeat,
                    "argv": sys.argv[1:] if argv is None else list(argv)}
            export = build_export(res["records"], res["rounds"], meta, manifest, threshold)
            write_export(export, Path(args.export))
    except SttUnreachable as e:
        print(f"REFUSED: {e}. voice-stt is down pending the operator's decision; this bench starts no "
              "service. Run it again once voice-stt is back.", file=sys.stderr)
        return UNREACHABLE_EXIT
    f8 = export["summary"]["f8"]
    print(f"review-page/own: exact WER {f8['wer_exact']}, recall {f8['identifier_recall']}: "
          f"{'PASS' if f8['passes'] else 'FAIL'}; wrote {args.export}.json and .md")
    return 0


if __name__ == "__main__":
    sys.exit(main())
