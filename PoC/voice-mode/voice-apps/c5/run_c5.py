#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""C5 on VA-P1: the operating threshold, then the corpus run (../c5-training.md).

    run_c5.py threshold --model M.onnx --val validation_set_features.npy --out T.json
    run_c5.py run --model M.onnx --threshold-file T.json --prereg-commit SHA --recipe-commit SHA
    run_c5.py cost --model M.onnx --threshold-file T.json

`threshold` sees only openWakeWord's validation features, never a corpus
item. It scores every 16-frame window (80 ms per frame), turns scores at or
above a candidate threshold into hits with a 1.0 s refractory gap, and keeps
the lowest threshold whose false alarms stay at or below 0.5 per hour.

`run` streams each corpus condition (p1_bench.conditions) through
openWakeWord's Model in 1,280-sample (80 ms) frames, resetting it between
items. A hit is a frame whose score reaches the fixed threshold, a second hit
within 1.0 s is dropped, and the hit time is that frame's end. It writes
p1_bench's row format with candidate "c5", which check_p1_results.py
scores like C1–C4. It refuses to run if the pre-registered files changed or
the corpus differs from the frozen manifest (p1_bench.prereg_problems).

`cost` streams all of U as in preregistration.md § Method notes and reports
CPU seconds per audio second and peak memory, in p1_bench's cost format.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import resource
import socket
import sys
import time
from pathlib import Path

import numpy as np

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))
import p1_bench as b  # noqa: E402

FRAME = 1280            # samples per openWakeWord frame (80 ms at 16 kHz)
WINDOW = 16             # frames per model input
REFRACTORY_S = 1.0
FA_TARGET_PER_HOUR = 0.5


