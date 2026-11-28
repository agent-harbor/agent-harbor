#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""A fake talker: a Realtime-subset WebSocket server with canned replies.

It speaks the protocol in ../conductor-design.md (and, with --dialect ga,
OpenAI's current Realtime event names and session shape), so the conductor
can be tested without a speech-to-speech model:

- "hears" committed audio by transcribing it (MLX Whisper or an STT URL;
  --hear none skips that) and picks a canned reply by keyword: small talk
  gets an answer, questions about the workspace get "Let me check that for
  you.", a story request gets a long reply (for barge-in tests);
- speaks the reply with macOS `say -o` rendered to a 24 kHz WAV file (never
  played), or a tone elsewhere, streamed as response.audio.delta faster than
  real time, with response.audio_transcript.delta words alongside;
- honours conversation.item.create text: a "[from the agent] ..." item makes
  the next response relay it ("Okay, I found it: ...");
- honours response.cancel (response.done with status "cancelled") and
  conversation.item.truncate.
"""

import argparse
import asyncio
import base64
import contextlib
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import time
import wave
from pathlib import Path

import numpy as np

CACHE = Path(os.environ.get("CONDUCTOR_CACHE", Path.home() / ".cache/agent-harbor/voice-poc/conductor"))
RATE = 24000

STORY = ("Once upon a time, on a rocky island far out at sea, there lived an old lighthouse keeper named Tom. "
         "Every evening he climbed the one hundred and twelve steps of the tower to light the great lamp. "
         "One stormy night, a small boat appeared in the waves, its sail torn and its mast broken. "
         "Tom swung the light toward it, again and again, until the boat found the harbour. "
         "In the morning a young girl knocked on his door with a basket of bread to say thank you.")

RULES = [
    (r"\b(story|long)\b", STORY),
    (r"\b(never mind|joke)\b", "Sure, here's one: why did the developer go broke? Because he used up all his cache."),
    (r"\b(repositor\w*|repos?|workspace|branch\w*|code|files?|builds?|tests?|commits?|projects?)\b",
     "Let me check that for you."),
    (r"\b(hello|hi|hey|how are you|good (morning|afternoon|evening))\b",
     "Hi! I'm doing well, thanks for asking. What can I do for you today?"),
    (r"\b(thanks|thank you)\b", "You're welcome!"),
]
DEFAULT_REPLY = "Okay, got it."


def log(message):
    print(f"[fake-talker {time.strftime('%H:%M:%S')}] {message}", file=sys.stderr, flush=True)


def choose_reply(heard):
    text = (heard or "").lower()
    for pattern, reply in RULES:
        if re.search(pattern, text):
            return reply
    return DEFAULT_REPLY


def relay_note(item_text):
    """What the fake says for a '[from the agent] ...' item."""
    note = item_text.split("[from the agent]", 1)[-1]
    note = note.split("\n(", 1)[0].strip()
    return f"Okay, I found it. {note}"


def synthesize(text) -> bytes:
    """24 kHz PCM16 mono for `text` (say -o to a file; nothing is played)."""
    key = hashlib.sha1(text.encode()).hexdigest()[:16]
    cached = CACHE / "fake-talker-tts" / f"{key}.pcm"
    if cached.exists():
        return cached.read_bytes()
    if shutil.which("say"):
        with tempfile.TemporaryDirectory() as d:
            path = os.path.join(d, "out.wav")
            subprocess.run(["say", "-v", "Samantha", "--data-format=LEI16@24000", "-o", path, text], check=True)
            with wave.open(path, "rb") as w:
                pcm = w.readframes(w.getnframes())
    else:  # a tone per word
        words = max(1, len(text.split()))
        t = np.arange(int(RATE * 0.25)) / RATE
        word = (0.2 * np.sin(2 * np.pi * 220 * t) * 32767).astype(np.int16)
        gap = np.zeros(int(RATE * 0.08), dtype=np.int16)
        pcm = np.concatenate([np.concatenate([word, gap]) for _ in range(words)]).tobytes()
    cached.parent.mkdir(parents=True, exist_ok=True)
    cached.write_bytes(pcm)
    return pcm


class Names:
    def __init__(self, dialect):
        ga = dialect == "ga"
        self.audio_delta = "response.output_audio.delta" if ga else "response.audio.delta"
        self.audio_done = "response.output_audio.done" if ga else "response.audio.done"
        self.transcript_delta = "response.output_audio_transcript.delta" if ga else "response.audio_transcript.delta"
        self.transcript_done = "response.output_audio_transcript.done" if ga else "response.audio_transcript.done"


class Session:
    def __init__(self, ws, args, stt):
        self.ws = ws
        self.args = args
        self.stt = stt
        self.names = Names(args.dialect)
        self.ids = 0
        self.audio = bytearray()
        self.items = []  # ("user_audio", pcm) | ("text", role, text) | ("assistant", text)
        self.response = None  # the running response task
        self.session = {"id": "sess_fake", "model": "fake-talker", "voice": "samantha"}

    def new_id(self, prefix):
        self.ids += 1
        return f"{prefix}_{self.ids:04d}"

    async def send(self, message):
        message.setdefault("event_id", self.new_id("event"))
        await self.ws.send(json.dumps(message))

    async def run(self):
        await self.send({"type": "session.created", "session": self.session})
        async for raw in self.ws:
            try:
                m = json.loads(raw)
            except json.JSONDecodeError:
                await self.error("invalid JSON")
                continue
            await self.handle(m)
        if self.response:
            self.response.cancel()

    async def error(self, message, code="invalid_request_error"):
        log(f"error: {message}")
        await self.send({"type": "error", "error": {"type": "invalid_request_error", "code": code, "message": message}})

    async def handle(self, m):
        kind = m.get("type")
        if kind != "input_audio_buffer.append":
            log(f"<- {kind}")
        if kind == "session.update":
            session = m.get("session", {})
            if self.args.dialect == "ga" and session.get("type") != "realtime":
                await self.error("session.type must be 'realtime'")
                return
            self.session.update(session)
            await self.send({"type": "session.updated", "session": self.session})
        elif kind == "input_audio_buffer.append":
            self.audio += base64.b64decode(m.get("audio", ""))
        elif kind == "input_audio_buffer.clear":
            self.audio = bytearray()
            await self.send({"type": "input_audio_buffer.cleared"})
        elif kind == "input_audio_buffer.commit":
            item_id = self.new_id("item")
            self.items.append(("user_audio", bytes(self.audio)))
            log(f"committed {len(self.audio) / 2 / RATE:.2f}s of audio")
            self.audio = bytearray()
            await self.send({"type": "input_audio_buffer.committed", "item_id": item_id})
            # Our talker's timing extension, so the conductor's report can be tested.
            await self.send({"type": "x.talker.timing", "stage": "commit_prefill", "secs": 0.0,
                             "audio_secs": round(len(self.items[-1][1]) / 2 / RATE, 3), "item_id": item_id})
            await self.send({"type": "conversation.item.created",
                             "item": {"id": item_id, "type": "message", "role": "user",
                                      "content": [{"type": "input_audio"}]}})
        elif kind == "conversation.item.create":
            item = m.get("item", {})
            text = " ".join(c.get("text", "") for c in item.get("content", []) if c.get("type") in ("input_text", "text"))
            role = item.get("role", "user")
            self.items.append(("text", role, text))
            item_id = item.get("id") or self.new_id("item")
            await self.send({"type": "conversation.item.created", "item": dict(item, id=item_id)})
        elif kind == "conversation.item.truncate":
            await self.send({"type": "conversation.item.truncated", "item_id": m.get("item_id"),
                             "content_index": m.get("content_index", 0), "audio_end_ms": m.get("audio_end_ms")})
        elif kind == "response.create":
            if self.response and not self.response.done():
                await self.error("Conversation already has an active response", "conversation_already_has_active_response")
                return
            self.response = asyncio.create_task(self.respond())
        elif kind == "response.cancel":
            if self.response and not self.response.done():
                self.response.cancel()
            else:
                await self.error("Cancellation failed: no active response found", "response_cancel_not_active")
        else:
            await self.error(f"unsupported event type {kind!r}")

    async def reply_text(self):
        for item in reversed(self.items):
            if item[0] == "assistant":
                break
            if item[0] == "text" and "[from the agent]" in item[2]:
                return relay_note(item[2])
            if item[0] == "text":
                return choose_reply(item[2])
            if item[0] == "user_audio":
                heard = ""
                if self.stt is not None and item[1]:
                    import soxr

                    pcm24 = np.frombuffer(item[1], dtype=np.int16)
                    pcm16 = soxr.resample(pcm24, RATE, 16000).astype(np.int16).tobytes()
                    started = time.time()
                    heard = await self.stt.transcribe(pcm16)
                    log(f"heard {heard!r} ({time.time() - started:.2f}s)")
                return choose_reply(heard) if self.stt is not None else self.args.canned
        return DEFAULT_REPLY

    async def respond(self):
        rid, item_id = self.new_id("resp"), self.new_id("item")
        await self.send({"type": "response.created", "response": {"id": rid, "status": "in_progress", "output": []}})
        status, said = "completed", []
        try:
            started = time.time()
            text = await self.reply_text()
            # Sentence by sentence, like a streaming TTS: the first audio does
            # not wait for the whole reply to be synthesized.
            sentences = [x for x in re.split(r"(?<=[.!?])\s+", text) if x] or [text]
            loop = asyncio.get_running_loop()
            next_pcm = loop.run_in_executor(None, synthesize, sentences[0])
            first = True
            for n, sentence in enumerate(sentences):
                pcm = await next_pcm
                if n + 1 < len(sentences):
                    next_pcm = loop.run_in_executor(None, synthesize, sentences[n + 1])
                if first:
                    await asyncio.sleep(max(0.0, self.args.first_audio_delay - (time.time() - started)))
                    await self.send({"type": "response.output_item.added", "response_id": rid, "output_index": 0,
                                     "item": {"id": item_id, "type": "message", "role": "assistant"}})
                    first = False
                words = sentence.split()
                spoken = []
                # 100 ms of audio per delta by default; --chunk-secs 0.48 sends whole chunks as
                # MiniCPM-o does (12 speech tokens of 40 ms), and --speed below 1 falls behind real time.
                chunk_secs = getattr(self.args, "chunk_secs", 0.1)
                chunk = int(RATE * chunk_secs) * 2
                chunks = max(1, (len(pcm) + chunk - 1) // chunk)
                for i in range(chunks):
                    await self.send({"type": self.names.audio_delta, "response_id": rid, "item_id": item_id,
                                     "output_index": 0, "content_index": 0,
                                     "delta": base64.b64encode(pcm[i * chunk:(i + 1) * chunk]).decode()})
                    upto = round(len(words) * (i + 1) / chunks)
                    if upto > len(spoken):
                        delta = (" " if said or spoken else "") + " ".join(words[len(spoken):upto])
                        spoken += words[len(spoken):upto]
                        await self.send({"type": self.names.transcript_delta, "response_id": rid,
                                         "item_id": item_id, "output_index": 0, "content_index": 0,
                                         "delta": delta})
                    await asyncio.sleep(chunk_secs / self.args.speed)
                said += spoken
            await self.send({"type": self.names.audio_done, "response_id": rid, "item_id": item_id})
            await self.send({"type": self.names.transcript_done, "response_id": rid, "item_id": item_id,
                             "transcript": text})
        except asyncio.CancelledError:
            status = "cancelled"
        self.items.append(("assistant", " ".join(said)))
        log(f"response {rid} {status}: {' '.join(said)!r}")
        from websockets.exceptions import ConnectionClosed

        with contextlib.suppress(ConnectionClosed):
            await self.send({"type": "response.done", "response": {"id": rid, "status": status, "output": [
                {"id": item_id, "type": "message", "role": "assistant",
                 "content": [{"type": "output_audio", "transcript": " ".join(said)}]}]}})


async def serve(args):
    from websockets.asyncio.server import serve as ws_serve

    stt = None
    if args.hear != "none":
        sys.path.insert(0, str(Path(__file__).parent))
        from stt import make_stt

        stt = make_stt(args.hear, args.hear_model)
        await stt.warm()
        log(f"hearing with {stt.name}")

    async def handler(ws):
        log("client connected")
        try:
            await Session(ws, args, stt).run()
        finally:
            log("client disconnected")

    async with ws_serve(handler, "127.0.0.1", args.port, max_size=None) as server:
        port = server.sockets[0].getsockname()[1]
        log(f"listening on ws://127.0.0.1:{port} ({args.dialect} dialect)")
        if args.port_file:
            Path(args.port_file).write_text(str(port))
        await asyncio.Future()


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--port", type=int, default=8770, help="0 for a free port")
    ap.add_argument("--port-file", help="write the port here once listening")
    ap.add_argument("--dialect", choices=["subset", "ga"], default="subset")
    ap.add_argument("--hear", default="local:tiny",
                    help="how the fake hears committed audio: local[:model], an STT URL, or none (default %(default)s)")
    ap.add_argument("--hear-model", help="model field for an STT URL (or local model name)")
    ap.add_argument("--canned", default="Let me check that for you.", help="the reply when --hear none")
    ap.add_argument("--speed", type=float, default=4.0, help="audio streamed this many times faster than real time")
    ap.add_argument("--chunk-secs", type=float, default=0.1,
                    help="seconds of audio per delta (0.48: MiniCPM-o's chunks)")
    ap.add_argument("--first-audio-delay", type=float, default=0.3, help="simulated model latency, seconds")
    args = ap.parse_args()
    try:
        asyncio.run(serve(args))
    except KeyboardInterrupt:
        pass


if __name__ == "__main__":
    main()
