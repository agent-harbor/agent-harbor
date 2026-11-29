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

Extensions (see README.md): `session.x_prefill` ("incremental": prefill the
user's audio in chunks while it arrives, the default; "commit": all of it at
input_audio_buffer.commit), `session.x_text_decoding` ("sample": the
model's own text sampling, the default; "greedy": the most likely text
token at every step, for a backend that implements it), `x.talker.timing`
server events with the duration of each prefill/generation stage, and the client count: `x_clients`
in the session object, `x.talker.clients` events whenever another client
connects or leaves, and `GET /health` (plain HTTP on the same port, no
WebSocket). A latency measurement is only valid while it is the one client,
because the model serves the connections one job at a time.

Replies start at their first sound: the leading silence the model generates
is dropped before it is sent (onset.py; `--trim-rms 0` disables it), and an
`x.talker.timing` `leading_silence_trimmed` event says how much. The trim
shortens the first chunk, so the first audio delta is held until it carries
at least `first_delta_min_secs` of audio after the trim (onset.py,
`FirstDeltaBuffer`; by default the backend's own first chunk length,
`first_chunk_secs`, and off for a backend without one), and a backend that
can size its next chunk is told how much is missing (minicpm.py,
`ChunkSchedule`). An `x.talker.timing` `first_delta_audio` event says how
long the first delta was. GET /health
also reports the settings the talker runs with and when it started, so a
measurement can say which deploy it used, and the GPU memory the backend's
allocator holds (`gpu_memory`).