def sha256(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def hits_from_scores(scores: np.ndarray, threshold: float, frame_s: float) -> list[float]:
    """Frame-end times of scores >= threshold, with a refractory gap between hits."""
    out: list[float] = []
    for i in np.flatnonzero(scores >= threshold):
        t = (i + 1) * frame_s
        if not out or t - out[-1] >= REFRACTORY_S:
            out.append(round(float(t), 3))
    return out


def window_scores(model: Path, feats: np.ndarray) -> np.ndarray:
    import onnxruntime as ort
    s = ort.InferenceSession(str(model), providers=["CPUExecutionProvider"])
    name = s.get_inputs()[0].name
    n = len(feats) - WINDOW + 1
    out = np.empty(n, dtype=np.float32)
    for i in range(n):
        out[i] = s.run(None, {name: feats[i:i + WINDOW][None].astype(np.float32)})[0][0, 0]
    return out


def threshold(a) -> int:
    feats = np.load(a.val, mmap_mode="r")
    hours = len(feats) * FRAME / b.SR / 3600
    scores = window_scores(a.model, np.asarray(feats))
    chosen = None
    table = []
    for t in np.round(np.arange(0.05, 1.0, 0.01), 2):
        per_hour = len(hits_from_scores(scores, float(t), FRAME / b.SR)) / hours
        table.append([float(t), round(per_hour, 3)])
        if chosen is None and per_hour <= FA_TARGET_PER_HOUR:
            chosen = float(t)
    if chosen is None:
        print("no threshold below 1.0 meets the false-alarm target")
        return 1
    a.out.write_text(json.dumps({"schema": "voice-apps.va-p1.c5-threshold.v1", "model_sha256": sha256(a.model),
                                 "validation_hours": round(hours, 3), "target_per_hour": FA_TARGET_PER_HOUR,
                                 "threshold": chosen, "table": table}, indent=0))
    print(f"threshold {chosen} over {hours:.2f} h of validation audio; wrote {a.out}")
    return 0


def oww_model(model: Path):
    from openwakeword.model import Model
    return Model(wakeword_models=[str(model)], inference_framework="onnx")


def item_hits(m, samples: np.ndarray, thr: float) -> list[float]:
    m.reset()
    pcm = (np.clip(samples, -1, 1) * 32767).astype(np.int16)
    pad = (-len(pcm)) % FRAME
    pcm = np.concatenate([pcm, np.zeros(pad, dtype=np.int16)])
    scores = np.array([list(m.predict(pcm[i:i + FRAME]).values())[0] for i in range(0, len(pcm), FRAME)])
    return hits_from_scores(scores, thr, FRAME / b.SR)


def load_threshold(a) -> float:
    t = json.loads(a.threshold_file.read_text())
    if t["model_sha256"] != sha256(a.model):
        raise SystemExit("the threshold file was made for a different model")
    return float(t["threshold"])


def run(a) -> int:
    manifest = b.cm.load_manifest(b.MANIFEST)
    problems = b.cm.wav_problems(manifest, a.wav_dir) + b.prereg_problems(a.prereg_commit)
    if b.git("merge-base", "--is-ancestor", a.recipe_commit, "HEAD").returncode != 0:
        problems.append(f"the recipe commit {a.recipe_commit} is not an ancestor of HEAD")
    if problems:
        print("\n".join(problems))
        return 1
    thr = load_threshold(a)
    m = oww_model(a.model)
    rows = []
    started = time.strftime("%Y-%m-%dT%H:%M:%S%z")
    for n, (cond, e, samples) in enumerate(b.conditions(b.items_by_set(manifest), a.wav_dir)):
        rows.append({"condition": cond, "id": e["id"], "set": e["set"], "audio_secs": round(len(samples) / b.SR, 3),
                     "candidate": "c5", "hits": item_hits(m, samples, thr)})
        if n % 200 == 0:
            print(f"{n} items", flush=True)
    out = b.RESULTS / f"va-p1-{time.strftime('%Y-%m-%d')}-run-c5.json"
    out.write_text(json.dumps({"schema": "voice-apps.va-p1.run.v1", "prereg_commit": a.prereg_commit,
                               "recipe_commit": a.recipe_commit, "head": b.git("rev-parse", "HEAD").stdout.strip(),
                               "corpus_sha256": manifest["corpus_sha256"], "host": socket.gethostname(),
                               "model_sha256": sha256(a.model), "threshold": thr, "started": started,
                               "finished": time.strftime("%Y-%m-%dT%H:%M:%S%z"), "rows": rows},
                              ensure_ascii=False, indent=0))
    print(f"wrote {out} ({len(rows)} rows)")
    return 0


def cost(a) -> int:
    manifest = b.cm.load_manifest(b.MANIFEST)
    thr = load_threshold(a)
    m = oww_model(a.model)
    u = [b.read_wav(a.wav_dir / e["wav"]) for e in b.items_by_set(manifest)["U"]]
    secs = sum(len(x) for x in u) / b.SR
    r0 = resource.getrusage(resource.RUSAGE_SELF)
    for x in u:
        item_hits(m, x, thr)
    r1 = resource.getrusage(resource.RUSAGE_SELF)
    cpu = (r1.ru_utime - r0.ru_utime) + (r1.ru_stime - r0.ru_stime)
    rss_mb = r1.ru_maxrss / (1024 * 1024 if sys.platform == "darwin" else 1024)
    print(json.dumps({"schema": "voice-apps.va-p1.cost.v1", "candidate": "c5", "host": socket.gethostname(),
                      "audio_secs": round(secs, 1), "cpu_secs": round(cpu, 1),
                      "pct_of_one_core": round(100 * cpu / secs, 1), "peak_rss_mb_bench_process": round(rss_mb, 1),
                      "when": time.strftime("%Y-%m-%dT%H:%M:%S%z")}))
    return 0


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    sub = ap.add_subparsers(dest="cmd", required=True)
    t = sub.add_parser("threshold")
    t.add_argument("--model", type=Path, required=True)
    t.add_argument("--val", type=Path, required=True)
    t.add_argument("--out", type=Path, required=True)
    for name in ("run", "cost"):
        p = sub.add_parser(name)
        p.add_argument("--model", type=Path, required=True)
        p.add_argument("--threshold-file", type=Path, required=True)
        p.add_argument("--wav-dir", type=Path, default=b.WAV_DIR)
        if name == "run":
            p.add_argument("--prereg-commit", required=True)
            p.add_argument("--recipe-commit", required=True)
    a = ap.parse_args(argv)
    return {"threshold": threshold, "run": run, "cost": cost}[a.cmd](a)


if __name__ == "__main__":
    sys.exit(main())
