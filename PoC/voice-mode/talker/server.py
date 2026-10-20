# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Talker server: a speech-to-speech model behind the OpenAI Realtime subset.

See ../conductor-design.md ("Realtime subset the talker servers implement").
The conductor does turn detection; this server only reacts to
`input_audio_buffer.commit` and `response.create`.

    python server.py --backend lfm-mlx --port 8770          # local (Mac)
    python server.py --backend minicpm --port 8770          # gpu (CUDA)

Each connection is its own conversation. The model runs one thing at a time
(requests from different connections queue), and switching between
connections swaps their saved model state (KV caches) in and out.
"""

from __future__ import annotations

import argparse
import asyncio
import base64
import concurrent.futures
import json
import logging
import os
import resource
import sys
import threading
import time
import uuid
from dataclasses import dataclass, field

import numpy as np
from websockets.asyncio.server import ServerConnection, serve
from websockets.exceptions import ConnectionClosed

log = logging.getLogger("talker")
SAMPLE_RATE = 24000


def new_id(prefix: str) -> str:
    return f"{prefix}_{uuid.uuid4().hex[:20]}"


def load_backend(args):
    if args.backend == "lfm-mlx":
        from lfm_mlx import LfmTalker

        hint = os.environ.get("TALKER_TURN_HINT")  # "" disables it
        return LfmTalker(args.model or "mlx-community/LFM2.5-Audio-1.5B-8bit", turn_hint=hint)
    if args.backend == "minicpm":
        from minicpm import MiniCpmTalker

        return MiniCpmTalker(args.model or "openbmb/MiniCPM-o-4_5", voice_ref=args.voice_ref)
    raise SystemExit(f"unknown backend {args.backend}")


@dataclass
class Item:
    """One conversation item, kept so the backend can be rebuilt (e.g. after
    the instructions change) by replaying the conversation."""

    id: str
    role: str
    kind: str  # "audio" | "text"
    text: str = ""
    pcm: np.ndarray | None = None


@dataclass
class Session:
    id: str = field(default_factory=lambda: new_id("sess"))
    instructions: str = ""
    voice: str = "default"
    items: list[Item] = field(default_factory=list)
    audio_buffer: list[np.ndarray] = field(default_factory=list)
    dirty: bool = True  # backend must be reset + replayed before next use
    closed: bool = False

    def describe(self) -> dict:
        return {
            "id": self.id,
            "object": "realtime.session",
            "model": MODEL_NAME,
            "modalities": ["audio", "text"],
            "instructions": self.instructions,
            "voice": self.voice,
            "input_audio_format": "pcm16",
            "output_audio_format": "pcm16",
            "turn_detection": None,
            "input_audio_transcription": None,
        }


MODEL_NAME = "talker"


class Talker:
    """Owns the model; every model call runs on one worker thread."""

    def __init__(self, args):
        self.pool = concurrent.futures.ThreadPoolExecutor(max_workers=1, thread_name_prefix="model")
        self.backend = self.pool.submit(load_backend, args).result()
        global MODEL_NAME
        MODEL_NAME = self.backend.name
        self.owner: Session | None = None
        self.last_used = time.monotonic()
        self.parked: dict[str, object] = {}

    def forget(self, session: Session) -> None:
        """(worker thread) A client left: drop its parked state."""
        session.closed = True
        self.parked.pop(session.id, None)

    async def run(self, fn, *a):
        self.last_used = time.monotonic()
        try:
            return await asyncio.get_running_loop().run_in_executor(self.pool, fn, *a)
        finally:
            self.last_used = time.monotonic()

    async def keep_warm(self, every: float) -> None:
        """While idle, exercise the model so its memory stays resident."""
        if not hasattr(self.backend, "keep_warm") or every <= 0:
            return
        while True:
            await asyncio.sleep(every)
            if time.monotonic() - self.last_used >= every:
                t0 = time.monotonic()
                await self.run(self.backend.keep_warm)
                dt = time.monotonic() - t0
                if dt > 1.0:
                    log.info("keep-warm took %.2fs (memory was paged out)", dt)

    def _sync(self, session: Session) -> None:
        """(worker thread) Make the backend hold exactly `session`'s conversation.

        Several clients may be connected; the backend holds one conversation
        at a time and parks the others' state (KV caches) in memory, or
        rebuilds a conversation by replaying its items when it has none.
        """
        if self.owner is session and not session.dirty:
            return
        if self.owner is not None and self.owner is not session and not self.owner.closed:
            self.parked[self.owner.id] = self.backend.save_state()
        state = self.parked.pop(session.id, None)
        if state is not None and not session.dirty:
            self.backend.load_state(state)
            self.owner = session
            return
        t0 = time.monotonic()
        self.backend.reset(session.instructions)
        for it in session.items:
            if it.kind == "audio":
                self.backend.add_user_audio(it.pcm)
            else:
                self.backend.add_text(it.role, it.text)
        session.dirty = False
        self.owner = session
        log.info("conversation rebuilt (%d items) in %.2fs", len(session.items), time.monotonic() - t0)

    def add_item(self, session: Session, item: Item) -> None:
        """(worker thread)"""
        if self.owner is not session or session.dirty:
            self._sync(session)  # replays the item too
            return
        if item.kind == "audio":
            self.backend.add_user_audio(item.pcm)
        else:
            self.backend.add_text(item.role, item.text)

    def generate(self, session: Session, cancel: threading.Event, emit) -> tuple[str, bool]:
        """(worker thread) Run one reply, calling emit(kind, value) per chunk."""
        self._sync(session)
        text = ""
        for kind, value in self.backend.generate(cancel.is_set):
            if cancel.is_set():
                break
            if kind == "text":
                text += value
            emit(kind, value)
        cancelled = cancel.is_set()
        session.items.append(Item(new_id("item"), "assistant", "text", text=text))
        return text, cancelled


class Connection:
    def __init__(self, talker: Talker, ws: ServerConnection):
        self.talker = talker
        self.ws = ws
        self.session = Session()
        self.response_task: asyncio.Task | None = None
        self.cancel = threading.Event()
        self.last_item_id: str | None = None
        # Item work (prefill) is queued in order behind the model thread; a
        # response waits for it.
        self.pending: list[asyncio.Future] = []

    async def send(self, event: dict) -> None:
        event.setdefault("event_id", new_id("event"))
        try:
            await self.ws.send(json.dumps(event))
        except ConnectionClosed:
            pass

    async def error(self, message: str, code: str = "invalid_request_error", event_id=None) -> None:
        await self.send(
            {
                "type": "error",
                "error": {"type": "invalid_request_error", "code": code, "message": message, "event_id": event_id},
            }
        )

    async def serve(self) -> None:
        log.info("client connected %s", self.ws.remote_address)
        await self.send({"type": "session.created", "session": self.session.describe()})
        try:
            async for raw in self.ws:
                try:
                    ev = json.loads(raw)
                except json.JSONDecodeError:
                    await self.error("invalid JSON")
                    continue
                handler = getattr(self, "on_" + ev.get("type", "").replace(".", "_"), None)
                if handler is None:
                    await self.error(f"unsupported event type {ev.get('type')!r}", "unsupported_event", ev.get("event_id"))
                    continue
                await handler(ev)
        except ConnectionClosed:
            pass
        finally:
            self.cancel.set()
            await self.talker.run(self.talker.forget, self.session)
            log.info("client disconnected")

    # ---- client events ------------------------------------------------------

    async def on_session_update(self, ev):
        s = ev.get("session", {})
        if "instructions" in s and s["instructions"] != self.session.instructions:
            self.session.instructions = s["instructions"] or ""
            self.session.dirty = True
        if s.get("voice"):
            self.session.voice = s["voice"]
        if s.get("turn_detection"):
            log.warning("turn_detection %r ignored: the conductor detects turns", s["turn_detection"])
        await self.send({"type": "session.updated", "session": self.session.describe()})

    async def on_input_audio_buffer_append(self, ev):
        try:
            pcm = np.frombuffer(base64.b64decode(ev.get("audio", "")), dtype="<i2")
        except Exception:
            await self.error("audio must be base64 PCM16", event_id=ev.get("event_id"))
            return
        self.session.audio_buffer.append(pcm)

    async def on_input_audio_buffer_clear(self, ev):
        self.session.audio_buffer.clear()
        await self.send({"type": "input_audio_buffer.cleared"})

    async def on_input_audio_buffer_commit(self, ev):
        buf = self.session.audio_buffer
        n = sum(len(b) for b in buf)
        if n < SAMPLE_RATE // 10:
            await self.error(
                f"buffer too small: {n / SAMPLE_RATE * 1000:.0f} ms (need >= 100 ms)",
                "input_audio_buffer_commit_empty",
                ev.get("event_id"),
            )
            return
        pcm = np.concatenate(buf).astype(np.float32) / 32768.0
        buf.clear()
        item = Item(new_id("item"), "user", "audio", pcm=pcm)
        await self.send(
            {"type": "input_audio_buffer.committed", "previous_item_id": self.last_item_id, "item_id": item.id}
        )
        await self._add_item(item, [{"type": "input_audio", "transcript": None}])

    async def on_conversation_item_create(self, ev):
        it = ev.get("item", {})
        role = it.get("role", "user")
        if it.get("type", "message") != "message" or role not in ("user", "system", "assistant"):
            await self.error("only message items with role user/system/assistant", event_id=ev.get("event_id"))
            return
        texts = [c.get("text", "") for c in it.get("content", []) if c.get("type") in ("input_text", "text", "output_text")]
        if not texts:
            await self.error("message needs input_text content", event_id=ev.get("event_id"))
            return
        item = Item(it.get("id") or new_id("item"), role, "text", text="\n".join(texts))
        await self._add_item(item, it.get("content", []))

    async def _add_item(self, item: Item, content: list) -> None:
        self.session.items.append(item)
        prev, self.last_item_id = self.last_item_id, item.id
        t0 = time.monotonic()
        fut = asyncio.ensure_future(self.talker.run(self.talker.add_item, self.session, item))
        fut.add_done_callback(
            lambda f: log.info("item %s (%s %s) prefilled in %.2fs", item.id, item.role, item.kind, time.monotonic() - t0)
        )
        self.pending.append(fut)
        await self.send(
            {
                "type": "conversation.item.created",
                "previous_item_id": prev,
                "item": {"id": item.id, "object": "realtime.item", "type": "message", "role": item.role,
                         "status": "completed", "content": content},
            }
        )

    async def on_response_create(self, ev):
        if self.response_task and not self.response_task.done():
            await self.error("conversation already has an active response",
                             "conversation_already_has_active_response", ev.get("event_id"))
            return
        extra = (ev.get("response") or {}).get("instructions")
        if extra:
            # Per-response instructions become a system note in the conversation.
            await self._add_item(Item(new_id("item"), "system", "text", text=extra),
                                 [{"type": "input_text", "text": extra}])
        self.cancel = threading.Event()
        self.response_task = asyncio.create_task(self._respond(self.cancel))

    async def on_response_cancel(self, ev):
        if not self.response_task or self.response_task.done():
            await self.error("no active response", "response_cancel_not_active", ev.get("event_id"))
            return
        log.info("response.cancel")
        self.cancel.set()

    # ---- the reply ------------------------------------------------------------

    async def _respond(self, cancel: threading.Event) -> None:
        loop = asyncio.get_running_loop()
        rid, iid = new_id("resp"), new_id("item")
        base = {"response_id": rid, "item_id": iid, "output_index": 0, "content_index": 0}
        await self.send({"type": "response.created",
                         "response": {"id": rid, "object": "realtime.response", "status": "in_progress", "output": []}})
        item = {"id": iid, "object": "realtime.item", "type": "message", "role": "assistant", "status": "in_progress",
                "content": []}
        await self.send({"type": "response.output_item.added", "response_id": rid, "output_index": 0, "item": item})
        await self.send({"type": "conversation.item.created", "previous_item_id": self.last_item_id, "item": item})
        self.last_item_id = iid
        await self.send({"type": "response.content_part.added", **base,
                         "part": {"type": "audio", "transcript": ""}})
        queue: asyncio.Queue = asyncio.Queue()
        t0 = time.monotonic()
        stats = {"first_text": None, "first_audio": None, "audio_s": 0.0}

        def emit(kind, value):
            loop.call_soon_threadsafe(queue.put_nowait, (kind, value))

        async def pump():
            while True:
                kind, value = await queue.get()
                if kind is None:
                    return
                if cancel.is_set():
                    continue  # drop what is still queued after a cancel
                if kind == "text":
                    stats["first_text"] = stats["first_text"] or time.monotonic() - t0
                    await self.send({"type": "response.audio_transcript.delta", **base, "delta": value})
                else:
                    stats["first_audio"] = stats["first_audio"] or time.monotonic() - t0
                    pcm16 = (np.clip(value, -1.0, 1.0) * 32767).astype("<i2")
                    stats["audio_s"] += len(pcm16) / SAMPLE_RATE
                    await self.send({"type": "response.audio.delta", **base,
                                     "delta": base64.b64encode(pcm16.tobytes()).decode()})

        pumper = asyncio.create_task(pump())
        status, details, text = "completed", None, ""
        try:
            if self.pending:
                await asyncio.gather(*self.pending)
                self.pending.clear()
            text, cancelled = await self.talker.run(self.talker.generate, self.session, cancel, emit)
            if cancelled:
                status, details = "cancelled", {"type": "cancelled", "reason": "client_cancelled"}
        except Exception as e:  # noqa: BLE001
            log.exception("generation failed")
            status, details = "failed", {"type": "failed", "error": {"message": str(e)}}
        finally:
            queue.put_nowait((None, None))
            await pumper
        total = time.monotonic() - t0
        log.info(
            "response %s %s: first text %s, first audio %s, done %.2fs, audio %.2fs, rss %.0f MB :: %r",
            rid, status,
            f"{stats['first_text']:.2f}s" if stats["first_text"] else "-",
            f"{stats['first_audio']:.2f}s" if stats["first_audio"] else "-",
            total, stats["audio_s"], max_rss_mb(), text,
        )
        await self.send({"type": "response.audio.done", **base})
        await self.send({"type": "response.audio_transcript.done", **base, "transcript": text})
        part = {"type": "audio", "transcript": text}
        await self.send({"type": "response.content_part.done", **base, "part": part})
        item = {**item, "status": "completed" if status == "completed" else "incomplete", "content": [part]}
        await self.send({"type": "response.output_item.done", "response_id": rid, "output_index": 0, "item": item})
        await self.send({"type": "response.done",
                         "response": {"id": rid, "object": "realtime.response", "status": status,
                                      "status_details": details, "output": [item],
                                      "usage": None}})


def max_rss_mb() -> float:
    r = resource.getrusage(resource.RUSAGE_SELF).ru_maxrss
    return r / 1e6 if sys.platform == "darwin" else r / 1e3


async def main_async(args) -> None:
    talker = Talker(args)
    log.info("model ready (%s), rss %.0f MB", talker.backend.name, max_rss_mb())
    warm_task = asyncio.create_task(talker.keep_warm(args.keep_warm))  # noqa: F841

    async def handler(ws: ServerConnection):
        await Connection(talker, ws).serve()

    async with serve(handler, args.host, args.port, max_size=16 * 1024 * 1024, ping_interval=20, ping_timeout=60):
        log.info("listening on ws://%s:%d (any path, e.g. /v1/realtime)", args.host, args.port)
        await asyncio.Future()


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--backend", default=os.environ.get("TALKER_BACKEND", "lfm-mlx"),
                    choices=["lfm-mlx", "minicpm"])
    ap.add_argument("--model", default=os.environ.get("TALKER_MODEL"))
    ap.add_argument("--voice-ref", default=os.environ.get("TALKER_VOICE_REF"),
                    help="minicpm: reference WAV for the voice (default: the model's English assistant voice)")
    ap.add_argument("--keep-warm", type=float, default=float(os.environ.get("TALKER_KEEP_WARM", "2")),
                    help="seconds of idleness between keep-warm passes (lfm-mlx; 0 disables)")
    ap.add_argument("--host", default=os.environ.get("TALKER_HOST", "127.0.0.1"))
    ap.add_argument("--port", type=int, default=int(os.environ.get("TALKER_PORT", "8770")))
    args = ap.parse_args()
    logging.basicConfig(level=logging.INFO, format="%(asctime)s %(name)s %(levelname)s %(message)s")
    for noisy in ("websockets", "httpx", "huggingface_hub"):
        logging.getLogger(noisy).setLevel(logging.WARNING)
    nice = int(os.environ.get("TALKER_NICE", "0"))
    if nice:
        try:
            os.nice(nice)  # negative values need CAP_SYS_NICE (docker --cap-add SYS_NICE)
            log.info("nice %d", os.nice(0))
        except OSError as e:
            log.warning("could not renice to %d: %s", nice, e)
    asyncio.run(main_async(args))


if __name__ == "__main__":
    main()
