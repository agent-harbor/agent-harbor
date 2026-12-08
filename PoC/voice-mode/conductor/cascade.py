# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The cascaded talker: STT -> a chat model -> TTS, as a talker (VUC-D1.4).

The operator chose to compare two live responders in the staged call
(answers of 2026-11-25, Q2 (c)): the speech-to-speech talker (MiniCPM-o,
RealtimeTalker) and this one, a text reply passed through TTS
(Voice-Channel.md, Persistent Voice Call Contract, step 5: "a speech-to-speech
talker's own audio ... or a text reply passed through the configured TTS
backend"). It implements the same interface as talkers.RealtimeTalker, so
the conductor's turn-taking, barge-in, notes and timings are the same for
both:

- `begin_user_audio`, `append`, `commit_and_respond`: the user's turn is
  buffered (16 kHz PCM16) and, on commit, transcribed by the STT service
  (`POST /v1/audio/transcriptions`, OpenAI's shape).
- `respond`: the chat model (`POST /v1/chat/completions`, server-sent
  events, thinking off as llama.cpp's Qwen templates take it) streams the
  reply; each finished sentence goes to TTS (`POST /v1/audio/speech`,
  `response_format: pcm`: 24 kHz PCM16, as Kokoro-FastAPI serves it) while the
  model goes on, and the sentences' audio is emitted in order.
- `inject_text`: the call's system items (the brief, the opening, the
  agent's findings) join the conversation. Only the first message may be a
  system message in Qwen's chat template, so later system items go in as
  "(System note: ...)" in a user turn, as the speech-to-speech talker
  prefills them (../talker/minicpm.py).
- `cancel`: the running reply stops at once: no audio after it; what the
  model had said so far stays in the conversation.
- A `response.create` while a reply runs is refused with the same error
  the Realtime talker gives ("active response"), which the conductor already
  handles by asking again once the reply ends.

Events are talkers.TalkerEvent: committed, response_started, audio,
transcript, response_done (completed | cancelled | failed), error, closed.
"""

from __future__ import annotations

import asyncio
import contextvars
import itertools
import json
import re

import aiohttp

from node_auth import NodeAuth
from stt import HttpSTT
from talkers import Talker, TalkerEvent

NO_THINKING = {"enable_thinking": False}
SYSTEM_NOTE = "(System note: {text})"
AUDIO_CHUNK = 4800  # bytes of 24 kHz PCM16 per audio event (100 ms), as the Realtime talker streams

# The prepared reply whose events are being held back (prepare_response), set in
# the reply's own task and so inherited by its speaker task (asyncio copies the
# context into a task it creates: https://docs.python.org/3/library/asyncio-task.html#creating-tasks).
_PREPARING: contextvars.ContextVar[_Prepared | None] = contextvars.ContextVar("cascade_preparing", default=None)


class _Prepared:
    """A reply made before it is heard: its events, held until release, then live."""

    def __init__(self):
        self.events: list[TalkerEvent] = []
        self.live = False
        self.task: asyncio.Task | None = None


class SentenceSplitter:
    """Splits streamed text into sentences: ., ! or ? followed by a space
    (so "0.9" stays whole), or whatever is left at the end."""

    _END = re.compile(r"(?<=[.!?])\s+")

    def __init__(self):
        self.buffer = ""

    def push(self, text: str) -> list[str]:
        self.buffer += text
        parts = self._END.split(self.buffer)
        self.buffer = parts.pop()
        return [p.strip() for p in parts if p.strip()]

    def flush(self) -> list[str]:
        rest, self.buffer = self.buffer.strip(), ""
        return [rest] if rest else []


class CascadedTalker(Talker):
    input_rate = 16000  # the conductor's own rate: no resampling before STT
    answers_superseded_requests = True

    def __init__(self, *, stt_url, llm_url, tts_url, instructions, llm_model="local-default", stt_model=None,
                 tts_model="kokoro", voice="af_heart", name=None, stt_language="en", stt_prompt=None,
                 warm_text="Hello.", node_auth: NodeAuth | None = None):
        """`stt_language`: the language STT is pinned to (the API's `language`; None lets
        Whisper detect it). `stt_prompt`: Whisper's initial prompt for every turn (the
        brief's identifiers, call_mode.CallLanguage.stt_prompt), or None. `warm_text`:
        what warm() asks TTS to say. The Bulgarian cascades pass "bg", the Bulgarian
        test's identifier prompt and a Bulgarian word (call_server.cascade_talker).
        `node_auth`: the inference node's key (node_auth.py), sent with every STT and TTS
        request on the node and with nothing else; None reads it from the dev-credentials set."""
        super().__init__()
        self.node_auth = node_auth if node_auth is not None else NodeAuth.from_credentials()
        self.stt_language, self.stt_prompt, self.warm_text = stt_language, stt_prompt, warm_text
        self.stt_url, self.llm_url, self.tts_url = stt_url, llm_url.rstrip("/"), tts_url.rstrip("/")
        self.instructions = instructions
        self.llm_model, self.stt_model, self.tts_model, self.voice = llm_model, stt_model, tts_model, voice
        self.name = name or f"cascade:{llm_model}+{tts_model}"
        self.messages: list[dict] = []  # the conversation after the system message
        self.audio = bytearray()
        self.pending_notes: list[str] = []
        self.active: asyncio.Task | None = None
        self.ids = itertools.count(1)
        self.http: aiohttp.ClientSession | None = None
        self.stt: HttpSTT | None = None
        self.session = {"model": self.name, "x_clients": 1}
        self.prepared: _Prepared | None = None  # a reply made ahead (prepare_response), until released

    async def connect(self, timeout=15):
        self.http = aiohttp.ClientSession(timeout=aiohttp.ClientTimeout(total=None, sock_connect=timeout))
        self.stt = HttpSTT(self.stt_url, self.stt_model, language=self.stt_language, node_auth=self.node_auth)
        self._emit("ready")

    async def close(self):
        if self.active is not None and not self.active.done():
            self.active.cancel()
            await asyncio.gather(self.active, return_exceptions=True)
        if self.stt is not None:
            await self.stt.close()
        if self.http is not None:
            await self.http.close()
        self._emit("closed")

    # -- warming --------------------------------------------------------------
    async def warm(self) -> dict:
        """Prime the chat model's prompt cache and wake TTS while the call rings.

        The chat request is the exact prefix the opening will send: the
        system message, then the pending system items as the note they
        become (respond() merges them the same way), for one token, so
        llama.cpp's prompt cache (`cache_prompt`, on by default; its server
        README) holds it when the opening comes. Nothing is added to the
        conversation and no event is emitted. Seconds per part, or "error";
        never raises: a cold opening is slower, not broken.
        https://github.com/ggml-org/llama.cpp/blob/master/tools/server/README.md
        """
        import time  # noqa: PLC0415

        out: dict = {}
        messages = [{"role": "system", "content": self.instructions}, *self.messages]
        if self.pending_notes:
            messages.append({"role": "user", "content": "\n".join(SYSTEM_NOTE.format(text=n) for n in self.pending_notes)})
        body = {"model": self.llm_model, "stream": False, "max_tokens": 1, "temperature": 0.7, "cache_prompt": True,
                "chat_template_kwargs": NO_THINKING, "messages": messages}
        try:
            t0 = time.monotonic()
            async with self.http.post(f"{self.llm_url}/chat/completions", json=body) as resp:
                resp.raise_for_status()
                await resp.read()
            out["llm_secs"] = round(time.monotonic() - t0, 3)
            t0 = time.monotonic()
            tts = {"model": self.tts_model, "voice": self.voice, "input": self.warm_text, "response_format": "pcm"}
            async with self.http.post(f"{self.tts_url}/audio/speech", json=tts,
                                      headers=self.node_auth.headers(self.tts_url)) as resp:
                self.node_auth.check(resp.status, self.tts_url)
                resp.raise_for_status()
                await resp.read()
            out["tts_secs"] = round(time.monotonic() - t0, 3)
        except Exception as e:  # noqa: BLE001 - reported to the caller, see above
            out["error"] = f"{type(e).__name__}: {e}"[:300]
        return out

    # -- a prepared reply (Voice-Channel.md, "The prepared opening") -----------
    def _emit(self, kind, **kw):
        """As Talker._emit, except inside a prepared reply not yet released: held back."""
        holder = _PREPARING.get()
        if holder is not None and not holder.live:
            holder.events.append(TalkerEvent(kind, **kw))
            return
        super()._emit(kind, **kw)

    async def prepare_response(self):
        """Make the next reply now, unheard: the chat model and TTS run as for respond(),
        but no event reaches the conductor until release_prepared(). The call's opening
        is made this way while the call rings (question 17, A, approved 2026-11-28), so it
        plays the instant the user answers. Its words join the conversation when made,
        as any reply's do, so the call goes on from the opening."""
        if self.active is not None and not self.active.done():
            self._emit("error", text="Conversation already has an active response")
            return
        holder = _Prepared()
        token = _PREPARING.set(holder)
        try:
            await self.respond()  # the reply's task copies this context, so its events are held
        finally:
            _PREPARING.reset(token)
        holder.task = self.active
        self.prepared = holder

    def prepared_done(self) -> bool:
        """Whether a prepared reply exists and is fully made (its audio included)."""
        p = self.prepared
        return p is not None and p.task is not None and p.task.done()

    def prepared_failed(self) -> bool:
        """Whether the prepared reply was made and failed (no reply, or a failed one)."""
        p = self.prepared
        if not self.prepared_done():
            return False
        done = next((e for e in reversed(p.events) if e.kind == "response_done"), None)
        return done is None or done.status != "completed"

    async def release_prepared(self) -> bool:
        """Play the prepared reply: its held events go to the conductor in order, and
        what is still being made follows live. A prepared reply that failed is made
        again, live, from the same conversation (the opening's note is already in it).
        False when nothing was prepared; each prepared reply is released once."""
        p, self.prepared = self.prepared, None
        if p is None:
            return False
        done = p.task is not None and p.task.done()
        failed = done and not any(e.kind == "response_done" and e.status == "completed" for e in p.events)
        if failed:
            p.events = []
            await self.respond()
            return True
        for event in p.events:
            self.queue.put_nowait(event)
        p.events = []
        p.live = True  # no await since the flush: nothing can slip in between
        return True

    # -- the user's turn ------------------------------------------------------
    async def begin_user_audio(self):
        self.audio = bytearray()

    async def append(self, pcm16k: bytes):
        self.audio += pcm16k

    async def commit_and_respond(self, respond=True):
        pcm, self.audio = bytes(self.audio), bytearray()
        item = f"item_{next(self.ids)}"
        self._emit("committed", item_id=item)
        text = ""
        if pcm:
            try:
                text = (await self.stt.transcribe(pcm, prompt=self.stt_prompt)).strip()
            except Exception as e:  # noqa: BLE001 - reported as the talker's error; the turn is empty
                self._emit("error", text=f"STT failed: {e}")
        if text:
            self._user(text)
            self._emit("user_transcript", text=text, item_id=item)
        if respond:
            await self.respond()

    # -- conversation items ---------------------------------------------------
    def _user(self, text):
        notes, self.pending_notes = self.pending_notes, []
        content = "\n".join([SYSTEM_NOTE.format(text=n) for n in notes] + [text])
        self.messages.append({"role": "user", "content": content})

    async def inject_text(self, text, role="system", respond=True):
        if role == "system":
            self.pending_notes.append(text)
        else:
            self._user(text)
        self._emit("item_created", data={"item": {"role": role}})
        if respond:
            await self.respond()

    # -- replies ------------------------------------------------------------
    async def respond(self):
        if self.active is not None and not self.active.done():
            self._emit("error", text="Conversation already has an active response")
            return
        if self.pending_notes:
            notes, self.pending_notes = self.pending_notes, []
            self.messages.append({"role": "user", "content": "\n".join(SYSTEM_NOTE.format(text=n) for n in notes)})
        rid = f"resp_{next(self.ids)}"
        self.active = asyncio.create_task(self._reply(rid))

    async def cancel(self, response_id=None, item_id=None, audio_end_ms=None):
        if self.active is not None and not self.active.done():
            self.active.cancel()

    async def _reply(self, rid):
        item = f"item_{next(self.ids)}"
        self._emit("response_started", response_id=rid)
        said: list[str] = []
        status = "completed"
        sentences: asyncio.Queue[str | None] = asyncio.Queue()
        try:
            if not self.messages or self.messages[-1]["role"] != "user":
                return  # nothing new to answer (an empty turn)
            speaker = asyncio.create_task(self._speak(rid, item, sentences, said))
            try:
                await self._generate(sentences)
            finally:
                await sentences.put(None)
            await speaker
        except asyncio.CancelledError:
            status = "cancelled"
        except Exception as e:  # noqa: BLE001 - one failed reply must not end the call
            status = "failed"
            self._emit("error", text=f"cascaded reply failed: {e}")
        finally:
            for task in asyncio.all_tasks():
                if task.get_name() == f"speak-{rid}" and not task.done():
                    task.cancel()
            if said:
                self.messages.append({"role": "assistant", "content": " ".join(said)})
            self._emit("response_done", response_id=rid, status=status,
                       data={"response": {"id": rid, "status": status}})

    async def _generate(self, sentences):
        body = {"model": self.llm_model, "stream": True, "temperature": 0.7, "max_tokens": 200,
                "chat_template_kwargs": NO_THINKING,
                "messages": [{"role": "system", "content": self.instructions}, *self.messages]}
        split = SentenceSplitter()
        async with self.http.post(f"{self.llm_url}/chat/completions", json=body) as resp:
            resp.raise_for_status()
            async for raw in resp.content:
                line = raw.decode("utf-8", "replace").strip()
                if not line.startswith("data:"):
                    continue
                data = line[5:].strip()
                if data == "[DONE]":
                    break
                delta = (json.loads(data).get("choices") or [{}])[0].get("delta", {}).get("content") or ""
                for sentence in split.push(delta):
                    await sentences.put(sentence)
        for sentence in split.flush():
            await sentences.put(sentence)

    async def _speak(self, rid, item, sentences, said):
        asyncio.current_task().set_name(f"speak-{rid}")
        while (sentence := await sentences.get()) is not None:
            body = {"model": self.tts_model, "voice": self.voice, "input": sentence, "response_format": "pcm",
                    "stream": True}
            first = True
            carry = b""
            async with self.http.post(f"{self.tts_url}/audio/speech", json=body,
                                      headers=self.node_auth.headers(self.tts_url)) as resp:
                self.node_auth.check(resp.status, self.tts_url)
                resp.raise_for_status()
                async for chunk in resp.content.iter_chunked(AUDIO_CHUNK):
                    data = carry + chunk
                    whole = len(data) - len(data) % 2  # keep 16-bit samples whole
                    data, carry = data[:whole], data[whole:]
                    if not data:
                        continue
                    if first:
                        # The words are reported as their audio starts, so the
                        # transcript follows what is heard, as the Realtime talker's does.
                        self._emit("transcript", response_id=rid, item_id=item,
                                   text=(" " if said else "") + sentence)
                        said.append(sentence)
                        first = False
                    self._emit("audio", response_id=rid, item_id=item, audio=data)
