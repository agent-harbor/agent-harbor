#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""VA-P1: the Bulgarian trigger "пансион", spotted by each candidate on the
frozen corpus (preregistration.md in this directory).

    p1_bench.py run  --prereg-commit SHA --candidates c1,c2,c3 [--wav-dir D]
    p1_bench.py cost --candidates c1,c2,c3 [--wav-dir D]     # on m4: CPU per audio second over U

`run` writes results/va-p1-<date>-run.json with one row per (candidate,
condition, item): the hit times in seconds from the item's start and, for the
recogniser candidates, the transcript and the compute time. It scores
nothing: check_p1_results.py recomputes every figure from these rows.

A measured run refuses to start unless the corpus on disk matches the frozen
manifest (corpus_manifest.wav_problems) and the pre-registration commit is an
ancestor of HEAD with preregistration.md, fixture.py and the manifest
unchanged since it.

Candidates (preregistration.md § Candidates):
- c1: sherpa-onnx KWS kws-zipformer-zh-en-3M-2025-12-20, int8 encoder and
  joiner, chunk 16, one thread, the four keyword lines fixed in the
  pre-registration (keywords file written from KEYWORD_LINES below).
- c2: Silero VAD + sherpa-onnx nemo-parakeet-tdt-0.6b-v3-int8, one thread,
  then the stem match.
- c3: Silero VAD + whisper.cpp ggml `small` with language=bg through a local
  whisper-server (the model stays loaded), then the stem match.
- c4 (the hub baseline) and the forced alignment for latency run in
  p1_hub.py, only while this track holds the gpu2 lock.

Noise: each P, I, W and S item is also mixed with "television" babble at SNR
10, 5 and 0 dB. The babble is every U item concatenated in an order shuffled
with the pre-registered seed; each item takes the babble from an offset drawn
from the same seeded generator, and its gain is set from the RMS of the item
and of that stretch.

