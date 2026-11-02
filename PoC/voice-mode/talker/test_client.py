# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Silent end-to-end check of a talker (any OpenAI Realtime subset server).

Never plays or records audio: questions are generated with macOS `say -o`
into files, replies are written to WAV files.

    python test_client.py ws://127.0.0.1:8770/v1/realtime
    python test_client.py ws://gpu-server-002.home.arpa:8770/v1/realtime --whisper

Scenario (one conversation):
  1. small talk (audio)                  -> a direct answer
  2. a work request (audio)              -> a short "let me check"
  3. inserted text "[brain] ..."         -> the finding, spoken
  4. a long request (audio), cancelled 1 s into the reply audio
  5. a follow-up (audio) after the cancel -> a normal answer again
For each reply: commit (or response.create) -> first transcript delta, ->
first audio delta, -> response.done, plus the transcript.

The scenario is a test: after it, check() asserts what each step is for and
the script exits 1 if any check fails (see CHECKS below):
  - the server sends no error event;
  - every reply carries audio (at least --min-audio seconds) and a transcript;
  - every reply but the cancelled one completes;
  - the finding is spoken (its transcript mentions the failed lint step);
  - the long reply is still speaking when the cancel is sent, ends cancelled
    within --max-cancel-s, and sends at most --max-audio-after-cancel seconds
    of audio after the cancel (deltas already in flight);
  - the follow-up after the cancel answers the new question (Paris).

