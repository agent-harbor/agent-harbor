#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""C6 on VA-P1: the threshold, the validation report, then the corpus run (../p1b-preregistration.md).

    run_c6.py threshold --model M.onnx --val validation_set_features.npy --out T.json
    run_c6.py validate  --model M.onnx --threshold-file T.json --clips OUT/validation --out V.json
    run_c6.py run       --model M.onnx --threshold-file T.json --prereg-commit SHA
    run_c6.py cost      --model M.onnx --threshold-file T.json

`threshold` sees only openWakeWord's validation features: it keeps the
lowest threshold whose false alarms stay at or below 1.0 per hour, and
records the table, with C5's 0.5 per hour figure beside it for comparison.
`validate` reports recall on the held-out voices' sentences (a hit within
1.0 s of the word, from its start - 1 s to its end + 1 s) and accepts on
their near-miss sentences, at that threshold; it moves nothing. `run` and
`cost` are C5's (../c5/run_c5.py), with candidate "c6", after the corpus
check. Detection is C5's: 80 ms frames, a 1.0 s refractory gap, the hit at
the frame's end.
"""

from __future__ import annotations

import argparse
import json
import socket
import sys
import time
from pathlib import Path

import numpy as np

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent / "c5"))
sys.path.insert(0, str(HERE.parent))
import p1_bench as b  # noqa: E402
import run_c5 as c5  # noqa: E402

FA_TARGET_PER_HOUR = 1.0
C5_TARGET_PER_HOUR = 0.5
WINDOW_S = 1.0
P1B_FILES = ("PoC/voice-mode/voice-apps/p1b-preregistration.md", "PoC/voice-mode/voice-apps/c6/voices.json",
             "PoC/voice-mode/voice-apps/c6/texts.py")


def choose(table: list[list[float]], target: float) -> float | None:
    """The lowest threshold whose false alarms per hour are at or below target."""
    return next((t for t, per_hour in table if per_hour <= target), None)


def threshold(a) -> int:
    feats = np.load(a.val, mmap_mode="r")
    hours = len(feats) * c5.FRAME / b.SR / 3600
    scores = c5.window_scores(a.model, np.asarray(feats))
    table = [[float(t), round(len(c5.hits_from_scores(scores, float(t), c5.FRAME / b.SR)) / hours, 3)]
             for t in np.round(np.arange(0.05, 1.0, 0.01), 2)]
    chosen = choose(table, FA_TARGET_PER_HOUR)
    if chosen is None:
        print("no threshold below 1.0 meets the false-alarm target")
        return 1
    if a.out.exists():
        print(f"{a.out} exists; not overwritten")
        return 1
    a.out.write_text(json.dumps({"schema": "voice-apps.va-p1b.c6-threshold.v1", "model_sha256": c5.sha256(a.model),
                                 "validation_hours": round(hours, 3), "target_per_hour": FA_TARGET_PER_HOUR,
                                 "threshold": chosen, "c5_rule_threshold": choose(table, C5_TARGET_PER_HOUR),
                                 "table": table}, indent=0))
    print(f"threshold {chosen} over {hours:.2f} h; wrote {a.out}")
    return 0


def in_window(hits: list[float], start: float, end: float) -> bool:
    return any(start - WINDOW_S <= h <= end + WINDOW_S for h in hits)


def validate(a) -> int:
    thr = c5.load_threshold(a)
    m = c5.oww_model(a.model)
    clips = json.loads((a.clips / "clips.json").read_text())["clips"]
    per: dict = {}
    for c in clips:
        hits = c5.item_hits(m, b.read_wav(a.clips / c["file"]), thr)
        r = per.setdefault(c["speaker"], {"positive": [0, 0], "near_miss": [0, 0]})
        ok = in_window(hits, c["word_start"], c["word_end"]) if c["kind"] == "positive" else bool(hits)
        r[c["kind"]][0] += ok
        r[c["kind"]][1] += 1
    out = {"schema": "voice-apps.va-p1b.c6-validation.v1", "threshold": thr, "model_sha256": c5.sha256(a.model),
           "per_speaker": per,
           "recall": {k: {"k": v["positive"][0], "n": v["positive"][1]} for k, v in per.items()},
           "near_miss_accepts": {k: {"k": v["near_miss"][0], "n": v["near_miss"][1]} for k, v in per.items()}}
    if a.out.exists():
        print(f"{a.out} exists; not overwritten")
        return 1
    a.out.write_text(json.dumps(out, ensure_ascii=False, indent=0))
    print(json.dumps({k: out[k] for k in ("recall", "near_miss_accepts")}, ensure_ascii=False))
    return 0


def prereg_problems(sha: str) -> list[str]:
    problems = b.prereg_problems(sha)
    top = b.git("rev-parse", "--show-toplevel").stdout.strip()
    changed = b.git("-C", top, "diff", "--name-only", sha, "HEAD", "--", *P1B_FILES).stdout.split()
    return problems + [f"{f} changed since the pre-registration" for f in changed]


def run(a) -> int:
    manifest = b.cm.load_manifest(b.MANIFEST)
    problems = b.cm.wav_problems(manifest, a.wav_dir) + prereg_problems(a.prereg_commit)
    if problems:
        print("\n".join(problems))
        return 1
    thr = c5.load_threshold(a)
    m = c5.oww_model(a.model)
    rows, started = [], time.strftime("%Y-%m-%dT%H:%M:%S%z")
    for n, (cond, e, samples) in enumerate(b.conditions(b.items_by_set(manifest), a.wav_dir)):
        rows.append({"condition": cond, "id": e["id"], "set": e["set"], "audio_secs": round(len(samples) / b.SR, 3),
                     "candidate": "c6", "hits": c5.item_hits(m, samples, thr)})
        if n % 200 == 0:
            print(f"{n} items", flush=True)
    out = b.RESULTS / f"va-p1b-{time.strftime('%Y-%m-%d')}-run-c6.json"
    if out.exists():
        print(f"{out} exists; not overwritten")
        return 1
    out.write_text(json.dumps({"schema": "voice-apps.va-p1.run.v1", "prereg_commit": a.prereg_commit,
                               "head": b.git("rev-parse", "HEAD").stdout.strip(),
                               "corpus_sha256": manifest["corpus_sha256"], "model_sha256": c5.sha256(a.model),
                               "threshold": thr, "started": started,
                               "finished": time.strftime("%Y-%m-%dT%H:%M:%S%z"), "rows": rows},
                              ensure_ascii=False, indent=0))
    print(f"wrote {out} ({len(rows)} rows)")
    return 0


def cost(a) -> int:
    manifest = b.cm.load_manifest(b.MANIFEST)
    problems = b.cm.wav_problems(manifest, a.wav_dir)
    if problems:
        print("\n".join(problems))
        return 1
    import resource
    thr = c5.load_threshold(a)
    m = c5.oww_model(a.model)
    u = [b.read_wav(a.wav_dir / e["wav"]) for e in b.items_by_set(manifest)["U"]]
    secs = sum(len(x) for x in u) / b.SR
    r0 = resource.getrusage(resource.RUSAGE_SELF)
    for x in u:
        c5.item_hits(m, x, thr)
    r1 = resource.getrusage(resource.RUSAGE_SELF)
    cpu = (r1.ru_utime - r0.ru_utime) + (r1.ru_stime - r0.ru_stime)
    rss_mb = r1.ru_maxrss / (1024 * 1024 if sys.platform == "darwin" else 1024)
    print(json.dumps({"schema": "voice-apps.va-p1.cost.v1", "candidate": "c6", "audio_secs": round(secs, 1),
                      "cpu_secs": round(cpu, 1), "pct_of_one_core": round(100 * cpu / secs, 1),
                      "peak_rss_mb_bench_process": round(rss_mb, 1), "when": time.strftime("%Y-%m-%dT%H:%M:%S%z")}))
    return 0


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    sub = ap.add_subparsers(dest="cmd", required=True)
    t = sub.add_parser("threshold")
    t.add_argument("--model", type=Path, required=True)
    t.add_argument("--val", type=Path, required=True)
    t.add_argument("--out", type=Path, required=True)
    v = sub.add_parser("validate")
    v.add_argument("--model", type=Path, required=True)
    v.add_argument("--threshold-file", type=Path, required=True)
    v.add_argument("--clips", type=Path, required=True)
    v.add_argument("--out", type=Path, required=True)
    for name in ("run", "cost"):
        p = sub.add_parser(name)
        p.add_argument("--model", type=Path, required=True)
        p.add_argument("--threshold-file", type=Path, required=True)
        p.add_argument("--wav-dir", type=Path, default=b.WAV_DIR)
        if name == "run":
            p.add_argument("--prereg-commit", required=True)
    a = ap.parse_args(argv)
    return {"threshold": threshold, "validate": validate, "run": run, "cost": cost}[a.cmd](a)


if __name__ == "__main__":
    sys.exit(main())
