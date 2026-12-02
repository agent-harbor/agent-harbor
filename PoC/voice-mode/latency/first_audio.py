#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""First-audio sweep for one talker deploy: how long the talker takes from
`response.create` to its first audio and to its first *audible* audio, how
much leading silence its replies carry, whether playback would stall, and
whether the speech is still intelligible (WER of voice-stt's transcript of
the reply audio against the talker's own side-channel text).

    ./run.sh first-audio --label flow5 --replies 20
    ./run.sh first-audio --label flow3 --replies 20 --out ~/.cache/agent-harbor/voice-poc/latency/first-audio

One run measures whatever the talker is deployed with (its settings are in
GET /health, recorded in the output); a sweep is one run per deploy
(talker/gpu/deploy.sh with TALKER_FLOW_STEPS, TALKER_TTS_CHUNK,
TALKER_FIRST_CHUNK, TALKER_TRIM_RMS; talker/README.md). The prompts are text
user items, so the time measured is the reply's own generation (the
prefill of an audio turn happens at its commit and is the bench's subject).

Like the bench (README.md, "Measurement validity") it needs the talker to
itself and the bench lock on this host: it refuses to start while the
talker has another client, and the result says "valid": false if another
client joined. The load of both hosts before and after is recorded.

Nothing is played aloud and no microphone is opened. Each reply is written
to <out>/<label>/reply-NN.wav (24 kHz PCM16, a few seconds each).
"""

# cspell:ignore loadavg

from __future__ import annotations

import argparse
import asyncio
import base64
import json
import re
import statistics
import sys
import time
from pathlib import Path

import numpy as np
import soundfile as sf
import websockets

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
sys.path.insert(0, str(HERE.parent / "keys"))

import guard  # noqa: E402
from inference_node_key import auth_headers  # noqa: E402

SR = 24000
AUDIBLE_RMS = 300  # the conductor's --audible-rms: a 20 ms window above it is audible
PREROLL_RMS = 100  # the talker's default trim threshold (talker/onset.py)
INSTRUCTIONS = (
    "You are Harbor, the voice of Agent Harbor, a coding assistant. You talk with a developer. "
    "Keep every reply to one or two short spoken sentences. "
    "Answer greetings and small talk yourself. "
    "When the user asks you to check, run, fix or look up anything (code, CI, builds, files, pull requests), "
    "do not answer it: say only a short acknowledgement such as \"Sure, let me check.\""
)
# Varied openings on purpose: replies that start with a vowel, a plosive, a
# fricative or an "h" exercise the onset detector differently.
PROMPTS = [
    "Hi Harbor! How are you doing today?",
    "Which branch is the platform repo on?",
    "Can you check whether the CI passed on my latest pull request?",
    "Say hello to the team for me.",
    "What's a good name for a cat?",
    "Thanks, that's all for now.",
    "How do I undo my last git commit?",
    "Should I take a short break?",
    "Find the file where the brain notes are scheduled.",
    "What time zone is Sofia in?",
]


def audible_offset(pcm: np.ndarray, threshold: float = AUDIBLE_RMS, win: int = SR // 50) -> float | None:
    """Seconds into `pcm` (int16) of the first `win`-sample window (20 ms by
    default) whose RMS exceeds `threshold` (by default the conductor's
    definition of audible), or None."""
    n = len(pcm) // win
    if n == 0:
        return None
    rms = np.sqrt((pcm[: n * win].astype(np.float64).reshape(n, win) ** 2).mean(axis=1))
    loud = np.nonzero(rms > threshold)[0]
    return float(loud[0]) * win / SR if len(loud) else None


async def one_reply(ws, events: asyncio.Queue, prompt: str) -> dict:
    """Ask `prompt` as a text user item and read the reply until response.done."""
    await ws.send(json.dumps({"type": "conversation.item.create", "item": {
        "type": "message", "role": "user", "content": [{"type": "input_text", "text": prompt}]}}))
    t0 = time.monotonic()
    await ws.send(json.dumps({"type": "response.create"}))
    r = {"prompt": prompt, "timing": {}, "chunks": [], "text": "", "status": None}
    audio = []
    play_end = None
    stalls, stall_s = 0, 0.0
    while True:
        ev = await asyncio.wait_for(events.get(), 120)
        t = ev["_t"] - t0
        if ev["type"] == "x.talker.timing":
            r["timing"].setdefault(ev["stage"], ev["secs"])
        elif ev["type"] == "response.audio_transcript.delta":
            r["text"] += ev["delta"]
        elif ev["type"] == "response.audio.delta":
            pcm = np.frombuffer(base64.b64decode(ev["delta"]), dtype="<i2")
            if not r["chunks"]:
                r["first_delta"] = t
            r["chunks"].append({"t": round(t, 4), "secs": round(len(pcm) / SR, 4)})
            audio.append(pcm)
            # A player that starts at the first delta stalls when a delta
            # arrives after everything before it has played.
            if play_end is not None and t > play_end + 0.02:
                stalls += 1
                stall_s += t - play_end
            play_end = max(play_end or t, t) + len(pcm) / SR
        elif ev["type"] == "response.done":
            r["done"] = t
            r["status"] = ev["response"]["status"]
            break
        elif ev["type"] == "error":
            r.setdefault("errors", []).append(ev["error"])
    pcm = np.concatenate(audio) if audio else np.zeros(0, "<i2")
    r["pcm"] = pcm
    r["audio_s"] = round(len(pcm) / SR, 3)
    r["stalls"], r["stall_s"] = stalls, round(stall_s, 3)
    r["leading_silence"] = audible_offset(pcm)
    # The padding the talker's trim kept before the first sound (its
    # default lookback is 0.06 s): from the first sample to the first 2.5 ms
    # window at the trim threshold. Near zero would mean an onset was cut.
    r["preroll"] = audible_offset(pcm, PREROLL_RMS, SR // 400)
    if r.get("first_delta") is not None and r["leading_silence"] is not None:
        r["first_audible"] = round(r["first_delta"] + r["leading_silence"], 4)
    return r


async def sweep(args) -> dict:
    health = guard.talker_health(args.talker)
    if health.get("clients") != 0:
        raise SystemExit(f"refusing to measure: talker health {health}")
    out = args.out / args.label
    out.mkdir(parents=True, exist_ok=True)
    doc = {"label": args.label, "talker": args.talker, "health_before": health,
           "load_before": guard.host_load(), "server_before": guard.server_load(args.talker_ssh),
           "started": time.strftime("%Y-%m-%dT%H:%M:%S%z")}
    clients_max = 0
    replies = []
    # The inference node's key on the upgrade, when this host has one (IN-AREQ9; keys/inference_node_key.py).
    async with websockets.connect(args.talker, max_size=32 * 1024 * 1024, open_timeout=30,
                                  additional_headers=auth_headers(args.talker)) as ws:
        events: asyncio.Queue = asyncio.Queue()

        async def read():
            nonlocal clients_max
            async for raw in ws:
                ev = json.loads(raw)
                ev["_t"] = time.monotonic()
                n = ev.get("clients") if ev["type"] == "x.talker.clients" else (ev.get("session") or {}).get(
                    "x_clients")
                if isinstance(n, int):
                    clients_max = max(clients_max, n)
                await events.put(ev)

        reader = asyncio.create_task(read())
        await ws.send(json.dumps({"type": "session.update", "session": {
            "instructions": INSTRUCTIONS, "turn_detection": None, "modalities": ["audio", "text"]}}))
        await one_reply(ws, events, "Hello!")  # warm-up: the system prompt's prefill is not measured
        for i in range(args.replies):
            r = await one_reply(ws, events, PROMPTS[i % len(PROMPTS)])
            sf.write(str(out / f"reply-{i:02d}.wav"), r.pop("pcm"), SR, subtype="PCM_16")
            r["wav"] = f"reply-{i:02d}.wav"
            replies.append(r)
            print(f"  [{i:02d}] first audio {r['timing'].get('first_audio', float('nan')):.3f}s "
                  f"(client {r.get('first_delta', float('nan')):.3f}s), first chunk "
                  f"{r['chunks'][0]['secs'] if r['chunks'] else 0:.2f}s, leading silence "
                  f"{r['leading_silence'] if r['leading_silence'] is not None else float('nan'):.2f}s, "
                  f"stalls {r['stalls']} :: {r['text'][:60]!r}", flush=True)
        reader.cancel()
    doc.update(load_after=guard.host_load(), server_after=guard.server_load(args.talker_ssh),
               clients_max=clients_max, valid=clients_max <= 1, replies=replies)
    if args.stt:
        await transcribe(args, out, replies)
    doc["summary"] = summarize(replies)
    (out / "result.json").write_text(json.dumps(doc, indent=1, default=str))
    return doc


def words(s: str) -> list[str]:
    return re.sub(r"[^a-z0-9' ]", " ", s.lower().replace("-", " ")).split()


def wer(ref: str, hyp: str) -> float:
    """Word error rate of `hyp` against `ref` (the same normalisation and
    Levenshtein distance as ../speech/bench.py's, which imports httpx and so
    cannot be imported from the conductor's venv)."""
    r, h = words(ref), words(hyp)
    d = list(range(len(h) + 1))
    for i in range(1, len(r) + 1):
        prev, d[0] = d[0], i
        for j in range(1, len(h) + 1):
            cur = min(d[j] + 1, d[j - 1] + 1, prev + (r[i - 1] != h[j - 1]))
            prev, d[j] = d[j], cur
    return d[len(h)] / max(1, len(r))


async def transcribe(args, out: Path, replies: list[dict]) -> None:
    """WER of voice-stt's transcript of each reply's audio against its
    side-channel text (OpenAI POST /v1/audio/transcriptions; the reply's
    24 kHz WAV as is, the server resamples)."""
    import aiohttp  # noqa: PLC0415  (the conductor's venv has it)

    url = args.stt.rstrip("/") + "/v1/audio/transcriptions"
    async with aiohttp.ClientSession() as session:
        for r in replies:
            data = (out / r["wav"]).read_bytes()
            if r["audio_s"] <= 0:
                continue
            form = aiohttp.FormData()
            form.add_field("file", data, filename="reply.wav", content_type="audio/wav")
            form.add_field("model", args.stt_model)
            form.add_field("response_format", "json")
            form.add_field("language", "en")
            try:
                # The inference node's key, when this host has one (IN-AREQ9; keys/inference_node_key.py).
                async with session.post(url, data=form, headers=auth_headers(url),
                                        timeout=aiohttp.ClientTimeout(total=60)) as resp:
                    body = await resp.json(content_type=None)
            except (aiohttp.ClientError, asyncio.TimeoutError, ValueError) as e:
                r["stt_error"] = str(e) or type(e).__name__
                continue
            r["heard"] = (body.get("text") or "").strip()
            r["wer"] = round(wer(r["text"], r["heard"]), 3)


def _stats(values: list[float]) -> dict | None:
    values = sorted(v for v in values if isinstance(v, (int, float)))
    if not values:
        return None
    p90 = values[min(len(values) - 1, int(round(0.9 * (len(values) - 1))))]
    return {"median": round(statistics.median(values), 4), "p90": round(p90, 4), "min": round(values[0], 4),
            "max": round(values[-1], 4), "n": len(values)}


def summarize(replies: list[dict]) -> dict:
    return {
        "server_first_audio": _stats([r["timing"].get("first_audio") for r in replies]),
        "client_first_delta": _stats([r.get("first_delta") for r in replies]),
        "first_audible": _stats([r.get("first_audible") for r in replies]),
        "leading_silence": _stats([r.get("leading_silence") for r in replies]),
        "trimmed": _stats([r["timing"].get("leading_silence_trimmed") for r in replies]),
        "preroll": _stats([r.get("preroll") for r in replies]),
        "first_chunk_secs": _stats([r["chunks"][0]["secs"] for r in replies if r["chunks"]]),
        "stalls": sum(r["stalls"] for r in replies), "stall_s": round(sum(r["stall_s"] for r in replies), 3),
        "wer": _stats([r.get("wer") for r in replies]),
        "wer_mean": (round(statistics.mean(w), 3) if (w := [r["wer"] for r in replies if "wer" in r]) else None),
        "failed": sum(1 for r in replies if r["status"] != "completed"),
    }


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--label", required=True, help="name of this setting (a directory under --out)")
    ap.add_argument("--replies", type=int, default=20)
    ap.add_argument("--talker", default="ws://gpu-server-002.home.arpa:8770/v1/realtime")
    ap.add_argument("--talker-ssh", default="gpu-server-002")
    ap.add_argument("--stt", default="http://gpu-server-002.home.arpa:8771", help="voice-stt URL, or '' to skip WER")
    ap.add_argument("--stt-model", default="deepdml/faster-whisper-large-v3-turbo-ct2")
    ap.add_argument("--out", type=Path, default=Path.home() / ".cache/agent-harbor/voice-poc/latency/first-audio")
    args = ap.parse_args(argv)
    lock = guard.BenchLock(Path.home() / ".cache/agent-harbor/voice-poc/latency/bench.lock", sys.argv)
    try:
        lock.acquire()
    except guard.BenchBusy as e:
        print(f"refusing to start: {e}", file=sys.stderr)
        return 2
    try:
        doc = asyncio.run(sweep(args))
    finally:
        lock.release()
    print(json.dumps({"label": doc["label"], "valid": doc["valid"], "settings": doc["health_before"].get("settings"),
                      **doc["summary"]}, indent=1))
    return 0 if doc["valid"] else 1


if __name__ == "__main__":
    sys.exit(main())
