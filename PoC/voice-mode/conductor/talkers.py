# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Talker clients: the speech-to-speech model the user converses with.

Every talker is driven through the same small interface and reports the same
normalized events, so the conductor does not care where it runs:

- `RealtimeTalker`: the OpenAI Realtime WebSocket protocol, in two dialects:
  "subset" (the events listed in ../conductor-design.md, which our own
  talker servers and fake_talker.py implement) and "ga" (OpenAI's current
  Realtime API, wss://api.openai.com/v1/realtime, whose session.update shape
  and event names differ slightly). Both dialects' server event names are
  accepted either way.
- `GeminiTalker`: Gemini Live (BidiGenerateContent), its own protocol, with
  automatic activity detection off (the conductor does turn detection).

Audio in: the conductor hands 16 kHz PCM16 mono; each talker resamples to
what it wants. Audio out: 24 kHz PCM16 mono.
"""

import asyncio
import base64
import itertools
import json
import os
import sys
import time
from dataclasses import dataclass, field

import numpy as np

IN_RATE = 16000  # what the conductor captures
OUT_RATE = 24000  # what every talker returns


@dataclass
class TalkerEvent:
    # ready | response_started | audio | transcript | response_done | error | committed | user_transcript
    # | item_created | timing (x.talker.timing) | other (any event this module does not interpret)
    kind: str
    response_id: str | None = None
    audio: bytes = b""
    text: str = ""
    status: str = ""
    item_id: str | None = None
    data: dict | None = None  # the raw server event, for timing / item_created / other
    at: float = field(default_factory=time.time)  # when it was received


def _log(message):
    if os.environ.get("CONDUCTOR_DEBUG"):
        print(f"[talker] {message}", file=sys.stderr, flush=True)


class Talker:
    """Interface; see the subclasses."""

    name = "talker"
    input_rate = 24000
    prefill_echo = None  # RealtimeTalker: the x_prefill our talker echoed in session.updated
    # RealtimeTalker against our talker: the most clients it reported connected
    # at once while this connection was open (x_clients, x.talker.clients);
    # None when the server does not report it.
    clients_max = None
    # Whether the talker still answers a reply that was asked for but not yet
    # started when the user speaks again. Realtime: yes, every response.create
    # gets a response, so the conductor cancels it when it starts. Gemini Live:
    # no (GeminiTalker), so the conductor forgets the request instead.
    answers_superseded_requests = True

    def __init__(self):
        # The session the server confirmed, which the conductor's report
        # records (meta.talker_session): RealtimeTalker, session.created /
        # session.updated; GeminiTalker, its setup once setupComplete arrives
        # (without the instructions). Empty until then.
        self.session = {}
        self.queue: asyncio.Queue[TalkerEvent] = asyncio.Queue()
        self._ws = None
        self._reader = None

    async def events(self):
        while True:
            event = await self.queue.get()
            yield event
            if event.kind == "closed":
                return

    async def _send(self, message):
        _log(f"-> {message.get('type') or next(iter(message))}")
        await self._ws.send(json.dumps(message))

    async def close(self):
        if self._reader:
            self._reader.cancel()
        if self._ws is not None:
            await self._ws.close()

    def _emit(self, kind, **kw):
        self.queue.put_nowait(TalkerEvent(kind, **kw))

    async def _read_loop(self):
        try:
            async for raw in self._ws:
                if isinstance(raw, bytes):
                    raw = raw.decode("utf-8", "replace")
                try:
                    message = json.loads(raw)
                except json.JSONDecodeError:
                    self._emit("error", text=f"non-JSON message: {raw[:120]!r}")
                    continue
                self._handle(message)
        except asyncio.CancelledError:
            raise
        except Exception as e:  # connection dropped
            self._emit("error", text=f"connection: {e}")
        finally:
            self._emit("closed")

    def _handle(self, message):
        raise NotImplementedError


class _Resampler:
    """16 kHz -> the talker's input rate, streaming across 20 ms chunks."""

    def __init__(self, out_rate):
        self.out_rate = out_rate
        self.stream = None
        self.reset()

    def reset(self):
        if self.out_rate != IN_RATE:
            import soxr

            self.stream = soxr.ResampleStream(IN_RATE, self.out_rate, 1, dtype="int16")

    def __call__(self, pcm: bytes, last=False) -> bytes:
        if self.stream is None:
            return pcm
        samples = np.frombuffer(pcm, dtype=np.int16)
        return self.stream.resample_chunk(samples, last=last).tobytes()


