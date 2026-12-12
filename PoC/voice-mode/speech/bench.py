# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# The bench's own environment (run.sh bench: `uv run --script`, locked in
# bench.py.lock), apart from the speech server's: https://peps.python.org/pep-0723/
# Its only dependency is httpx; httpx's own dependencies are pinned to the
# versions uv.lock already resolved for the server, so both use the same code.
# /// script
# requires-python = ">=3.12,<3.13"
# dependencies = [
#   "httpx==0.28.1",
#   "anyio==4.15.1",
#   "certifi==2026.10.19",
#   "h11==0.16.0",
#   "httpcore==1.0.9",
#   "idna==3.20",
#   "typing-extensions==4.16.0",
# ]
# ///
"""Benchmark an OpenAI-compatible STT/TTS endpoint. Never plays or records audio.

  python bench.py http://127.0.0.1:8771/v1                       local (run.sh)
  python bench.py http://gpu-server-002.home.arpa:8771/v1 --tts-url http://gpu-server-002.home.arpa:8772/v1
  python bench.py gpu            named backend from backends.json (local, local-pocket, gpu,
                                 gpu-large-v3, gpu-speaches-tts, openai, openai-mini, groq);
                                 cloud ones need their API key env var and are skipped without it
  python bench.py all            every backend in backends.json (cloud ones skip without keys)

(a) STT: transcribes generated WAVs (macOS `say -o`, 16 kHz, files only), reports
    latency per request and word error rate against the script.
(b) TTS: synthesizes sentences with a streaming request, reports time to first
    audio byte, total time and real-time factor (synthesis time / audio length),
    and saves WAVs.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import socket
import subprocess
import sys
import time
import wave
from pathlib import Path
from urllib.parse import urlparse

import httpx

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent / "keys"))
from inference_node_key import auth_headers  # noqa: E402

CACHE = Path(os.environ.get("SPEECH_CACHE", Path.home() / ".cache/agent-harbor/voice-poc/speech"))

STT_CASES = [
    ("short", "Samantha", "Yes, go ahead."),
    ("name", "Samantha", "Harbor, ask the PA to move my meeting with Radoslav to Thursday."),
    ("long", "Samantha", "I think the build failed because the test runner could not find the "
     "configuration file, so please check the logs and tell me what went wrong."),
    ("male", "Daniel", "Open the pull request for the voice mode branch and summarize the review comments."),
]
TTS_CASES = [
    ("hello", "Sure, I can help with that. Let me check the build logs first."),
    ("report", "The tests passed on Linux and macOS, but two failed on Windows because of a path "
     "separator issue in the fixture loader. I can fix it now if you like."),
]


def words(s: str) -> list[str]:
    return re.sub(r"[^a-z0-9' ]", " ", s.lower().replace("-", " ")).split()


def wer(ref: str, hyp: str) -> float:
    r, h = words(ref), words(hyp)
    d = list(range(len(h) + 1))
    for i in range(1, len(r) + 1):
        prev, d[0] = d[0], i
        for j in range(1, len(h) + 1):
            cur = min(d[j] + 1, d[j - 1] + 1, prev + (r[i - 1] != h[j - 1]))
            prev, d[j] = d[j], cur
    return d[len(h)] / max(1, len(r))


def strip_wav(data: bytes) -> tuple[bytes, int]:
    """PCM16 samples and rate of a (possibly streamed, unknown-length) WAV."""
    i = data.find(b"fmt ")
    rate = int.from_bytes(data[i + 12:i + 16], "little") if i >= 0 else 24000
    j = data.find(b"data")
    return (data[j + 8:] if j >= 0 else data), rate


def make_inputs(out: Path) -> list[tuple[str, Path, str, float]]:
    out.mkdir(parents=True, exist_ok=True)
    cases = []
    for name, voice, text in STT_CASES:
        # The file name carries the text's hash, so a changed sentence is spoken again
        # instead of an earlier recording being scored against the new text.
        p = out / f"in-{name}-{hashlib.sha256(text.encode()).hexdigest()[:12]}.wav"
        if not p.exists():
            subprocess.run(["say", "-v", voice, "-o", str(p), "--data-format=LEI16@16000", text], check=True)
        with wave.open(str(p)) as w:
            dur = w.getnframes() / w.getframerate()
        cases.append((name, p, text, dur))
    return cases


def load_backends() -> dict:
    return json.loads((HERE / "backends.json").read_text())["backends"]


def resolve(target: str, args) -> list[dict]:
    backends = load_backends()
    if target == "all":
        return [dict(name=k, **v) for k, v in backends.items()]
    if target in backends:
        return [dict(name=target, **backends[target])]
    return [dict(name=target, stt_url=target, tts_url=args.tts_url or target, stt_model=args.stt_model,
                 tts_model=args.tts_model, voice=args.voice)]


def tcp_rtt(url: str, n: int = 5) -> float | None:
    u = urlparse(url)
    port = u.port or (443 if u.scheme == "https" else 80)
    ts = []
    for _ in range(n):
        t = time.perf_counter()
        try:
            socket.create_connection((u.hostname, port), timeout=3).close()
        except OSError:
            return None
        ts.append(time.perf_counter() - t)
    return min(ts)


def bench_stt(client: httpx.Client, b: dict, cases, headers) -> list[dict]:
    rows = []
    url = b["stt_url"].rstrip("/") + "/audio/transcriptions"
    for i, (name, path, ref, dur) in enumerate(cases):
        data = {"model": b["stt_model"], "response_format": "json", "language": "en"}
        t = time.perf_counter()
        try:
            r = client.post(url, headers=headers, data=data,
                            files={"file": (path.name, path.read_bytes(), "audio/wav")})
        except httpx.HTTPError as e:
            rows.append(dict(case=name, error=str(e)))
            continue
        dt = time.perf_counter() - t
        if r.status_code != 200:
            rows.append(dict(case=name, error=f"HTTP {r.status_code}: {r.text[:200]}"))
            continue
        text = r.json().get("text", "").strip()
        rows.append(dict(case=name, audio_s=round(dur, 2), latency_s=round(dt, 3), wer=round(wer(ref, text), 3),
                         text=text))
    return rows


def bench_tts(client: httpx.Client, b: dict, headers, out: Path) -> list[dict]:
    rows = []
    url = b["tts_url"].rstrip("/") + "/audio/speech"
    rate = b.get("tts_rate", 24000)
    for name, text in TTS_CASES:
        fmt = b.get("tts_format", "pcm")
        body = {"model": b["tts_model"], "input": text, "voice": b["voice"], "response_format": fmt}
        if b.get("stream_flag", True):
            body["stream"] = True
        t = time.perf_counter()
        first = None
        pcm = bytearray()
        try:
            with client.stream("POST", url, headers=headers, json=body) as r:
                if r.status_code != 200:
                    rows.append(dict(case=name, error=f"HTTP {r.status_code}: {r.read()[:200]!r}"))
                    continue
                for chunk in r.iter_bytes():
                    if chunk and first is None:
                        first = time.perf_counter() - t
                    pcm += chunk
        except httpx.HTTPError as e:
            rows.append(dict(case=name, error=str(e)))
            continue
        total = time.perf_counter() - t
        if fmt == "wav":
            pcm, rate = strip_wav(bytes(pcm))
        if len(pcm) % 2:
            pcm = pcm[:-1]
        audio_s = len(pcm) / 2 / rate
        p = out / f"{re.sub(r'[^A-Za-z0-9._-]+', '_', b['name']).strip('_')}-{name}.wav"
        with wave.open(str(p), "wb") as w:
            w.setnchannels(1), w.setsampwidth(2), w.setframerate(rate), w.writeframes(bytes(pcm))
        rows.append(dict(case=name, first_byte_s=round(first or total, 3), total_s=round(total, 3),
                         audio_s=round(audio_s, 2), rtf=round(total / audio_s, 3) if audio_s else None,
                         wav=str(p)))
    return rows


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("target", nargs="?", default="local", help="base URL (…/v1), a backends.json name, or 'all'")
    ap.add_argument("--tts-url", help="TTS base URL when it differs from the STT one")
    ap.add_argument("--stt-model", default="whisper-1")
    ap.add_argument("--tts-model", default="kokoro")
    ap.add_argument("--voice", default="af_heart")
    ap.add_argument("--repeat", type=int, default=2, help="runs per backend; the first one warms up")
    ap.add_argument("--json", help="also write all results to this file")
    args = ap.parse_args()

    out = CACHE / "bench"
    cases = make_inputs(out)
    results = []
    for b in resolve(args.target, args):
        b.setdefault("stt_model", args.stt_model)
        b.setdefault("tts_model", args.tts_model)
        b.setdefault("voice", args.voice)
        key_env = b.get("api_key_env")
        if key_env:
            key = os.environ.get(key_env)
            if not key:
                print(f"\n## {b['name']}: SKIPPED ({key_env} is not set)")
                continue
            stt_headers = tts_headers = {"Authorization": f"Bearer {key}"}
        else:
            # The inference node's key, when this host has one (IN-AREQ9; keys/inference_node_key.py).
            # One per URL: STT and TTS may be on different nodes, each with its own key.
            stt_headers = auth_headers(b["stt_url"]) if b.get("stt_url") else {}
            tts_headers = auth_headers(b["tts_url"]) if b.get("tts_url") else {}
        print(f"\n## {b['name']}  STT {b.get('stt_url')} ({b['stt_model']})  TTS {b.get('tts_url')} "
              f"({b['tts_model']}, {b['voice']})")
        rtt = tcp_rtt(b.get("stt_url") or b["tts_url"])
        if rtt is None:
            print("SKIPPED: cannot connect (server not running?)")
            continue
        print(f"TCP connect RTT (min of 5): {rtt * 1000:.1f} ms")
        res = dict(backend=b["name"], rtt_ms=rtt and round(rtt * 1000, 1), runs=[])
        with httpx.Client(timeout=httpx.Timeout(120, connect=5)) as client:
            for run in range(args.repeat):
                label = "warm-up" if run == 0 and args.repeat > 1 else f"run {run}"
                stt = bench_stt(client, b, cases, stt_headers) if b.get("stt_url") else []
                tts = bench_tts(client, b, tts_headers, out) if b.get("tts_url") else []
                res["runs"].append(dict(stt=stt, tts=tts))
                print(f"-- {label}")
                for row in stt:
                    if "error" in row:
                        print(f"  STT {row['case']:6} ERROR {row['error']}")
                    else:
                        print(f"  STT {row['case']:6} {row['audio_s']:5.2f}s audio  {row['latency_s']:6.3f}s  "
                              f"WER {row['wer']:.2f}  {row['text']!r}")
                for row in tts:
                    if "error" in row:
                        print(f"  TTS {row['case']:6} ERROR {row['error']}")
                    else:
                        print(f"  TTS {row['case']:6} first byte {row['first_byte_s']:6.3f}s  total "
                              f"{row['total_s']:6.3f}s  audio {row['audio_s']:5.2f}s  RTF {row['rtf']}")
        results.append(res)
    if args.json:
        Path(args.json).write_text(json.dumps(results, indent=2))
    print(f"\nInputs and synthesized WAVs: {out}")


if __name__ == "__main__":
    sys.exit(main())