No mocks: the candidates are the real models on the real corpus files.
APIs: sherpa-onnx Python (https://k2-fsa.github.io/sherpa/onnx/python/index.html),
whisper.cpp's server (https://github.com/ggml-org/whisper.cpp/tree/master/examples/server).
"""

from __future__ import annotations

import argparse
import io
import json
import os
import random
import re
import resource
import socket
import subprocess
import sys
import time
import urllib.request
import uuid
import wave
from pathlib import Path

import numpy as np

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent / "latency"))
import corpus_manifest as cm  # noqa: E402

MANIFEST = HERE / "corpora" / "va-p1-manifest.json"
WAV_DIR = Path.home() / ".cache" / "agent-harbor" / "voice-poc" / "voice-apps" / "va-p1"
MODELS = Path.home() / ".cache" / "agent-harbor" / "voice-poc" / "voice-apps" / "va-p1-bench" / "models"
RESULTS = HERE / "results"
SEED = 20261127
SR = 16000
SNRS = (10, 5, 0)
STEM = "панси"
PREREG_FILES = ("PoC/voice-mode/voice-apps/preregistration.md",
                "PoC/voice-mode/voice-apps/fixture.py",
                "PoC/voice-mode/voice-apps/corpora/va-p1-manifest.json")
KEYWORD_LINES = ("P AH0 N S IY0 OW1 N @PANSION", "P AA0 N S IY0 AO1 N @PANSION",
                 "P AH0 N S Y AO1 N @PANSION", "P AE0 N S IY0 OW1 N @PANSION")
KWS_DIR = "sherpa-onnx-kws-zipformer-zh-en-3M-2025-12-20"
PARAKEET_DIR = "sherpa-onnx-nemo-parakeet-tdt-0.6b-v3-int8"
CHUNK = 1600          # 0.1 s of audio per feed, as a live endpoint would push it
TAIL_SECS = 0.6       # silence after each item so streaming models flush


# --- the corpus ------------------------------------------------------------------

def read_wav(path: Path) -> np.ndarray:
    with wave.open(str(path)) as w:
        if w.getframerate() != SR or w.getnchannels() != 1 or w.getsampwidth() != 2:
            raise SystemExit(f"{path.name}: expected 16 kHz mono PCM16")
        return np.frombuffer(w.readframes(w.getnframes()), dtype=np.int16).astype(np.float32) / 32768.0


def items_by_set(manifest: dict) -> dict[str, list[dict]]:
    out: dict[str, list[dict]] = {}
    for e in manifest["items"]:
        out.setdefault(e["set"], []).append(e)
    return out


def babble_track(u_items: list[dict], wav_dir: Path) -> np.ndarray:
    order = list(u_items)
    random.Random(SEED).shuffle(order)
    return np.concatenate([read_wav(wav_dir / e["wav"]) for e in order])


def mix(clean: np.ndarray, babble: np.ndarray, snr_db: float, rng: random.Random) -> np.ndarray:
    start = rng.randrange(0, len(babble) - len(clean))
    noise = babble[start:start + len(clean)]
    rms = lambda x: float(np.sqrt(np.mean(np.square(x)) + 1e-12))  # noqa: E731
    gain = rms(clean) / (rms(noise) * 10 ** (snr_db / 20))
    out = clean + gain * noise
    peak = float(np.max(np.abs(out)))
    return out / peak * 0.99 if peak > 0.99 else out


def conditions(sets: dict[str, list[dict]], wav_dir: Path):
    """Yield (condition, item, samples): every item clean, then P/I/W/S per SNR."""
    for s in "PIWSU":
        for e in sets[s]:
            yield "clean", e, read_wav(wav_dir / e["wav"])
    babble = babble_track(sets["U"], wav_dir)
    rng = random.Random(SEED)
    for snr in SNRS:
        for s in "PIWS":
            for e in sets[s]:
                yield f"snr{snr}", e, mix(read_wav(wav_dir / e["wav"]), babble, snr, rng)


# --- the candidates ----------------------------------------------------------------

def c1_spotter():
    import sherpa_onnx
    d = MODELS / KWS_DIR
    kw = MODELS / "va-p1-keywords.txt"
    kw.write_text("\n".join(KEYWORD_LINES) + "\n")
    return sherpa_onnx.KeywordSpotter(
        tokens=str(d / "tokens.txt"),
        encoder=str(d / "encoder-epoch-13-avg-2-chunk-16-left-64.int8.onnx"),
        decoder=str(d / "decoder-epoch-13-avg-2-chunk-16-left-64.onnx"),
        joiner=str(d / "joiner-epoch-13-avg-2-chunk-16-left-64.int8.onnx"),
        keywords_file=str(kw), num_threads=1, provider="cpu")


def c1_hits(kws, samples: np.ndarray) -> dict:
    """Stream the item in 0.1 s chunks; a hit's time is the audio fed so far."""
    stream, hits, fed = kws.create_stream(), [], 0
    audio = np.concatenate([samples, np.zeros(int(TAIL_SECS * SR), dtype=np.float32)])
    for i in range(0, len(audio), CHUNK):
        chunk = audio[i:i + CHUNK]
        stream.accept_waveform(SR, chunk)
        fed += len(chunk)
        while kws.is_ready(stream):
            kws.decode_stream(stream)
            if kws.get_result(stream):
                hits.append(round(fed / SR, 3))
                kws.reset_stream(stream)
    return {"hits": hits}


def vad():
    import sherpa_onnx
    cfg = sherpa_onnx.VadModelConfig()
    cfg.silero_vad.model = str(MODELS / "silero_vad.onnx")
    cfg.sample_rate = SR
    cfg.num_threads = 1
    return sherpa_onnx.VoiceActivityDetector(cfg, buffer_size_in_seconds=60)


def vad_segments(det, samples: np.ndarray) -> list[tuple[float, np.ndarray]]:
    """Feed the item through Silero in its 512-sample windows; return (start s, samples)."""
    det.reset()
    audio = np.concatenate([samples, np.zeros(int(TAIL_SECS * SR), dtype=np.float32)])
    w = det.config.silero_vad.window_size
    out = []
    for i in range(0, len(audio) - w + 1, w):
        det.accept_waveform(audio[i:i + w])
        while not det.empty():
            out.append((det.front.start / SR, np.array(det.front.samples, dtype=np.float32)))
            det.pop()
    det.flush()
    while not det.empty():
        out.append((det.front.start / SR, np.array(det.front.samples, dtype=np.float32)))
        det.pop()
    return out


def c2_recogniser():
    import sherpa_onnx
    d = MODELS / PARAKEET_DIR
    return sherpa_onnx.OfflineRecognizer.from_transducer(
        encoder=str(d / "encoder.int8.onnx"), decoder=str(d / "decoder.int8.onnx"),
        joiner=str(d / "joiner.int8.onnx"), tokens=str(d / "tokens.txt"),
        model_type="nemo_transducer", num_threads=1, provider="cpu")


def c2_text(rec, seg: np.ndarray) -> str:
    s = rec.create_stream()
    s.accept_waveform(SR, seg)
    rec.decode_stream(s)
    return s.result.text


class WhisperServer:
    """whisper.cpp's server on localhost, so the model loads once."""

    def __init__(self, threads: int = 4):
        with socket.socket() as s:
            s.bind(("127.0.0.1", 0))
            self.port = s.getsockname()[1]
        self.proc = subprocess.Popen(
            ["whisper-server", "-m", str(MODELS / "ggml-small.bin"), "-l", "bg", "-t", str(threads),
             "--host", "127.0.0.1", "--port", str(self.port)]
            # On macOS whisper.cpp uses the GPU (Metal) by default; VA_P1_WHISPER_CPU_ONLY=1
            # passes --no-gpu so its CPU share is comparable with the other candidates.
            + (["--no-gpu"] if os.environ.get("VA_P1_WHISPER_CPU_ONLY") == "1" else []),
            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        for _ in range(120):
            try:
                socket.create_connection(("127.0.0.1", self.port), timeout=1).close()
                return
            except OSError:
                time.sleep(0.5)
        self.close()
        raise SystemExit("whisper-server did not start")

    def text(self, seg: np.ndarray) -> str:
        buf = io.BytesIO()
        with wave.open(buf, "wb") as w:
            w.setnchannels(1); w.setsampwidth(2); w.setframerate(SR)
            w.writeframes((np.clip(seg, -1, 1) * 32767).astype(np.int16).tobytes())
        b = uuid.uuid4().hex
        body = (f"--{b}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"s.wav\"\r\n"
                f"Content-Type: audio/wav\r\n\r\n").encode() + buf.getvalue() + \
               (f"\r\n--{b}\r\nContent-Disposition: form-data; name=\"language\"\r\n\r\nbg"
                f"\r\n--{b}\r\nContent-Disposition: form-data; name=\"response_format\"\r\n\r\njson"
                f"\r\n--{b}--\r\n").encode()
        req = urllib.request.Request(f"http://127.0.0.1:{self.port}/inference", data=body,
                                     headers={"Content-Type": f"multipart/form-data; boundary={b}"})
        with urllib.request.urlopen(req, timeout=120) as r:
            return json.loads(r.read()).get("text", "").strip()

    def cpu_secs(self) -> float:
        out = subprocess.run(["ps", "-o", "time=", "-p", str(self.proc.pid)], capture_output=True, text=True).stdout
        parts = [float(x) for x in re.split(r"[:]", out.strip().split("-")[-1])]
        secs = 0.0
        for p in parts:
            secs = secs * 60 + p
        return secs

    def close(self) -> None:
        self.proc.terminate()
        try:
            self.proc.wait(10)
        except subprocess.TimeoutExpired:
            self.proc.kill()


def stem_hit(text: str) -> bool:
    return STEM in text.lower()


def recogniser_hits(det, transcribe, samples: np.ndarray) -> dict:
    """VAD, then each segment transcribed; a segment whose text holds the stem
    is a hit at its end, and its compute time is kept for latency."""
    segs, hits = [], []
    for start, seg in vad_segments(det, samples):
        t0 = time.perf_counter()
        text = transcribe(seg)
        compute = time.perf_counter() - t0
        end = start + len(seg) / SR
        segs.append({"start": round(start, 3), "end": round(end, 3), "text": text,
                     "compute_s": round(compute, 3)})
        if stem_hit(text):
            hits.append(round(end, 3))
    return {"hits": hits, "segments": segs}


# --- run and cost ----------------------------------------------------------------------

def git(*args: str) -> subprocess.CompletedProcess:
    return subprocess.run(["git", "-C", str(HERE), *args], capture_output=True, text=True)


def prereg_problems(sha: str) -> list[str]:
    if git("merge-base", "--is-ancestor", sha, "HEAD").returncode != 0:
        return [f"{sha} is not an ancestor of HEAD"]
    top = git("rev-parse", "--show-toplevel").stdout.strip()
    changed = git("-C", top, "diff", "--name-only", sha, "HEAD", "--", *PREREG_FILES).stdout.split()
    dirty = git("-C", top, "status", "--porcelain", "--", *PREREG_FILES).stdout.strip()
    return ([f"{f} changed since the pre-registration" for f in changed] +
            (["pre-registered files have uncommitted changes"] if dirty else []))


def host_load() -> float:
    return round(os.getloadavg()[0], 2)


def run(a) -> int:
    manifest = cm.load_manifest(MANIFEST)
    problems = cm.wav_problems(manifest, a.wav_dir) + prereg_problems(a.prereg_commit)
    if problems:
        for p in problems:
            print(p)
        return 1
    import sherpa_onnx
    sets = items_by_set(manifest)
    cands = a.candidates.split(",")
    meta = {"schema": "voice-apps.va-p1.run.v1", "prereg_commit": a.prereg_commit,
            "head": git("rev-parse", "HEAD").stdout.strip(), "corpus_sha256": manifest["corpus_sha256"],
            "host": socket.gethostname(), "sherpa_onnx": sherpa_onnx.__version__,
            "keyword_lines": KEYWORD_LINES, "stem": STEM, "seed": SEED, "snrs": SNRS,
            "started": time.strftime("%Y-%m-%dT%H:%M:%S%z"), "load_start": host_load()}
    rows = []
    det = vad() if {"c2", "c3"} & set(cands) else None
    kws = c1_spotter() if "c1" in cands else None
    rec = c2_recogniser() if "c2" in cands else None
    ws = WhisperServer() if "c3" in cands else None
    try:
        for n, (cond, e, samples) in enumerate(conditions(sets, a.wav_dir)):
            base = {"condition": cond, "id": e["id"], "set": e["set"], "audio_secs": round(len(samples) / SR, 3)}
            if kws:
                rows.append({**base, "candidate": "c1", **c1_hits(kws, samples)})
            if rec:
                rows.append({**base, "candidate": "c2", **recogniser_hits(det, lambda s: c2_text(rec, s), samples)})
            if ws:
                rows.append({**base, "candidate": "c3", **recogniser_hits(det, ws.text, samples)})
            if n % 100 == 0:
                print(f"{n} items, load {host_load()}", flush=True)
    finally:
        if ws:
            ws.close()
    meta.update(finished=time.strftime("%Y-%m-%dT%H:%M:%S%z"), load_end=host_load())
    RESULTS.mkdir(exist_ok=True)
    out = RESULTS / f"va-p1-{time.strftime('%Y-%m-%d')}-run-{'-'.join(cands)}.json"
    out.write_text(json.dumps({**meta, "rows": rows}, ensure_ascii=False, indent=0))
    print(f"wrote {out} ({len(rows)} rows)")
    return 0


def cost(a) -> int:
    """CPU seconds per audio second over all of U, with the peak RSS (method
    notes in the pre-registration). One candidate per process, so ru_maxrss
    is that candidate's own."""
    manifest = cm.load_manifest(MANIFEST)
    problems = cm.wav_problems(manifest, a.wav_dir)
    if problems:
        print("\n".join(problems))
        return 1
    u = items_by_set(manifest)["U"]
    audio = sum(e["audio_secs"] for e in u)
    cand = a.candidates
    load0 = host_load()
    r0 = resource.getrusage(resource.RUSAGE_SELF)
    extra = 0.0
    if cand == "c1":
        kws = c1_spotter()
        for e in u:
            c1_hits(kws, read_wav(a.wav_dir / e["wav"]))
    elif cand == "c2":
        det, rec = vad(), c2_recogniser()
        for e in u:
            recogniser_hits(det, lambda s: c2_text(rec, s), read_wav(a.wav_dir / e["wav"]))
    elif cand == "c3":
        det, ws = vad(), WhisperServer()
        try:
            c_before = ws.cpu_secs()
            for e in u:
                recogniser_hits(det, ws.text, read_wav(a.wav_dir / e["wav"]))
            extra = ws.cpu_secs() - c_before
        finally:
            ws.close()
    else:
        raise SystemExit("cost takes one candidate: c1, c2 or c3")
    r1 = resource.getrusage(resource.RUSAGE_SELF)
    cpu = (r1.ru_utime - r0.ru_utime) + (r1.ru_stime - r0.ru_stime) + extra
    rss_mb = r1.ru_maxrss / (1024 * 1024 if sys.platform == "darwin" else 1024)
    rec_ = {"schema": "voice-apps.va-p1.cost.v1", "candidate": cand, "host": socket.gethostname(),
            "audio_secs": round(audio, 1), "cpu_secs": round(cpu, 1),
            "pct_of_one_core": round(100 * cpu / audio, 1),
            "peak_rss_mb_bench_process": round(rss_mb, 1),
            "note": "c3's CPU includes whisper-server's; its memory is not in the RSS figure",
            "whisper_cpu_only": os.environ.get("VA_P1_WHISPER_CPU_ONLY") == "1",
            "load_start": load0, "load_end": host_load(), "when": time.strftime("%Y-%m-%dT%H:%M:%S%z")}
    print(json.dumps(rec_, ensure_ascii=False))
    return 0


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    sub = ap.add_subparsers(dest="cmd", required=True)
    p = sub.add_parser("run")
    p.add_argument("--prereg-commit", required=True)
    p.add_argument("--candidates", default="c1,c2,c3")
    p.add_argument("--wav-dir", type=Path, default=WAV_DIR)
    p = sub.add_parser("cost")
    p.add_argument("--candidates", required=True)
    p.add_argument("--wav-dir", type=Path, default=WAV_DIR)
    a = ap.parse_args(argv)
    return run(a) if a.cmd == "run" else cost(a)


if __name__ == "__main__":
    sys.exit(main())