# --------------------------------------------------------------------------
# OpenAI Realtime protocol (our subset, and OpenAI's own API)
# --------------------------------------------------------------------------

AUDIO_DELTA = {"response.audio.delta", "response.output_audio.delta"}
TRANSCRIPT_DELTA = {
    "response.audio_transcript.delta",
    "response.output_audio_transcript.delta",
    # text-only talkers (a text model in front of TTS) report text instead
    "response.text.delta",
    "response.output_text.delta",
}


class RealtimeTalker(Talker):
    input_rate = 24000

    def __init__(self, url, *, instructions, voice=None, dialect="subset", headers=None,
                 truncate=False, name=None, prefill=None):
        super().__init__()
        self.prefill = prefill  # our talker's x_prefill session option (subset dialect only)
        self.url = url
        self.instructions = instructions
        self.voice = voice
        self.dialect = dialect
        self.headers = headers or {}
        self.truncate = truncate  # conversation.item.truncate on barge-in (OpenAI)
        self.name = name or url
        self.resample = _Resampler(self.input_rate)
        self.session = {}
        self.clients_max = None

    def _saw_clients(self, n):
        """Our talker's client count (session.x_clients or an x.talker.clients event)."""
        if isinstance(n, int):
            self.clients_max = n if self.clients_max is None else max(self.clients_max, n)

    def session_update(self):
        if self.dialect == "ga":
            output = {"format": {"type": "audio/pcm", "rate": OUT_RATE}}
            if self.voice:
                output["voice"] = self.voice
            session = {
                "type": "realtime",
                "instructions": self.instructions,
                "output_modalities": ["audio"],
                "audio": {
                    "input": {"format": {"type": "audio/pcm", "rate": self.input_rate}, "turn_detection": None},
                    "output": output,
                },
            }
        else:
            session = {
                "instructions": self.instructions,
                "turn_detection": None,
                "input_audio_format": "pcm16",
                "output_audio_format": "pcm16",
                "modalities": ["audio", "text"],
            }
            if self.voice:
                session["voice"] = self.voice
            if self.prefill:
                # Our own talker's extension: when to prefill the user's audio
                # (incremental: as it arrives; commit: all at once on commit).
                session["x_prefill"] = self.prefill
        return {"type": "session.update", "session": session}

    @property
    def prefill_echo(self):
        """The x_prefill the talker reports in session.updated (None: not supported)."""
        return self.session.get("x_prefill")

    async def connect(self, timeout=15):
        from websockets.asyncio.client import connect

        self._ws = await asyncio.wait_for(
            connect(self.url, additional_headers=self.headers, max_size=None, open_timeout=timeout), timeout)
        self._ready = asyncio.get_running_loop().create_future()
        self._reader = asyncio.create_task(self._read_loop())
        await self._send(self.session_update())
        try:
            await asyncio.wait_for(self._ready, timeout)
        except asyncio.TimeoutError:
            raise RuntimeError(f"{self.url}: no session.updated within {timeout}s") from None

    def _handle(self, m):
        kind = m.get("type", "")
        _log(f"<- {kind}")
        if kind == "session.updated":
            self.session = m.get("session", {})
            self._saw_clients(self.session.get("x_clients"))
            if not self._ready.done():
                self._ready.set_result(True)
            self._emit("ready")
        elif kind == "session.created":
            self.session = m.get("session", {})
            self._saw_clients(self.session.get("x_clients"))
        elif kind == "x.talker.clients":
            # Another client connected to (or left) our talker: it shares the
            # model with this one, so a latency measurement is not clean.
            self._saw_clients(m.get("clients"))
            self._emit("other", data=m)
        elif kind == "response.created":
            self._emit("response_started", response_id=m.get("response", {}).get("id"), data=m)
        elif kind in AUDIO_DELTA:
            self._emit("audio", response_id=m.get("response_id"), item_id=m.get("item_id"),
                       audio=base64.b64decode(m.get("delta", "")))
        elif kind in TRANSCRIPT_DELTA:
            self._emit("transcript", response_id=m.get("response_id"), item_id=m.get("item_id"),
                       text=m.get("delta", ""))
        elif kind == "response.done":
            response = m.get("response", {})
            self._emit("response_done", response_id=response.get("id"), status=response.get("status", ""),
                       data=m)
        elif kind == "input_audio_buffer.committed":
            self._emit("committed", item_id=m.get("item_id"))
        elif kind == "conversation.item.input_audio_transcription.completed":
            self._emit("user_transcript", item_id=m.get("item_id"), text=m.get("transcript", ""))
        elif kind == "error":
            error = m.get("error", {})
            text = error.get("message") if isinstance(error, dict) else str(error)
            if not self._ready.done():
                self._ready.set_exception(RuntimeError(f"{self.url}: {text}"))
            self._emit("error", text=text or json.dumps(m)[:200])
        elif kind == "x.talker.timing":
            self._emit("timing", response_id=m.get("response_id"), item_id=m.get("item_id"), data=m)
        elif kind in ("conversation.item.created", "conversation.item.added"):
            item = m.get("item") or {}
            self._emit("item_created", item_id=item.get("id"), data=m)
        else:
            # Anything else (output_item.added, content_part.*, *.done, our own
            # x.* extensions, ...) is passed through for the latency report.
            self._emit("other", response_id=m.get("response_id"), item_id=m.get("item_id"), data=m)

    # -- client -> server ---------------------------------------------------
    async def begin_user_audio(self):
        self.resample.reset()
        await self._send({"type": "input_audio_buffer.clear"})

    async def append(self, pcm16k: bytes):
        data = self.resample(pcm16k)
        if data:
            await self._send({"type": "input_audio_buffer.append", "audio": base64.b64encode(data).decode()})

    async def commit_and_respond(self, respond=True):
        tail = self.resample(b"", last=True)
        if tail:
            await self._send({"type": "input_audio_buffer.append", "audio": base64.b64encode(tail).decode()})
        await self._send({"type": "input_audio_buffer.commit"})
        if respond:
            await self.respond()

    async def respond(self):
        await self._send({"type": "response.create"})

    async def cancel(self, response_id=None, item_id=None, audio_end_ms=None):
        await self._send({"type": "response.cancel"})
        if self.truncate and item_id and audio_end_ms is not None:
            # Make the talker's memory match what the user actually heard.
            await self._send({"type": "conversation.item.truncate", "item_id": item_id,
                              "content_index": 0, "audio_end_ms": int(audio_end_ms)})

    async def inject_text(self, text, role="system", respond=True):
        await self._send({
            "type": "conversation.item.create",
            "item": {"type": "message", "role": role, "content": [{"type": "input_text", "text": text}]},
        })
        if respond:
            await self._send({"type": "response.create"})


