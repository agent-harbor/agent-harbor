#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""VA-P1a arm R: partial transcripts within each VAD segment, for C2 or C4
(p1a-preregistration.md § Partial transcripts, fixed there).

    p1a_partials.py run  --recogniser c2|c4 --prereg-commit P1A_SHA [--wav-dir D]
    p1a_partials.py cost --mode final|partials [--wav-dir D]      # C2 only: CPU per audio second over U

`run` streams every corpus condition (p1_bench.conditions) through Silero,
and inside each segment transcribes the audio from the segment's start to
0.8 s, 1.3 s, 1.8 s, ... while the segment is open, then the whole segment
when it closes. One worker: a transcription starts when its audio is
available and the previous one has finished, so its finish time holds the
compute and any wait. The worker's queue is per item (each item is its own
stream). Every transcription is stored with its audio end, start, finish,
compute time and text.

It matches nothing and scores nothing: rows carry `"hits": []` and
`"hits_by": "match"`, and check_p1_results.py --match recomputes the hits.

It refuses to start unless the corpus on disk matches the manifest
(every WAV's sha256), the pre-registration commit is an ancestor of HEAD
with preregistration.md, p1a-preregistration.md, fixture.py and the manifest
unchanged since it, and, for C2, every model file has the sha256 below (the
files VA-P1's C2 run used). C4 also needs p1_hub's lock on the GPU executor
(track "va-p1a") and the hub's STT; it starts, restarts or stops nothing
there.

No mocks: the real recognisers on the real corpus files.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import platform
import resource
import sys
import time
from pathlib import Path

import numpy as np

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import p1_bench as b  # noqa: E402

FIRST_S = 0.8
HOP_S = 0.5
P1A_FILES = b.PREREG_FILES + ("PoC/voice-mode/voice-apps/p1a-preregistration.md",)
C2_MODEL_SHA256 = {
    "silero_vad.onnx": "9e2449e1087496d8d4caba907f23e0bd3f78d91fa552479bb9c23ac09cbb1fd6",
    f"{b.PARAKEET_DIR}/encoder.int8.onnx": "1afbe69c1ffdabee94755f42e4daf1d93549131a3da11356bda84fcef0f2c479",
    f"{b.PARAKEET_DIR}/decoder.int8.onnx": "0222a86147299d4dee90edf95b6d13827edb42ad8b7c9cf0b2582f030937c0b5",
    f"{b.PARAKEET_DIR}/joiner.int8.onnx": "cbd02f3696e9944970111fb439d9c3fd365a80374565f13f2b9c7007d253fc98",
    f"{b.PARAKEET_DIR}/tokens.txt": "d58544679ea4bc6ac563d1f545eb7d474bd6cfa467f0a6e2c1dc1c7d37e3c35d",
}
TRACK = "va-p1a"


def prefix_ends(seg_secs: float) -> list[float]:
    """The partials' audio ends, in seconds from the segment's start."""
    out, t = [], FIRST_S
    while t < seg_secs - 1e-9:
        out.append(round(t, 3))
        t += HOP_S
    return out


def segment_transcriptions(seg_start: float, seg: np.ndarray, transcribe, free_at: float):
    """Transcribe the partials and the final of one segment on one worker.

    transcribe(samples) -> (text, compute seconds, error or None). Returns
    (transcriptions, the worker's next free time)."""
    secs = len(seg) / b.SR
    jobs = [(t, "partial") for t in prefix_ends(secs)] + [(secs, "final")]
    out = []
    for rel, kind in jobs:
        avail = seg_start + rel
        started = max(avail, free_at)
        text, compute, err = transcribe(seg[:int(round(rel * b.SR))])
        finish = started + compute
        free_at = finish
        t = {"kind": kind, "audio_end": round(avail, 3), "started": round(started, 3),
             "finish": round(finish, 3), "compute_s": round(compute, 3), "text": text}
        if err:
            t["error"] = err
        out.append(t)
    return out, free_at


def sha256(path: Path) -> str:
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def model_problems(only: tuple[str, ...] | None = None) -> list[str]:
    out = []
    for rel, want in C2_MODEL_SHA256.items():
        if only is not None and rel not in only:
            continue
        p = b.MODELS / rel
        if not p.is_file():
            out.append(f"model file {p} is missing")
        elif sha256(p) != want:
            out.append(f"model file {p} sha256 differs from VA-P1's")
    return out


def prereg_problems(sha: str) -> list[str]:
    if b.git("merge-base", "--is-ancestor", sha, "HEAD").returncode != 0:
        return [f"{sha} is not an ancestor of HEAD"]
    top = b.git("rev-parse", "--show-toplevel").stdout.strip()
    changed = b.git("-C", top, "diff", "--name-only", sha, "HEAD", "--", *P1A_FILES).stdout.split()
    dirty = b.git("-C", top, "status", "--porcelain", "--", *P1A_FILES).stdout.strip()
    return ([f"{f} changed since the pre-registration" for f in changed] +
            (["pre-registered files have uncommitted changes"] if dirty else []))


def hardware() -> dict:
    model = ""
    try:
        for line in Path("/proc/cpuinfo").read_text().splitlines():
            if line.startswith("model name"):
                model = line.split(":", 1)[1].strip()
                break
    except OSError:
        model = platform.processor()
    return {"cpu": model or platform.machine(), "logical_cpus": os.cpu_count(), "system": platform.system()}


def c2_transcriber():
    rec = b.c2_recogniser()

    def transcribe(samples):
        t0 = time.perf_counter()
        text = b.c2_text(rec, samples)
        return text, time.perf_counter() - t0, None
    return transcribe


def c4_transcriber():
    import p1_hub as h

    def transcribe(samples):
        r = h.transcribe(samples)
        return r["text"], (r["secs"] if r["secs"] is not None else 0.0), r.get("error")
    return transcribe


def run(a) -> int:
    manifest = b.cm.load_manifest(b.MANIFEST)
    problems = b.cm.wav_problems(manifest, a.wav_dir) + prereg_problems(a.prereg_commit)
    if a.recogniser == "c2":
        problems += model_problems()
    else:
        import p1_hub as h
        problems += model_problems(only=("silero_vad.onnx",)) + h.lock_problems(TRACK)
    if problems:
        print("\n".join(problems))
        return 1
    import sherpa_onnx
    transcribe = c2_transcriber() if a.recogniser == "c2" else c4_transcriber()
    det = b.vad()
    meta = {"schema": "voice-apps.va-p1a.run.v1", "prereg_commit": a.prereg_commit,
            "head": b.git("rev-parse", "HEAD").stdout.strip(), "corpus_sha256": manifest["corpus_sha256"],
            "recogniser": a.recogniser, "first_s": FIRST_S, "hop_s": HOP_S, "hardware": hardware(),
            "sherpa_onnx": sherpa_onnx.__version__, "seed": b.SEED, "snrs": b.SNRS,
            "started": time.strftime("%Y-%m-%dT%H:%M:%S%z"), "load_start": b.host_load()}
    if a.recogniser == "c4":
        import p1_hub as h
        meta.update(model=h.MODEL)
    rows = []
    for n, (cond, e, samples) in enumerate(b.conditions(b.items_by_set(manifest), a.wav_dir)):
        segs, free_at = [], 0.0
        for start, seg in b.vad_segments(det, samples):
            ts, free_at = segment_transcriptions(start, seg, transcribe, free_at)
            final = ts[-1]
            segs.append({"start": round(start, 3), "end": round(start + len(seg) / b.SR, 3),
                         "text": final["text"], "compute_s": final["compute_s"], "transcriptions": ts})
        rows.append({"condition": cond, "id": e["id"], "set": e["set"], "audio_secs": round(len(samples) / b.SR, 3),
                     "candidate": a.recogniser, "hits": [], "hits_by": "match", "segments": segs})
        if n % 100 == 0:
            print(f"{n} items, load {b.host_load()}", flush=True)
    meta.update(finished=time.strftime("%Y-%m-%dT%H:%M:%S%z"), load_end=b.host_load())
    out = b.RESULTS / f"va-p1a-{time.strftime('%Y-%m-%d')}-run-{a.recogniser}-R.json"
    if out.exists():
        print(f"{out} exists; not overwritten")
        return 1
    out.write_text(json.dumps({**meta, "rows": rows}, ensure_ascii=False, indent=0))
    print(f"wrote {out} ({len(rows)} rows)")
    return 0


def cost_labels(mode: str) -> dict:
    """The candidate is the run's own, `c2`, because check_p1_results.py joins a
    cost to its run by that name; the arm says which configuration was measured."""
    return {"candidate": "c2", "arm": {"final": "F", "partials": "R"}[mode]}


def cost(a) -> int:
    """C2's CPU seconds per audio second over all of U, one thread, final-only
    (C2-F's configuration) or with partials (C2-R's)."""
    manifest = b.cm.load_manifest(b.MANIFEST)
    problems = b.cm.wav_problems(manifest, a.wav_dir) + model_problems()
    if problems:
        print("\n".join(problems))
        return 1
    u = b.items_by_set(manifest)["U"]
    audio = sum(e["audio_secs"] for e in u)
    det, transcribe = b.vad(), c2_transcriber()
    load0 = b.host_load()
    r0 = resource.getrusage(resource.RUSAGE_SELF)
    for e in u:
        free_at = 0.0
        for start, seg in b.vad_segments(det, b.read_wav(a.wav_dir / e["wav"])):
            if a.mode == "partials":
                _, free_at = segment_transcriptions(start, seg, transcribe, free_at)
            else:
                transcribe(seg)
    r1 = resource.getrusage(resource.RUSAGE_SELF)
    cpu = (r1.ru_utime - r0.ru_utime) + (r1.ru_stime - r0.ru_stime)
    rss_mb = r1.ru_maxrss / (1024 * 1024 if sys.platform == "darwin" else 1024)
    print(json.dumps({"schema": "voice-apps.va-p1.cost.v1", **cost_labels(a.mode),
                      "hardware": hardware(), "audio_secs": round(audio, 1), "cpu_secs": round(cpu, 1),
                      "pct_of_one_core": round(100 * cpu / audio, 1), "peak_rss_mb_bench_process": round(rss_mb, 1),
                      "load_start": load0, "load_end": b.host_load(),
                      "when": time.strftime("%Y-%m-%dT%H:%M:%S%z")}, ensure_ascii=False))
    return 0


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    sub = ap.add_subparsers(dest="cmd", required=True)
    p = sub.add_parser("run")
    p.add_argument("--recogniser", choices=["c2", "c4"], required=True)
    p.add_argument("--prereg-commit", required=True)
    p.add_argument("--wav-dir", type=Path, default=b.WAV_DIR)
    p = sub.add_parser("cost")
    p.add_argument("--mode", choices=["final", "partials"], required=True)
    p.add_argument("--wav-dir", type=Path, default=b.WAV_DIR)
    a = ap.parse_args(argv)
    return run(a) if a.cmd == "run" else cost(a)


if __name__ == "__main__":
    sys.exit(main())