A conversation's GPU state is released when its client leaves, and at once
when one of its jobs runs out of GPU memory (an `x.talker.timing`
`gpu_state_released` event before the failed reply's response.done). See
`Talker.job` and `Talker.forget`: a failed job's traceback would otherwise
keep the half-built KV cache and the activations alive until a full garbage
collection, which in this process is rare.
"""

from __future__ import annotations

import argparse
import asyncio
import base64
import concurrent.futures
import hashlib
import http
import inspect
import json
import logging
import os
import resource
import sys
import threading
import time
import traceback
import uuid
from dataclasses import dataclass, field

import numpy as np
from websockets.asyncio.server import ServerConnection, serve
from websockets.exceptions import ConnectionClosed
from websockets.http11 import Request, Response

from onset import FirstDeltaBuffer, LeadingSilenceTrimmer, TrimSettings

log = logging.getLogger("talker")
SAMPLE_RATE = 24000
# Incremental prefill waits for this much audio past a chunk's end (the
# resampler's filter must see real samples, not padding, around it).
STREAM_MARGIN = 240


def new_id(prefix: str) -> str:
    return f"{prefix}_{uuid.uuid4().hex[:20]}"


def trim_settings(args) -> TrimSettings:
    """The leading-silence trim from the command line (an argparse namespace
    without the options, as the tests pass, gets the defaults)."""
    d = TrimSettings()
    return TrimSettings(rms=getattr(args, "trim_rms", d.rms), lookback=getattr(args, "trim_lookback", d.lookback),
                        max_trim=getattr(args, "trim_max", d.max_trim))


def first_delta_min(args, backend_settings: dict) -> tuple[float, str]:
    """The least audio, in seconds, the first delta of a reply carries after
    the leading-silence trim, and where the value came from: the command
    line (`--first-delta-min`, TALKER_FIRST_DELTA_MIN; 0 disables the
    buffer), else the backend's first chunk length (`first_chunk_secs` in
    its settings(): the first chunk is then as long after the trim as the
    backend's setting says it is before), else 0 (a backend that names no
    first chunk, such as lfm_mlx.py, keeps sending each chunk as it comes).
    An argparse namespace without the option, as the tests pass, gets the
    default."""
    explicit = getattr(args, "first_delta_min", None)
    if explicit is not None:
        if explicit < 0:
            raise ValueError(f"--first-delta-min must be >= 0, not {explicit}")
        return float(explicit), "option"
    secs = backend_settings.get("first_chunk_secs")
    if isinstance(secs, (int, float)) and secs > 0:
        return float(secs), "first_chunk_secs"
    return 0.0, "off"


def takes_first_delta_missing(backend) -> bool:
    """Whether the backend's generate() accepts `first_delta_missing` (a
    callable returning the seconds of audio the first delta still lacks), so
    that it can size the chunk it makes next. Looked up on the class, as
    settings() is; a backend without the parameter is never passed it."""
    fn = getattr(type(backend), "generate", None)
    try:
        return fn is not None and "first_delta_missing" in inspect.signature(fn).parameters
    except (TypeError, ValueError):
        return False


def source_digest() -> dict:
    """sha256 (first 12 hex digits) of this server's Python sources: with the
    start time, it identifies a deploy."""
    here = os.path.dirname(os.path.abspath(__file__))
    out = {}
    for name in ("server.py", "onset.py", "minicpm.py", "lfm_mlx.py"):  # the container has the first three
        path = os.path.join(here, name)
        if os.path.exists(path):
            with open(path, "rb") as f:
                out[name] = hashlib.sha256(f.read()).hexdigest()[:12]
    return out


def is_oom(e: BaseException) -> bool:
    """CUDA ran out of memory (torch.OutOfMemoryError, also reachable as
    torch.cuda.OutOfMemoryError; matched by name so that this module does not
    import torch)."""
    return type(e).__name__ == "OutOfMemoryError"


def drop_frames(e: BaseException) -> None:
    """Clear the local variables of every finished frame in the tracebacks of
    `e` and of the exceptions chained to it (traceback.clear_frames,
    https://docs.python.org/3/library/traceback.html#traceback.clear_frames;
    frames still executing are skipped).

    Why: a traceback keeps every frame the exception unwound through, and a
    model forward pass that ran out of memory has its activations and the KV
    cache it was building in those frames' locals. The exception itself then
    lives on in reference cycles (the futures that carried it to the event
    loop, the failed reply's coroutine frame), which only a full collection
    frees; until one ran, the next conversation found the GPU full (VMP-M2:
    15 bench runs recovered and replayed after an 8000-token run's OOM). The
    traceback's line numbers, all that logging needs, survive the clearing."""
    stack, seen = [e], set()
    while stack:
        x = stack.pop()
        if x is None or id(x) in seen:
            continue
        seen.add(id(x))
        traceback.clear_frames(x.__traceback__)
        stack += [x.__cause__, x.__context__]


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
class Utterance:
    """The user audio being appended (input_audio_buffer) until its commit or
    clear. The event loop appends frames; with incremental prefill the model
    thread prefills its complete chunks meanwhile (reading `frames`)."""

    id: str = field(default_factory=lambda: new_id("item"))  # the item id it gets at commit
    frames: list[np.ndarray] = field(default_factory=list)  # PCM16 24 kHz
    samples: int = 0
    fed_at: int = 0  # samples available when the last chunk job was queued
    job_queued: bool = False
    jobs: int = 0  # chunk jobs queued so far
    cleared: bool = False  # input_audio_buffer.clear dropped it
    snapshot: object = None  # backend rollback point before its first chunk (model thread)

    def pcm(self) -> np.ndarray:
        frames = list(self.frames)  # the event loop may append meanwhile
        return np.concatenate(frames).astype(np.float32) / 32768.0 if frames else np.zeros(0, np.float32)


PREFILL_MODES = ("incremental", "commit")
# session.x_text_decoding. "sample" is the default and what every backend
# did before the setting existed; a backend lists the values it implements
# in its `text_decodings` class attribute (minicpm.py, TEXT_DECODINGS, which
# also records what greedy changes in the model), and one without it
# implements "sample" only.
TEXT_DECODINGS = ("sample", "greedy")
DEFAULT_TEXT_DECODING = "sample"


def backend_text_decodings(backend) -> tuple[str, ...]:
    """The x_text_decoding values `backend` implements (looked up on the
    class, as settings() is: a test double may fail on any attribute)."""
    return tuple(getattr(type(backend), "text_decodings", (DEFAULT_TEXT_DECODING,)))


@dataclass
class Session:
    id: str = field(default_factory=lambda: new_id("sess"))
    instructions: str = ""
    voice: str = "default"
    prefill: str = "incremental"
    text_decoding: str = DEFAULT_TEXT_DECODING  # session.x_text_decoding
    # Items in the order the model saw them; only the model thread changes it.
    items: list[Item] = field(default_factory=list)
    utt: Utterance | None = None  # input_audio_buffer (event loop)
    # Model thread: the utterance whose first chunks are in the model's
    # state, and text items held back until it is committed or cleared.
    model_utt: Utterance | None = None
    deferred: list[Item] = field(default_factory=list)
    # Model thread -> event loop: x.talker.timing events waiting to be sent.
    outbox: list[dict] = field(default_factory=list)
    dirty: bool = True  # backend must be reset + replayed before next use
    closed: bool = False
    oom: bool = False  # one of its jobs ran out of GPU memory (its client's exit frees the allocator cache)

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
            "x_prefill": self.prefill,
            "x_text_decoding": self.text_decoding,
        }


MODEL_NAME = "talker"


def timing(stage: str, secs: float, **extra) -> dict:
    """An x.talker.timing event: a duration measured on the server (clocks of
    different hosts can't be compared, so only durations go on the wire)."""
    ev = {"type": "x.talker.timing", "stage": stage, "secs": round(secs, 4)}
    ev.update({k: (round(v, 4) if isinstance(v, float) else v) for k, v in extra.items() if v is not None})
    return ev


class Talker:
    """Owns the model; every model call runs on one worker thread, so jobs
    run one at a time in the order they were queued."""

    def __init__(self, args):
        self.pool = concurrent.futures.ThreadPoolExecutor(max_workers=1, thread_name_prefix="model")
        self.backend = self.pool.submit(load_backend, args).result()
        global MODEL_NAME
        MODEL_NAME = self.backend.name
        self.trim = trim_settings(args)
        self.started = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())
        self.sources = source_digest()
        # Read once, here: GET /health must not touch the model. Looked up on
        # the class, as a backend without settings() is a plain object.
        settings = getattr(type(self.backend), "settings", None)
        self.backend_settings = settings(self.backend) if settings else {}
        self.text_decodings = backend_text_decodings(self.backend)
        self.first_delta_min, self.first_delta_source = first_delta_min(args, self.backend_settings)
        self.backend_sizes_chunks = takes_first_delta_missing(self.backend)
        self.owner: Session | None = None
        # The model holds conversation state (its own, or what a failed
        # reset or a finished session left in it) until it is released.
        self.holding = False
        self.last_used = time.monotonic()
        self.parked: dict[str, tuple[Session, object]] = {}
        # Open client connections (event loop only). Their number goes out as
        # session.x_clients, x.talker.clients and GET /health, so that a
        # latency bench can tell that another client shared the model.
        self.connections: set[Connection] = set()

    def health(self) -> dict:
        """What GET /health reports: the backend, how many clients are
        connected, the deploy (start time, sources, settings), the GPU memory
        its allocator holds, whether a conversation's state is in the model
        (or parked), and the text decoding: the default, the values the
        backend implements, and how many open sessions use each."""
        in_use = {mode: 0 for mode in self.text_decodings}
        for conn in self.connections:
            in_use[conn.session.text_decoding] = in_use.get(conn.session.text_decoding, 0) + 1
        return {"status": "ok", "model": self.backend.name, "clients": len(self.connections),
                "started": self.started, "sources": self.sources,
                "settings": dict(self.backend_settings, trim=self.trim.as_dict(),
                                 first_delta_min_secs=self.first_delta_min,
                                 first_delta_min_source=self.first_delta_source),
                "gpu_memory": self.memory(),
                "conversations": {"held": self.holding, "parked": len(self.parked)},
                "text_decoding": {"default": DEFAULT_TEXT_DECODING, "supported": list(self.text_decodings),
                                  "sessions": in_use}}

    def _method(self, name: str):
        """The backend's optional method `name`, bound, or None. Looked up on
        the class, as settings() is: a backend without it may be a plain
        object (or a test double that fails on any attribute)."""
        fn = getattr(type(self.backend), name, None)
        return None if fn is None else fn.__get__(self.backend)

    def memory(self) -> dict | None:
        """The backend's GPU memory in bytes ({"allocated", "reserved",
        "peak_allocated"}: torch.cuda's counters), or None for a backend
        without a GPU allocator. Reading the counters does not touch the
        model, so any thread may ask."""
        fn = self._method("memory")
        try:
            return fn() if fn else None
        except Exception as e:  # noqa: BLE001  (a health check must answer)
            return {"error": str(e)}

    async def client_count_changed(self, changed: Connection) -> None:
        """Tell every other open connection how many clients there are now."""
        n = len(self.connections)
        for conn in list(self.connections):
            if conn is not changed:
                await conn.send({"type": "x.talker.clients", "clients": n})

    def forget(self, session: Session) -> None:
        """(worker thread) A client left: drop everything of its conversation
        on the GPU (its parked state, or the model's own state when the model
        holds it). After a session that ran out of memory the allocator's
        cache is emptied too; after a normal one it is kept, so the next
        session starts exactly as it did before the release existed (it
        resets the model either way)."""
        session.closed = True
        self._release(session, free=session.oom)

    def _release(self, session: Session, free: bool) -> None:
        """(worker thread) Drop `session`'s GPU state: its parked state, its
        rollback snapshot, and the model's conversation state (KV caches)
        unless the model holds another session's. The session is rebuilt
        from its items if it is used again. `free`: then also collect
        garbage and empty the allocator's cache (backend.free_memory)."""
        self.parked.pop(session.id, None)
        if self.holding and (self.owner is session or self.owner is None):
            # With no owner the model holds nobody's live conversation, only
            # what a failed reset or a finished session left in it.
            release = self._method("release")
            if release is not None:
                release()
            self.holding = False
            self.owner = None
        session.dirty = True
        for utt in (session.model_utt, session.utt):
            if utt is not None:
                utt.snapshot = None
        session.model_utt = None
        free_memory = self._method("free_memory") if free else None
        if free_memory is not None:
            free_memory()

    async def run(self, fn, *a):
        self.last_used = time.monotonic()
        try:
            return await asyncio.get_running_loop().run_in_executor(self.pool, fn, *a)
        finally:
            self.last_used = time.monotonic()

    async def job(self, session: Session, name: str, fn, *a, item_id=None):
        """Run fn on the model thread; reports how long it waited for it.

        A job that fails leaves the model thread with its frames cleared
        (drop_frames). One that ran out of GPU memory also releases the
        session's GPU state right away and frees the allocator's cache, and
        reports it (`gpu_state_released`, with the allocated bytes before
        and after); the session replays its items if it goes on."""
        t_queued = time.monotonic()

        def timed():
            wait = time.monotonic() - t_queued
            session.outbox.append(timing("queue_wait", wait, job=name, item_id=item_id))
            try:
                return fn(*a)
            except BaseException as e:
                drop_frames(e)
                if is_oom(e):
                    session.oom = True
                    t0, before = time.monotonic(), self.memory()
                    self._release(session, free=True)
                    after = self.memory()
                    session.outbox.append(timing(
                        "gpu_state_released", time.monotonic() - t0, job=name,
                        allocated_before=(before or {}).get("allocated"),
                        allocated_after=(after or {}).get("allocated")))
                raise

        return await self.run(timed)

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

    # ---- everything below runs on the worker thread ---------------------------

    def _sync(self, session: Session) -> None:
        """Make the backend hold exactly `session`'s conversation.

        Several clients may be connected; the backend holds one conversation
        at a time and parks the others' state (KV caches, and a partly
        prefilled user turn with it) in memory, or rebuilds a conversation by
        replaying its items when it has none.
        """
        if self.owner is session and not session.dirty:
            return
        if self.owner is not None and self.owner is not session and not self.owner.closed:
            self.parked[self.owner.id] = (self.owner, self.backend.save_state())
        # Until the swap below succeeds the backend holds nobody's state (a
        # failed reset must not leave the previous owner using it).
        self.owner = None
        state = self.parked.pop(session.id, (None, None))[1]
        self.holding = True  # from here on, even if what follows fails part-way
        if state is not None and not session.dirty:
            self.backend.load_state(state)
            self.owner = session
            return
        session.dirty = True
        t0 = time.monotonic()
        tokens = self.backend.reset(session.instructions)
        session.outbox.append(timing("context_prefill", time.monotonic() - t0, tokens=tokens))
        for it in session.items:
            if it.kind == "audio":
                self.backend.add_user_audio(it.pcm)
            else:
                self.backend.add_text(it.role, it.text)
        # A partly prefilled user turn is gone with the old state: its next
        # chunk job (or its commit) starts it again from its first chunk.
        session.model_utt = None
        session.dirty = False
        self.owner = session
        dt = time.monotonic() - t0
        if session.items:
            session.outbox.append(timing("replay", dt, items=len(session.items)))
        log.info("conversation rebuilt (%d items) in %.2fs", len(session.items), dt)

    def _recover_oom(self, session: Session, e: BaseException) -> bool:
        """Out of GPU memory: drop every parked conversation's model state
        (KV caches) and the current one; each is rebuilt from its items the
        next time it is used. Returns False for other errors."""
        if not is_oom(e):
            return False
        session.oom = True
        # Free what the failed attempt was building before the retry: its
        # frames hold it while this handler runs (drop_frames).
        drop_frames(e)
        dropped = [s for s, _ in self.parked.values()]
        self.parked.clear()
        if self.owner is not None:
            dropped.append(self.owner)
        self.owner = None
        for s in dropped + [session]:
            s.dirty = True
            if s.model_utt is not None:
                s.model_utt.snapshot = None
                s.model_utt = None
        release = self._method("release")
        if release is not None:
            release()  # the failed conversation's own state; it is rebuilt from its items
            self.holding = False
        free_memory = self._method("free_memory")
        if free_memory is not None:
            free_memory()
        log.warning("out of GPU memory: dropped the model state of %d conversations (they replay on next use)",
                    len(set(map(id, dropped + [session]))))
        session.outbox.append(timing("oom_recovery", 0.0, dropped=len(dropped)))
        return True

    def _prefill_text(self, session: Session, item: Item) -> None:
        t0 = time.monotonic()
        tokens = self.backend.add_text(item.role, item.text)
        session.items.append(item)
        session.outbox.append(timing("text_item_prefill", time.monotonic() - t0, tokens=tokens, item_id=item.id))

    def _flush_deferred(self, session: Session) -> None:
        while session.deferred:
            self._prefill_text(session, session.deferred[0])
            session.deferred.pop(0)

    def _drop_partial(self, session: Session) -> None:
        """Undo a partly prefilled user turn (its audio is cleared, or a
        response must be generated before it is committed)."""
        utt = session.model_utt
        if utt is None:
            return
        session.model_utt = None
        t0 = time.monotonic()
        if not self.backend.restore(utt.snapshot):
            log.warning("could not roll back a partial user turn; rebuilding the conversation")
            session.dirty = True
            self._sync(session)
        utt.snapshot = None
        session.outbox.append(timing("rollback", time.monotonic() - t0, item_id=utt.id))

    def add_text_item(self, session: Session, item: Item) -> None:
        """A text item (brain note, instructions). While the user's audio is
        partly prefilled it waits, and lands right after that audio item."""
        for attempt in (0, 1):
            try:
                self._sync(session)
                if session.model_utt is not None:
                    session.deferred.append(item)
                    return
                self._prefill_text(session, item)
                return
            except Exception as e:
                session.dirty = True
                if attempt or not self._recover_oom(session, e):
                    session.items.append(item)  # the next rebuild includes it
                    raise

    def prefill_partial(self, session: Session, utt: Utterance) -> None:
        """Incremental mode: prefill the complete chunks of the user's
        audio so far (is_last_chunk=False)."""
        utt.job_queued = False
        if session.closed or utt.cleared:
            return
        try:
            self._sync(session)
            if session.model_utt is not utt:
                self._drop_partial(session)  # (defensive: an older one left open)
                utt.snapshot = self.backend.snapshot()
                self.backend.begin_user_audio()
                session.model_utt = utt
            pcm = utt.pcm()
            for secs, audio_secs in self.backend.feed_user_audio(pcm, last=False):
                session.outbox.append(timing("prefill_chunk", secs, audio_secs=audio_secs, item_id=utt.id))
        except Exception as e:
            # The commit prefills whatever is missing (after a rebuild).
            session.model_utt = None
            utt.snapshot = None
            session.dirty = True
            if not self._recover_oom(session, e):
                raise

    def commit_audio(self, session: Session, utt: Utterance, item: Item) -> dict:
        """The user's audio item is complete: prefill what is left of it."""
        for attempt in (0, 1):
            try:
                self._sync(session)
                if session.model_utt is not utt:
                    self._drop_partial(session)
                    self.backend.begin_user_audio()
                times = self.backend.feed_user_audio(item.pcm, last=True)
                break
            except Exception as e:
                session.model_utt = None
                utt.snapshot = None
                session.dirty = True
                if attempt or not self._recover_oom(session, e):
                    session.items.append(item)  # the next rebuild includes it
                    raise
        session.model_utt = None
        utt.snapshot = None
        session.items.append(item)
        self._flush_deferred(session)
        return {"chunks": len(times), "audio_secs": sum(a for _, a in times), "model_secs": sum(t for t, _ in times)}

    def clear_audio(self, session: Session, utt: Utterance) -> None:
        """input_audio_buffer.clear: undo the cleared audio's chunks."""
        if session.model_utt is not utt:
            return
        self._sync(session)
        self._drop_partial(session)
        self._flush_deferred(session)

    def generate(self, session: Session, cancel: threading.Event, emit) -> tuple[str, bool]:
        """Run one reply, calling emit(kind, value) per chunk. Audio goes
        through the leading-silence trimmer: a chunk that is still silence is
        held back (not emitted), and the first chunk with sound is kept from
        just before its onset. Then through the first-delta buffer: the
        first audio is emitted once it holds `first_delta_min` seconds (or
        the reply ends), and every later chunk at once."""
        text = ""
        emitted = False
        for attempt in (0, 1):
            trim = LeadingSilenceTrimmer(self.trim, SAMPLE_RATE)  # a retry starts the reply again
            first = FirstDeltaBuffer(self.first_delta_min, SAMPLE_RATE)
            try:
                self._sync(session)
                if session.model_utt is not None:
                    # A response before the user's (partly prefilled) audio
                    # is committed: answer without it, as in commit mode. Its
                    # chunks are prefilled again, after this reply, by its
                    # next chunk job.
                    self._drop_partial(session)
                self._flush_deferred(session)
                emit("outbox", None)
                # The default passes nothing extra, so a default session calls
                # every backend exactly as before x_text_decoding existed (and a
                # backend without it is never asked for anything else: the
                # session update refuses a value it does not implement).
                decoding = ({} if session.text_decoding == DEFAULT_TEXT_DECODING
                            else {"text_decoding": session.text_decoding})
                # Likewise the first-delta hint: passed only to a backend that
                # takes it, and only while the buffer is on.
                if self.backend_sizes_chunks and not first.released:
                    decoding["first_delta_missing"] = lambda first=first: first.missing_secs
                for kind, value in self.backend.generate(cancel.is_set, **decoding):
                    if cancel.is_set():
                        break
                    if kind == "text":
                        text += value
                    elif kind == "audio":
                        value = first.feed(trim.feed(value))
                        if not len(value):
                            continue  # still the leading silence, or a first delta that is too short
                    emit(kind, value)
                    emitted = True
                if not cancel.is_set():
                    tail = first.feed(trim.finish())
                    tail = np.concatenate([tail, first.finish()])
                    if len(tail):
                        emit("audio", tail)
                break
            except Exception as e:
                session.dirty = True
                if attempt or emitted or not self._recover_oom(session, e):
                    raise
        cancelled = cancel.is_set()
        if self.trim.enabled:
            session.outbox.append(timing("leading_silence_trimmed", trim.trimmed_secs,
                                         onset_secs=None if trim.onset_at is None else trim.onset_at / SAMPLE_RATE,
                                         sound=trim.started))
        if self.first_delta_min > 0 and first.first_delta_samples is not None and not cancelled:
            session.outbox.append(timing("first_delta_audio", first.first_delta_samples / SAMPLE_RATE,
                                         min_secs=self.first_delta_min, chunks=first.chunks))
        session.items.append(Item(new_id("item"), "assistant", "text", text=text))
        return text, cancelled