def openai_talker(instructions, voice=None, model=None, url=None, api_key=None):
    """OpenAI's Realtime API (or anything speaking its GA dialect, via url)."""
    key = api_key or os.environ.get("OPENAI_API_KEY")
    if not key and not url:
        raise SystemExit("--talker openai needs OPENAI_API_KEY (or --openai-url for a compatible server)")
    model = model or os.environ.get("OPENAI_REALTIME_MODEL", "gpt-realtime")
    url = url or f"wss://api.openai.com/v1/realtime?model={model}"
    headers = {"Authorization": f"Bearer {key}"} if key else {}
    return RealtimeTalker(url, instructions=instructions, voice=voice or "marin", dialect="ga",
                          headers=headers, truncate=True, name=f"openai:{model}")


# --------------------------------------------------------------------------
# Gemini Live
# --------------------------------------------------------------------------

GEMINI_URL = ("wss://generativelanguage.googleapis.com/ws/"
              "google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent")
GEMINI_MODEL = "gemini-2.5-flash-native-audio-preview-09-2025"


class GeminiTalker(Talker):
    """Gemini Live, mapped onto the Realtime-style interface.

    The Live API has no response ids and no response.cancel: with automatic
    activity detection off, the client brackets each user turn with
    activityStart/activityEnd, and a new activityStart interrupts whatever
    the model is saying. Responses get synthetic ids here, and cancel()
    drops the rest of the interrupted turn's output.
    """

    input_rate = 16000
    # A new activityStart interrupts the model, and a reply it had not started
    # never comes: after a turn split at a pause (activityEnd, activityStart,
    # ..., activityEnd) Gemini Live answers the last activity only. Measured
    # 2026-11-16 (VMP-M8): one reply, 2.3 s after the third part of a split
    # utterance ended; mapped to the first part's request it was cut off as
    # stale and the last part got no reply.
    answers_superseded_requests = False

    def __init__(self, *, instructions, voice=None, model=None, api_key=None, url=None):
        super().__init__()
        self.instructions = instructions
        self.voice = voice or "Puck"
        self.model = model or os.environ.get("GEMINI_LIVE_MODEL", GEMINI_MODEL)
        self.api_key = api_key or os.environ.get("GEMINI_API_KEY") or os.environ.get("GOOGLE_API_KEY")
        self.url = url
        if not self.api_key and not url:
            raise SystemExit("--talker gemini needs GEMINI_API_KEY (free tier: https://aistudio.google.com/apikey)")
        self.name = f"gemini:{self.model}"
        self._ids = itertools.count(1)
        self._expected = []  # ids of responses asked for, oldest first
        self._current = None  # id of the response being received

    def setup_message(self):
        model = self.model if self.model.startswith("models/") else f"models/{self.model}"
        return {"setup": {
            "model": model,
            "generationConfig": {
                "responseModalities": ["AUDIO"],
                "speechConfig": {"voiceConfig": {"prebuiltVoiceConfig": {"voiceName": self.voice}}},
            },
            "systemInstruction": {"parts": [{"text": self.instructions}]},
            "realtimeInputConfig": {"automaticActivityDetection": {"disabled": True}},
            "outputAudioTranscription": {},
            "inputAudioTranscription": {},
        }}

    async def connect(self, timeout=15):
        from websockets.asyncio.client import connect

        # The key goes in the x-goog-api-key header, never in the URL: a URL
        # is what handshake errors, proxies and logs repeat, and the key is
        # supplied at run time (VMP-M8) and must not reach any of them. The
        # header is the Gemini API's documented key header
        # (https://aistudio.google.com/api-reference#authentication,
        # "Base URL and authentication"); the google-genai SDK's
        # Live client also connects without a key in the URL.
        url = self.url or GEMINI_URL
        headers = {"x-goog-api-key": self.api_key} if self.api_key else None
        self._ws = await asyncio.wait_for(
            connect(url, additional_headers=headers, max_size=None, open_timeout=timeout), timeout)
        self._ready = asyncio.get_running_loop().create_future()
        self._reader = asyncio.create_task(self._read_loop())
        await self._send(self.setup_message())
        try:
            await asyncio.wait_for(self._ready, timeout)
        except asyncio.TimeoutError:
            raise RuntimeError(f"Gemini Live: no setupComplete within {timeout}s") from None
        # setupComplete carries no session (https://ai.google.dev/api/live,
        # BidiGenerateContentSetupComplete), so the record is what the setup
        # asked for, without the instructions (they may carry screen context).
        setup = self.setup_message()["setup"]
        self.session = {"model": setup["model"], "voice": self.voice,
                        "response_modalities": setup["generationConfig"]["responseModalities"]}

    async def _read_loop(self):
        await super()._read_loop()
        close = getattr(self._ws, "close_reason", None)
        if close and not self._ready.done():
            self._ready.set_exception(RuntimeError(f"Gemini Live closed: {close}"))

    def _start_if_needed(self):
        if self._current is None and self._expected:
            self._current = self._expected.pop(0)
            self._emit("response_started", response_id=self._current)

    def _handle(self, m):
        _log(f"<- {list(m)}")
        if "setupComplete" in m:
            if not self._ready.done():
                self._ready.set_result(True)
            self._emit("ready")
            return
        if "error" in m:
            self._emit("error", text=json.dumps(m["error"])[:200])
            return
        content = m.get("serverContent")
        if content is None:
            return
        if "inputTranscription" in content and content["inputTranscription"].get("text"):
            self._emit("user_transcript", text=content["inputTranscription"]["text"])
        if content.get("interrupted"):
            if self._current is not None:
                self._emit("response_done", response_id=self._current, status="cancelled")
                self._current = None
            return
        parts = (content.get("modelTurn") or {}).get("parts", [])
        out_text = (content.get("outputTranscription") or {}).get("text", "")
        if parts or out_text:
            self._start_if_needed()
            if self._current is None:
                return  # leftovers of a cancelled turn
            for part in parts:
                data = (part.get("inlineData") or {}).get("data")
                if data:
                    self._emit("audio", response_id=self._current, audio=base64.b64decode(data))
                elif part.get("text"):
                    pass  # "thinking" text on native-audio models; the transcription is what was said
            if out_text:
                self._emit("transcript", response_id=self._current, text=out_text)
        if content.get("turnComplete"):
            if self._current is not None:
                self._emit("response_done", response_id=self._current, status="completed")
                self._current = None

    def _expect(self):
        rid = f"gemini-resp-{next(self._ids)}"
        self._expected.append(rid)
        return rid

    async def begin_user_audio(self):
        # Replies asked for and not started will not come (answers_superseded_requests).
        self._expected.clear()
        await self._send({"realtimeInput": {"activityStart": {}}})

    async def append(self, pcm16k: bytes):
        await self._send({"realtimeInput": {"audio": {
            "data": base64.b64encode(pcm16k).decode(), "mimeType": f"audio/pcm;rate={IN_RATE}"}}})

    async def commit_and_respond(self, respond=True):
        # activityEnd both ends the user's turn and starts the reply; a
        # cancelled reply ends at once here, so there is never a deferral.
        self._expect()
        await self._send({"realtimeInput": {"activityEnd": {}}})

    async def respond(self):
        pass

    async def cancel(self, response_id=None, item_id=None, audio_end_ms=None):
        # The server stops on the next activityStart; report the end now and
        # drop whatever is still in flight for this turn.
        rid = self._current
        self._current = None
        self._expected.clear()
        if rid is not None:
            self._emit("response_done", response_id=rid, status="cancelled")

    async def inject_text(self, text, role="system", respond=True):
        # clientContent turns are "user" or "model"; a system note goes in as
        # a user turn the instructions tell the model how to treat.
        self._expect()
        await self._send({"clientContent": {"turns": [{"role": "user", "parts": [{"text": text}]}],
                                            "turnComplete": bool(respond)}})


def make_talker(spec, *, instructions, voice=None, dialect="subset", openai_url=None, model=None, prefill=None):
    if spec == "openai":
        return openai_talker(instructions, voice=voice, model=model, url=openai_url)
    if spec == "gemini":
        return GeminiTalker(instructions=instructions, voice=voice, model=model)
    if spec.startswith(("ws://", "wss://")):
        # x_prefill only goes to our own talker (the subset dialect).
        return RealtimeTalker(spec, instructions=instructions, voice=voice, dialect=dialect,
                              prefill=prefill if dialect == "subset" else None)
    raise SystemExit(f"--talker: expected ws://..., wss://..., openai or gemini, got {spec!r}")