--prefill incremental|commit sets session.x_prefill. --bench N instead
measures the prefill modes: short (~1.5 s), medium (~4 s) and long (~10 s)
utterances streamed in real time in 20 ms frames, N times each per mode,
reporting commit -> first audio (client clock) and the server's
x.talker.timing durations; each reply is cancelled at its first audio.
"""

from __future__ import annotations

import argparse
import asyncio
import base64
import contextlib
import json
import os
import shutil
import subprocess
import sys
import time
from pathlib import Path

import numpy as np
import soundfile as sf
import websockets

SR = 24000
DEFAULT_INSTRUCTIONS = (
    "You are Harbor, the voice of Agent Harbor, a coding assistant. You talk with a developer. "
    "Keep every reply to one or two short spoken sentences. "
    "Answer greetings and small talk yourself. "
    "When the user asks you to check, run, fix or look up anything (code, CI, builds, files, pull requests), "
    "do not answer it: say only a short acknowledgement such as \"Sure, let me check.\" "
    "Messages that start with [brain] are results from your assistant who did the work: "
    "tell the user that result in one short sentence, in your own words."
)
QUESTIONS = {
    "smalltalk": "Hi Harbor! How are you doing today?",
    "work": "Can you check whether the CI passed on my latest pull request in agent harbor?",
    "long": "Tell me a long story about a lighthouse keeper and his cat.",
    "followup": "Never mind the story. What is the capital of France?",
}
BRAIN_NOTE = "[brain] The CI failed on the lint step in agent-harbor."


def make_wav(path: Path, text: str) -> None:
    if not path.exists():
        subprocess.run(["say", "-o", str(path), f"--data-format=LEI16@{SR}", text], check=True)


def load_pcm16(path: Path) -> bytes:
    a, sr = sf.read(str(path), dtype="float32", always_2d=True)
    a = a.mean(axis=1)
    if sr != SR:
        n = int(len(a) * SR / sr)
        a = np.interp(np.linspace(0, len(a) - 1, n), np.arange(len(a)), a).astype(np.float32)
    return (np.clip(a, -1, 1) * 32767).astype("<i2").tobytes()


class Client:
    def __init__(self, ws):
        self.ws = ws
        self.events: asyncio.Queue = asyncio.Queue()
        self.errors: list[dict] = []  # every error event the server sent
        self.reader = asyncio.create_task(self._read())

    async def _read(self):
        async for raw in self.ws:
            ev = json.loads(raw)
            ev["_t"] = time.monotonic()
            if ev["type"] == "error":
                self.errors.append(ev["error"])
                print("  server error:", ev["error"].get("code"), ev["error"].get("message"), flush=True)
            await self.events.put(ev)

    async def send(self, **ev):
        await self.ws.send(json.dumps(ev))

    async def expect(self, type_: str, timeout: float = 60):
        while True:
            ev = await asyncio.wait_for(self.events.get(), timeout)
            if ev["type"] == type_:
                return ev

    async def stream_audio(self, pcm: bytes, realtime: bool, frame_ms: int = 100) -> None:
        chunk = SR * frame_ms // 1000 * 2  # PCM16 bytes
        t0 = time.monotonic()
        for i in range(0, len(pcm), chunk):
            await self.send(type="input_audio_buffer.append", audio=base64.b64encode(pcm[i:i + chunk]).decode())
            if realtime:
                await asyncio.sleep(max(0.0, t0 + (i + chunk) / 2 / SR - time.monotonic()))

    async def collect(self, t_start: float, out: Path, cancel_after: float | None = None) -> dict:
        """Read one response until response.done; optionally cancel it
        `cancel_after` seconds after its first audio delta."""
        r = {"first_text": None, "first_audio": None, "done": None, "transcript": "", "audio_s": 0.0,
             "status": None, "cancel_to_done": None, "audio_after_cancel_s": 0.0,
             "stalls": 0, "stall_s": 0.0}
        play_end = None  # when a player started at the first delta would run dry
        audio = []
        t_cancel = None
        cancel_task = None
        while True:
            ev = await asyncio.wait_for(self.events.get(), 180)
            t = ev["_t"] - t_start
            if ev["type"] == "response.audio_transcript.delta":
                r["first_text"] = r["first_text"] if r["first_text"] is not None else t
                r["transcript"] += ev["delta"]
            elif ev["type"] == "response.audio.delta":
                r["first_audio"] = r["first_audio"] if r["first_audio"] is not None else t
                pcm = np.frombuffer(base64.b64decode(ev["delta"]), dtype="<i2")
                audio.append(pcm)
                # Simulated playback: a gap means the speaker would go silent.
                if play_end is None or t > play_end + 0.02:
                    if play_end is not None and t_cancel is None:
                        r["stalls"] += 1
                        r["stall_s"] += t - play_end
                    play_end = t
                play_end += len(pcm) / SR
                r["audio_s"] += len(pcm) / SR
                if t_cancel is not None:
                    r["audio_after_cancel_s"] += len(pcm) / SR
                if cancel_after is not None and cancel_task is None:
                    async def do_cancel():
                        nonlocal t_cancel
                        await asyncio.sleep(cancel_after)
                        t_cancel = time.monotonic()
                        await self.send(type="response.cancel")
                    cancel_task = asyncio.create_task(do_cancel())
            elif ev["type"] == "response.done":
                r["done"] = t
                r["status"] = ev["response"]["status"]
                if t_cancel is not None:
                    r["cancel_to_done"] = ev["_t"] - t_cancel
                elif cancel_task is not None:
                    # The reply ended before the cancel was due; a cancel
                    # sent later would hit the next reply instead.
                    cancel_task.cancel()
                break
        pcm = np.concatenate(audio) if audio else np.zeros(0, "<i2")
        sf.write(str(out), pcm, SR, subtype="PCM_16")
        r["wav"] = str(out)
        return r


def fmt(v):
    return "   -  " if v is None else f"{v:5.2f}s"


def report(name: str, r: dict, since: str) -> None:
    extra = f" | stalls {r['stalls']} ({r['stall_s']:.2f}s)"
    if r["cancel_to_done"] is not None:
        extra += f" | cancel->done {r['cancel_to_done']:.2f}s, audio after cancel {r['audio_after_cancel_s']:.2f}s"
    print(f"[{name}] {since} -> text {fmt(r['first_text'])}  audio {fmt(r['first_audio'])}  done {fmt(r['done'])}"
          f"  ({r['audio_s']:.1f}s audio, {r['status']}){extra}")
    print(f"    said: {r['transcript']!r}", flush=True)


async def run(args) -> tuple[list[dict], list[dict]]:
    """The scenario; returns each reply's result and the server's error events."""
    work = Path(args.out_dir)
    work.mkdir(parents=True, exist_ok=True)
    wavs = {}
    for k, q in QUESTIONS.items():
        wavs[k] = work / f"q-{k}.wav"
        make_wav(wavs[k], q)
    results = []
    async with websockets.connect(args.url, max_size=32 * 1024 * 1024, open_timeout=30) as ws:
        c = Client(ws)
        await c.expect("session.created")
        await c.send(type="session.update", session=session_config(args))
        ev = await c.expect("session.updated")
        print("prefill:", ev["session"].get("x_prefill"))

        async def audio_turn(key: str, cancel_after: float | None = None):
            await c.stream_audio(load_pcm16(wavs[key]), realtime=not args.fast)
            t_commit = time.monotonic()
            await c.send(type="input_audio_buffer.commit")
            await c.send(type="response.create")
            r = await c.collect(t_commit, work / f"reply-{key}.wav", cancel_after)
            r["name"] = key
            r["question"] = QUESTIONS[key]
            report(key, r, "commit")
            results.append(r)

        await audio_turn("smalltalk")
        await audio_turn("work")
        # The brain's finding arrives as inserted text.
        await c.send(type="conversation.item.create",
                     item={"type": "message", "role": args.inject_role,
                           "content": [{"type": "input_text", "text": BRAIN_NOTE}]})
        await c.expect("conversation.item.created")
        t0 = time.monotonic()
        await c.send(type="response.create")
        r = await c.collect(t0, work / "reply-brain.wav")
        r["name"], r["question"] = "brain", BRAIN_NOTE
        report("brain", r, "response.create")
        results.append(r)
        await audio_turn("long", cancel_after=args.cancel_after)
        await audio_turn("followup")
        c.reader.cancel()
    return results, c.errors


# What each step of the scenario is for. Words are matched in the reply's
# transcript, case-insensitively; any one of them is enough.
CHECKS = {
    "brain": ("the finding is spoken", ["lint"]),
    "followup": ("the follow-up after the cancel is answered", ["paris"]),
}


def check(results: list[dict], errors: list[dict], args) -> list[str]:
    """Assert what the scenario is meant to show; returns the failures."""
    failures = []

    def expect(ok: bool, what: str) -> None:
        print(f"  {'ok  ' if ok else 'FAIL'} {what}")
        if not ok:
            failures.append(what)

    print("\nchecks:")
    expect(not errors, f"no server error events (got {[e.get('code') for e in errors]})")
    by_name = {r["name"]: r for r in results}
    expect(list(by_name) == ["smalltalk", "work", "brain", "long", "followup"],
           f"all five replies arrived (got {list(by_name)})")
    for name, r in by_name.items():
        expect(r["first_audio"] is not None and r["audio_s"] >= args.min_audio,
               f"[{name}] reply has audio ({r['audio_s']:.2f} s, at least {args.min_audio} s)")
        expect(bool(r["transcript"].strip()), f"[{name}] reply has a transcript")
        if name != "long":
            expect(r["status"] == "completed", f"[{name}] reply completed (status {r['status']})")
    for name, (what, words) in CHECKS.items():
        said = by_name.get(name, {}).get("transcript", "").lower()
        expect(any(w in said for w in words), f"[{name}] {what}: transcript mentions one of {words}")
    long = by_name.get("long")
    if long is not None:
        # Without a cancel sent while the reply was still speaking, the
        # cancel checks below would pass vacuously.
        expect(long["cancel_to_done"] is not None, "[long] the cancel was sent while the reply was still speaking")
        expect(long["status"] == "cancelled", f"[long] reply ended cancelled (status {long['status']})")
        took = long["cancel_to_done"]
        expect(took is not None and took <= args.max_cancel_s,
               f"[long] response.done within {args.max_cancel_s} s of response.cancel "
               f"({'-' if took is None else f'{took:.2f} s'})")
        expect(long["audio_after_cancel_s"] <= args.max_audio_after_cancel,
               f"[long] at most {args.max_audio_after_cancel} s of audio after the cancel "
               f"({long['audio_after_cancel_s']:.2f} s)")
    print("PASS" if not failures else f"FAIL: {len(failures)} check(s) failed")
    return failures


def session_config(args, prefill=None) -> dict:
    s = {"instructions": args.instructions, "turn_detection": None, "modalities": ["audio", "text"],
         "voice": "default"}
    if prefill or args.prefill:
        s["x_prefill"] = prefill or args.prefill
    return s


BENCH = {
    "short": "Harbor, what time is it?",
    "medium": "Can you check whether the CI passed on my latest pull request in agent harbor?",
    "long": ("I was looking at the build logs this morning and I noticed that the lint step took much longer "
             "than usual, almost twice as long as yesterday, so can you tell me why that might be happening "
             "and what we should do about it?"),
}


async def bench(args) -> list[dict]:
    """commit vs incremental prefill on short, medium and long utterances."""
    work = Path(args.out_dir)
    work.mkdir(parents=True, exist_ok=True)
    pcms = {}
    for k, q in BENCH.items():
        f = work / f"bench-{k}.wav"
        make_wav(f, q)
        pcms[k] = load_pcm16(f)
        print(f"{k}: {len(pcms[k]) / 2 / SR:.2f}s  {q!r}")
    modes = ["commit", "incremental"]
    rows = []
    async with contextlib.AsyncExitStack() as stack:
        clients = {}
        for m in modes:
            ws = await stack.enter_async_context(websockets.connect(args.url, max_size=32 * 1024 * 1024,
                                                                    open_timeout=30))
            c = Client(ws)
            await c.expect("session.created")
            await c.send(type="session.update", session=session_config(args, m))
            ev = await c.expect("session.updated")
            assert ev["session"].get("x_prefill") == m, ev["session"]
            clients[m] = c

        async def trial(m, key, measure=True):
            c = clients[m]
            while not c.events.empty():
                c.events.get_nowait()
            await c.send(type="input_audio_buffer.clear")
            await c.stream_audio(pcms[key], realtime=True, frame_ms=20)
            t_commit = time.monotonic()
            await c.send(type="input_audio_buffer.commit")
            await c.send(type="response.create")
            r = {"mode": m, "utt": key, "timing": {}}
            text = ""
            while True:
                ev = await asyncio.wait_for(c.events.get(), 120)
                t = ev["_t"] - t_commit
                if ev["type"] == "x.talker.timing":
                    st = ev["stage"]
                    if st == "prefill_chunk":
                        r["timing"].setdefault("chunks_during_speech", []).append(ev["secs"])
                    elif st == "queue_wait":
                        r["timing"].setdefault("queue_wait_" + ev.get("job", ""), ev["secs"])
                    elif st == "commit_prefill":
                        r["timing"]["commit_prefill"] = ev["secs"]
                        r["timing"]["commit_model_secs"] = ev.get("model_secs")
                    else:
                        r["timing"].setdefault(st, ev["secs"])
                elif ev["type"] == "response.audio_transcript.delta":
                    text += ev["delta"]
                elif ev["type"] == "response.audio.delta" and "first_audio" not in r:
                    r["first_audio"] = t
                    await c.send(type="response.cancel")
                elif ev["type"] == "response.done":
                    r["done"] = t
                    break
            r["text"] = text
            if measure:
                tm = r["timing"]
                ch = tm.get("chunks_during_speech", [])
                print(f"{key:6s} {m:11s} commit->first audio {r.get('first_audio', float('nan')):5.2f}s | "
                      f"commit_prefill {tm.get('commit_prefill', float('nan')):5.3f}s "
                      f"(model {tm.get('commit_model_secs') or 0:5.3f}s, queued {tm.get('queue_wait_commit', 0):5.3f}s) | "
                      f"server first_audio {tm.get('first_audio', float('nan')):5.2f}s | "
                      f"wait_pending {tm.get('response_wait_pending', float('nan')):5.3f}s | "
                      f"{len(ch)} chunks during speech ({sum(ch):.2f}s) :: {text[:50]!r}", flush=True)
                rows.append(r)
            # Drain what the cancelled reply still sends.
            await asyncio.sleep(0.3)

        for m in modes:  # warm-up: the system prompt prefill is not measured
            await trial(m, "short", measure=False)
        for _ in range(args.bench):
            for key in BENCH:
                for m in modes:
                    await trial(m, key)
    def med(xs):
        xs = sorted(x for x in xs if x is not None)
        return f"{xs[len(xs) // 2]:6.3f} ({xs[0]:.3f}-{xs[-1]:.3f})" if xs else "   -  "

    print("\nmedian (min-max), s: commit->first audio | commit_prefill | its model time | "
          "server response.create->first audio")
    for key in BENCH:
        for m in modes:
            rs = [r for r in rows if r["mode"] == m and r["utt"] == key]
            print(f"  {key:6s} {m:11s} {med(r.get('first_audio') for r in rs)} | "
                  f"{med(r['timing'].get('commit_prefill') for r in rs)} | "
                  f"{med(r['timing'].get('commit_model_secs') for r in rs)} | "
                  f"{med(r['timing'].get('first_audio') for r in rs)}")
    return rows


def whisper(results: list[dict]) -> None:
    py = Path.home() / ".cache/agent-harbor/voice-poc/pipecat/venv/bin/python"
    if not py.exists():
        print("(no pipecat venv with mlx-whisper; skipping transcription)")
        return
    files = [r["wav"] for r in results]
    code = (
        "import sys, json, mlx_whisper\n"
        "for f in sys.argv[1:]:\n"
        "    r = mlx_whisper.transcribe(f, path_or_hf_repo='mlx-community/whisper-small-mlx', language='en')\n"
        "    print(json.dumps({'wav': f, 'text': r['text'].strip()}), flush=True)\n"
    )
    env = dict(os.environ, HF_HOME=str(Path.home() / ".cache/agent-harbor/voice-poc/pipecat/hf"))
    out = subprocess.run([str(py), "-c", code, *files], capture_output=True, text=True, env=env)
    heard = {}
    for line in out.stdout.splitlines():
        if line.startswith("{"):
            d = json.loads(line)
            heard[d["wav"]] = d["text"]
    if out.returncode:
        print(out.stderr[-2000:])
    print("\nWhisper (what the reply audio actually says):")
    for r in results:
        r["whisper"] = heard.get(r["wav"])
        print(f"[{r['name']}] {r['whisper']!r}")


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("url", nargs="?", default="ws://127.0.0.1:8770/v1/realtime")
    ap.add_argument("--out-dir", default=str(Path.home() / ".cache/agent-harbor/voice-poc/talker/test"))
    ap.add_argument("--instructions", default=DEFAULT_INSTRUCTIONS)
    ap.add_argument("--inject-role", default="user", choices=["user", "system"])
    ap.add_argument("--cancel-after", type=float, default=1.0, help="seconds after the first audio delta")
    ap.add_argument("--fast", action="store_true", help="send input audio as fast as possible, not in real time")
    ap.add_argument("--whisper", action="store_true", help="transcribe reply WAVs with mlx-whisper")
    ap.add_argument("--prefill", choices=["incremental", "commit"], help="session.x_prefill (default: the server's)")
    ap.add_argument("--bench", type=int, metavar="N", help="measure commit vs incremental prefill, N runs each")
    ap.add_argument("--json", help="write results here")
    ap.add_argument("--min-audio", type=float, default=0.5, help="check: seconds of audio every reply must carry")
    ap.add_argument("--max-cancel-s", type=float, default=1.0,
                    help="check: response.cancel -> response.done at most this long")
    ap.add_argument("--max-audio-after-cancel", type=float, default=0.25,
                    help="check: seconds of reply audio that may still arrive after response.cancel (in flight)")
    args = ap.parse_args()
    if not shutil.which("say"):
        sys.exit("needs macOS `say` to generate the questions")
    if args.bench:
        results = asyncio.run(bench(args))
        if args.json:
            Path(args.json).write_text(json.dumps(results, indent=2))
        return
    results, errors = asyncio.run(run(args))
    if args.whisper:
        whisper(results)
    if args.json:
        Path(args.json).write_text(json.dumps(results, indent=2))
    if check(results, errors, args):
        sys.exit(1)


if __name__ == "__main__":
    main()