class Connection:
    def __init__(self, talker: Talker, ws: ServerConnection, prefill: str):
        self.talker = talker
        self.ws = ws
        self.session = Session(prefill=prefill)
        self.response_task: asyncio.Task | None = None
        self.cancel = threading.Event()
        # The active response's id and when response.create arrived (for the
        # cancel_received timing).
        self.response_id: str | None = None
        self.response_t0 = 0.0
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

    async def flush_timings(self, **extra) -> None:
        """Send the x.talker.timing events the model thread recorded."""
        out = self.session.outbox
        while out:
            ev = out.pop(0)
            for k, v in extra.items():
                ev.setdefault(k, v)
            await self.send(ev)

    async def error(self, message: str, code: str = "invalid_request_error", event_id=None) -> None:
        await self.send(
            {
                "type": "error",
                "error": {"type": "invalid_request_error", "code": code, "message": message, "event_id": event_id},
            }
        )

    def describe(self) -> dict:
        return dict(self.session.describe(), x_clients=len(self.talker.connections))

    async def serve(self) -> None:
        self.talker.connections.add(self)
        log.info("client connected %s (%d open)", self.ws.remote_address, len(self.talker.connections))
        try:
            await self.send({"type": "session.created", "session": self.describe()})
            await self.talker.client_count_changed(self)
            await self._serve_events()
        finally:
            self.talker.connections.discard(self)
            await self.talker.client_count_changed(self)

    async def _serve_events(self) -> None:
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
        # x_text_decoding is checked before anything is applied, so that a
        # refused update changes nothing (as an invalid x_prefill does).
        decoding = s.get("x_text_decoding")
        if "x_text_decoding" in s:
            if decoding not in TEXT_DECODINGS:
                await self.error(f"x_text_decoding must be one of {TEXT_DECODINGS}", event_id=ev.get("event_id"))
                return
            if decoding not in self.talker.text_decodings:
                await self.error(f"x_text_decoding {decoding!r} is not implemented by the {self.talker.backend.name} "
                                 f"backend (it implements {self.talker.text_decodings})", event_id=ev.get("event_id"))
                return
        if "x_prefill" in s:
            if s["x_prefill"] not in PREFILL_MODES:
                await self.error(f"x_prefill must be one of {PREFILL_MODES}", event_id=ev.get("event_id"))
                return
            self.session.prefill = s["x_prefill"]
        if "x_text_decoding" in s:
            # Per session: it applies to this connection's next reply (one in
            # progress keeps the decoding it started with) and to no other.
            self.session.text_decoding = decoding
        if "instructions" in s and s["instructions"] != self.session.instructions:
            self.session.instructions = s["instructions"] or ""
            self.session.dirty = True
        if s.get("voice"):
            self.session.voice = s["voice"]
        if s.get("turn_detection"):
            log.warning("turn_detection %r ignored: the conductor detects turns", s["turn_detection"])
        await self.send({"type": "session.updated", "session": self.describe()})

    async def on_input_audio_buffer_append(self, ev):
        try:
            pcm = np.frombuffer(base64.b64decode(ev.get("audio", "")), dtype="<i2")
        except Exception:
            await self.error("audio must be base64 PCM16", event_id=ev.get("event_id"))
            return
        s = self.session
        if s.utt is None:
            s.utt = Utterance()
        utt = s.utt
        utt.frames.append(pcm)
        utt.samples += len(pcm)
        chunk = getattr(self.talker.backend, "stream_chunk", 0)
        # Queue a chunk job once another chunk (plus resampling margin) is
        # there; one job at a time per utterance, each prefills all that is
        # complete when it runs (so jobs stuck behind a reply don't pile up).
        if (s.prefill == "incremental" and chunk and not utt.job_queued
                and utt.samples >= utt.fed_at + chunk + STREAM_MARGIN):
            utt.job_queued = True
            utt.fed_at = utt.samples - STREAM_MARGIN
            utt.jobs += 1
            asyncio.ensure_future(self._chunk_job(utt))

    async def _chunk_job(self, utt: Utterance) -> None:
        try:
            await self.talker.job(self.session, "prefill_chunk", self.talker.prefill_partial, self.session, utt,
                                  item_id=utt.id)
        except Exception:  # noqa: BLE001
            log.exception("chunk prefill failed")
            self.session.dirty = True
        await self.flush_timings()

    async def on_input_audio_buffer_clear(self, ev):
        utt, self.session.utt = self.session.utt, None
        if utt is not None:
            utt.cleared = True
        if utt is not None and utt.jobs:
            fut = asyncio.ensure_future(self._clear_job(utt))
            self.pending.append(fut)
        await self.send({"type": "input_audio_buffer.cleared"})

    async def _clear_job(self, utt: Utterance) -> None:
        try:
            await self.talker.job(self.session, "clear", self.talker.clear_audio, self.session, utt, item_id=utt.id)
        finally:
            await self.flush_timings()

    async def on_input_audio_buffer_commit(self, ev):
        t_commit = time.monotonic()
        utt = self.session.utt
        n = utt.samples if utt else 0
        if n < SAMPLE_RATE // 10:
            await self.error(
                f"buffer too small: {n / SAMPLE_RATE * 1000:.0f} ms (need >= 100 ms)",
                "input_audio_buffer_commit_empty",
                ev.get("event_id"),
            )
            return
        self.session.utt = None
        item = Item(utt.id, "user", "audio", pcm=utt.pcm())
        await self.send(
            {"type": "input_audio_buffer.committed", "previous_item_id": self.last_item_id, "item_id": item.id}
        )
        prev, self.last_item_id = self.last_item_id, item.id

        async def commit_job():
            try:
                r = await self.talker.job(self.session, "commit", self.talker.commit_audio, self.session, utt, item,
                                          item_id=item.id)
            except Exception:
                log.exception("audio prefill failed")
                await self.flush_timings()
                raise
            dt = time.monotonic() - t_commit
            log.info("item %s (user audio %.2fs, %s) prefilled %.2fs after its commit (%d chunks then, %d jobs before)",
                     item.id, len(item.pcm) / SAMPLE_RATE, self.session.prefill, dt, r["chunks"], utt.jobs)
            self.session.outbox.append(timing("commit_prefill", dt, audio_secs=r["audio_secs"], chunks=r["chunks"],
                                              model_secs=r["model_secs"], item_id=item.id,
                                              utterance_secs=len(item.pcm) / SAMPLE_RATE,
                                              prefill=self.session.prefill))
            await self.flush_timings()

        self.pending.append(asyncio.ensure_future(commit_job()))
        await self.send(
            {
                "type": "conversation.item.created",
                "previous_item_id": prev,
                "item": {"id": item.id, "object": "realtime.item", "type": "message", "role": "user",
                         "status": "completed", "content": [{"type": "input_audio", "transcript": None}]},
            }
        )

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
        await self._add_text_item(item, it.get("content", []))

    async def _add_text_item(self, item: Item, content: list) -> None:
        prev, self.last_item_id = self.last_item_id, item.id

        async def text_job():
            try:
                await self.talker.job(self.session, "text_item", self.talker.add_text_item, self.session, item,
                                      item_id=item.id)
            finally:
                await self.flush_timings()

        self.pending.append(asyncio.ensure_future(text_job()))
        await self.send(
            {
                "type": "conversation.item.created",
                "previous_item_id": prev,
                "item": {"id": item.id, "object": "realtime.item", "type": "message", "role": item.role,
                         "status": "completed", "content": content},
            }
        )

    async def on_response_create(self, ev):
        t_create = time.monotonic()
        if self.response_task and not self.response_task.done():
            await self.error("conversation already has an active response",
                             "conversation_already_has_active_response", ev.get("event_id"))
            return
        extra = (ev.get("response") or {}).get("instructions")
        if extra:
            # Per-response instructions become a system note in the conversation.
            await self._add_text_item(Item(new_id("item"), "system", "text", text=extra),
                                      [{"type": "input_text", "text": extra}])
        self.cancel = threading.Event()
        self.response_id, self.response_t0 = new_id("resp"), t_create
        self.response_task = asyncio.create_task(self._respond(self.cancel, t_create, self.response_id))

    async def on_response_cancel(self, ev):
        if not self.response_task or self.response_task.done():
            await self.error("no active response", "response_cancel_not_active", ev.get("event_id"))
            return
        log.info("response.cancel")
        self.cancel.set()
        # Acknowledge the cancel in order with the audio. The reply's pump
        # checks the cancel right before it writes each delta, so every delta
        # the client receives after this event was sent after the cancel
        # arrived (a defect), and every one before it was already on its way
        # (in flight: sent before the server saw the cancel; the client drops
        # it). Without this mark a client cannot tell the two apart: a 1 s
        # MiniCPM chunk sent a few ms before the cancel arrived looked like
        # 1 s of audio "after the cancel" (talker/run.sh test, 2026-11-02).
        await self.send(timing("cancel_received", time.monotonic() - self.response_t0, response_id=self.response_id))

    # ---- the reply ------------------------------------------------------------

    async def _respond(self, cancel: threading.Event, t0: float, rid: str) -> None:
        loop = asyncio.get_running_loop()
        iid = new_id("item")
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
        stats = {"first_text": None, "first_audio": None, "audio_s": 0.0}

        def emit(kind, value):
            loop.call_soon_threadsafe(queue.put_nowait, (kind, value))

        async def pump():
            while True:
                kind, value = await queue.get()
                if kind is None:
                    return
                if kind == "outbox":
                    await self.flush_timings(response_id=rid)
                    continue
                if cancel.is_set():
                    continue  # drop what is still queued after a cancel
                if kind == "text":
                    if stats["first_text"] is None:
                        stats["first_text"] = time.monotonic() - t0
                        await self.send(timing("first_text", stats["first_text"], response_id=rid))
                    delta = {"type": "response.audio_transcript.delta", **base, "delta": value}
                else:
                    pcm16 = (np.clip(value, -1.0, 1.0) * 32767).astype("<i2")
                    if stats["first_audio"] is None:
                        stats["first_audio"] = time.monotonic() - t0
                        await self.send(timing("first_audio", stats["first_audio"], response_id=rid))
                    delta = {"type": "response.audio.delta", **base,
                             "delta": base64.b64encode(pcm16.tobytes()).decode()}
                # Checked again right before the write, with no await in
                # between (websockets writes a frame synchronously inside
                # send()): the first_text/first_audio timing above may have
                # yielded to on_response_cancel, and nothing may be written
                # after its cancel_received mark.
                if cancel.is_set():
                    continue
                if kind != "text":
                    stats["audio_s"] += len(pcm16) / SAMPLE_RATE
                await self.send(delta)

        pumper = asyncio.create_task(pump())
        status, details, text = "completed", None, ""
        try:
            pending, self.pending = self.pending, []
            if pending:
                tw = time.monotonic()
                for r in await asyncio.gather(*pending, return_exceptions=True):
                    if isinstance(r, BaseException):
                        raise r
                await self.send(timing("response_wait_pending", time.monotonic() - tw, response_id=rid,
                                       jobs=len(pending)))
            text, cancelled = await self.talker.job(self.session, "generate", self.talker.generate, self.session,
                                                    cancel, emit)
            if cancelled:
                status, details = "cancelled", {"type": "cancelled", "reason": "client_cancelled"}
        except Exception as e:  # noqa: BLE001
            log.exception("generation failed")
            status, details = "failed", {"type": "failed", "error": {"message": str(e)}}
        finally:
            queue.put_nowait((None, None))
            await pumper
            await self.flush_timings(response_id=rid)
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


