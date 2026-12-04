#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""VA-P1's hub side: C4, the privacy-cost baseline, and the forced alignment
that latency is measured against (preregistration.md § Candidates, Measures).

    p1_hub.py align --prereg-commit SHA      # word times of "пансион" in every P, I, W item
    p1_hub.py c4    --prereg-commit SHA      # VAD segments → voice-stt large-v3, language=bg → stem match

Both call gpu-server-002's voice-stt (speaches, OpenAI-compatible
POST /v1/audio/transcriptions; https://speaches.ai/) and refuse to start
unless this track holds the gpu2 lock (~/vuc-work.noindex/gpu2-lock with an
owner file naming "va-p1"), the corpus matches the frozen manifest, and the
pre-registered files are unchanged since the named commit. The lock is taken
and released by the driver, never by this tool, and nothing on
gpu-server-002 is started, restarted or stopped.

- `align` asks for word timestamps (timestamp_granularities[]=word) on each
  clean P, I and W item and keeps the first word whose text holds the stem.
  An item with no such word is listed under `misses` and scored by any hit.
- `c4` writes rows in p1_bench.py's format with candidate "c4"; a segment's
  compute time is the request's wall time.

Requests are sequential. A failed request is retried once after 2 s; a
second failure is recorded and its transcript treated as empty.
"""

from __future__ import annotations

import argparse
import json
import os
import socket
import sys
import time
import urllib.error
import urllib.request
import uuid
import wave
import io
from pathlib import Path

import numpy as np

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import p1_bench as b  # noqa: E402

STT_URL = os.environ.get("VA_P1_STT_URL", "http://gpu-server-002.home.arpa:8771")
MODEL = "Systran/faster-whisper-large-v3"
LOCK = Path(os.environ.get("VUC_GPU2_LOCK", Path.home() / "vuc-work.noindex/gpu2-lock"))
LOCK_OWNER = LOCK.with_name(LOCK.name + ".owner")
TRACK = "va-p1"
TIMEOUT = 120


def lock_problems(track: str = TRACK) -> list[str]:
    if not LOCK.is_dir():
        return [f"{LOCK} does not exist: the gpu2 lock is not held (the driver says when to take it)"]
    try:
        who = LOCK_OWNER.read_text().strip()
    except OSError:
        return [f"{LOCK_OWNER} is missing: cannot tell who holds the gpu2 lock"]
    return [] if who.split()[:1] == [track] else [f"the gpu2 lock is held by {who!r}, not {track!r}"]


def wav_bytes(samples: np.ndarray) -> bytes:
    buf = io.BytesIO()
    with wave.open(buf, "wb") as w:
        w.setnchannels(1); w.setsampwidth(2); w.setframerate(b.SR)
        w.writeframes((np.clip(samples, -1, 1) * 32767).astype(np.int16).tobytes())
    return buf.getvalue()


def transcribe(samples: np.ndarray, words: bool = False, model: str = MODEL) -> dict:
    fields = [("model", model), ("language", "bg"), ("response_format", "verbose_json")]
    if words:
        fields.append(("timestamp_granularities[]", "word"))
    bd = uuid.uuid4().hex
    body = b"".join(f'--{bd}\r\nContent-Disposition: form-data; name="{k}"\r\n\r\n{v}\r\n'.encode()
                    for k, v in fields)
    body += (f'--{bd}\r\nContent-Disposition: form-data; name="file"; filename="u.wav"\r\n'
             "Content-Type: audio/wav\r\n\r\n").encode() + wav_bytes(samples) + f"\r\n--{bd}--\r\n".encode()
    err = None
    for attempt in (1, 2):
        t0 = time.perf_counter()
        try:
            req = urllib.request.Request(STT_URL + "/v1/audio/transcriptions", data=body,
                                         headers={"Content-Type": f"multipart/form-data; boundary={bd}"})
            with urllib.request.urlopen(req, timeout=TIMEOUT) as r:
                d = json.loads(r.read().decode())
            return {"text": (d.get("text") or "").strip(), "words": d.get("words") or [],
                    "secs": round(time.perf_counter() - t0, 3)}
        except (urllib.error.URLError, OSError, ValueError) as e:
            err = f"{type(e).__name__}: {str(e)[:200]}"
            if attempt == 1:
                time.sleep(2)
    return {"text": "", "words": [], "secs": None, "error": err}


def preflight(a) -> dict | None:
    manifest = b.cm.load_manifest(b.MANIFEST)
    problems = lock_problems() + b.cm.wav_problems(manifest, a.wav_dir) + b.prereg_problems(a.prereg_commit)
    if problems:
        print("\n".join(problems))
        return None
    return manifest


def align(a) -> int:
    manifest = preflight(a)
    if manifest is None:
        return 1
    words, misses, raw = {}, [], {}
    for e in manifest["items"]:
        if e["set"] not in "PIW":
            continue
        r = transcribe(b.read_wav(a.wav_dir / e["wav"]), words=True)
        raw[e["id"]] = r
        hit = next((w for w in r["words"] if b.STEM in (w.get("word") or "").lower()), None)
        if hit:
            words[e["id"]] = [round(hit["start"], 3), round(hit["end"], 3)]
        else:
            misses.append(e["id"])
    out = b.RESULTS / f"va-p1-{time.strftime('%Y-%m-%d')}-align.json"
    out.write_text(json.dumps({"schema": "voice-apps.va-p1.align.v1", "model": MODEL, "stt_url": STT_URL,
                               "prereg_commit": a.prereg_commit, "corpus_sha256": manifest["corpus_sha256"],
                               "words": words, "misses": misses, "raw": raw}, ensure_ascii=False, indent=0))
    print(f"wrote {out}: {len(words)} aligned, {len(misses)} misses")
    return 0


def c4(a) -> int:
    manifest = preflight(a)
    if manifest is None:
        return 1
    det, rows = b.vad(), []
    sets = b.items_by_set(manifest)
    started = time.strftime("%Y-%m-%dT%H:%M:%S%z")
    for n, (cond, e, samples) in enumerate(b.conditions(sets, a.wav_dir)):
        segs, hits = [], []
        for start, seg in b.vad_segments(det, samples):
            r = transcribe(seg)
            end = start + len(seg) / b.SR
            segs.append({"start": round(start, 3), "end": round(end, 3), "text": r["text"],
                         "compute_s": r["secs"] if r["secs"] is not None else 0.0, "error": r.get("error")})
            if b.stem_hit(r["text"]):
                hits.append(round(end, 3))
        rows.append({"condition": cond, "id": e["id"], "set": e["set"], "audio_secs": round(len(samples) / b.SR, 3),
                     "candidate": "c4", "hits": hits, "segments": segs})
        if n % 100 == 0:
            print(f"{n} items", flush=True)
    out = b.RESULTS / f"va-p1-{time.strftime('%Y-%m-%d')}-run-c4.json"
    out.write_text(json.dumps({"schema": "voice-apps.va-p1.run.v1", "prereg_commit": a.prereg_commit,
                               "corpus_sha256": manifest["corpus_sha256"], "host": socket.gethostname(),
                               "model": MODEL, "stt_url": STT_URL, "started": started,
                               "finished": time.strftime("%Y-%m-%dT%H:%M:%S%z"), "rows": rows},
                              ensure_ascii=False, indent=0))
    print(f"wrote {out} ({len(rows)} rows)")
    return 0


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("cmd", choices=["align", "c4"])
    ap.add_argument("--prereg-commit", required=True)
    ap.add_argument("--wav-dir", type=Path, default=b.WAV_DIR)
    a = ap.parse_args(argv)
    return align(a) if a.cmd == "align" else c4(a)


if __name__ == "__main__":
    sys.exit(main())