def talker_server(talker: Talker, host: str, port: int, prefill: str):
    """The WebSocket server (an async context manager) for `talker`.

    `GET /health` is answered over plain HTTP before the WebSocket handshake
    (websockets' process_request hook,
    https://websockets.readthedocs.io/en/stable/reference/asyncio/server.html),
    so checking the talker opens no session and does not touch the model.
    Every other path is the Realtime WebSocket."""

    async def handler(ws: ServerConnection):
        await Connection(talker, ws, prefill).serve()

    def process_request(connection: ServerConnection, request: Request) -> Response | None:
        if request.path.split("?", 1)[0] != "/health":
            return None
        response = connection.respond(http.HTTPStatus.OK, json.dumps(talker.health()) + "\n")
        del response.headers["Content-Type"]  # respond() sets text/plain
        response.headers["Content-Type"] = "application/json"
        return response

    return serve(handler, host, port, process_request=process_request, max_size=16 * 1024 * 1024,
                 ping_interval=20, ping_timeout=60)


async def main_async(args) -> None:
    talker = Talker(args)
    log.info("model ready (%s), rss %.0f MB", talker.backend.name, max_rss_mb())
    warm_task = asyncio.create_task(talker.keep_warm(args.keep_warm))  # noqa: F841

    async with talker_server(talker, args.host, args.port, args.prefill):
        log.info("listening on ws://%s:%d (any path, e.g. /v1/realtime; GET /health)", args.host, args.port)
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
    ap.add_argument("--prefill", default=os.environ.get("TALKER_PREFILL", "incremental"), choices=PREFILL_MODES,
                    help="default for session.x_prefill: prefill user audio while it arrives (incremental) "
                         "or all at input_audio_buffer.commit (commit)")
    d = TrimSettings()
    ap.add_argument("--trim-rms", type=float, default=float(os.environ.get("TALKER_TRIM_RMS", d.rms)),
                    help="leading-silence trim: int16 RMS of a 10 ms frame that counts as sound "
                         "(default %(default)s, -50 dBFS; 0 disables the trim; onset.py)")
    ap.add_argument("--trim-lookback", type=float, default=float(os.environ.get("TALKER_TRIM_LOOKBACK", d.lookback)),
                    help="seconds kept before the first frame with sound (default %(default)s)")
    ap.add_argument("--trim-max", type=float, default=float(os.environ.get("TALKER_TRIM_MAX", d.max_trim)),
                    help="never trim more than this many seconds (default %(default)s)")
    fd = os.environ.get("TALKER_FIRST_DELTA_MIN", "")
    ap.add_argument("--first-delta-min", type=float, default=float(fd) if fd.strip() else None,
                    help="seconds of audio the first delta of a reply carries at least, after the leading-silence "
                         "trim (default: the backend's first_chunk_secs, 0.56 for minicpm; off for lfm-mlx; "
                         "0 disables; onset.py FirstDeltaBuffer)")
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
