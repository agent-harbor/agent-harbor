# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The staged call's server: one WebSocket per page, one call at a time (VUC-D1.2).

A page (the WebUI's /labs/call-demo, D1.4) connects to `GET /call-demo/ws`
and waits. A call is staged by the page itself or from a shell
(`POST /call-demo/ring`, ../call-demo/ring.sh); every connected page rings.
The page that answers owns the call: only then is a CallConductor
(call_mode.py) made and the page's microphone frames accepted. While the
call rings, its parts are prepared (warming, the operator's request of
2026-11-26): the talker connects and prefills the brief, and a cascaded
talker primes its chat model's prompt cache and TTS, so the opening is not
cold. Nothing is captured while it rings; a ring that ends unanswered
releases what was prepared. `warm=False` prepares at Answer instead. Decline, Later and "Text me instead" end the ring with nothing
captured (specs/Voice-Channel.md, "WebUI And Desktop Voice Surfaces").

Page protocol. Text messages are JSON; binary messages are audio.

    page -> server
      {"type": "stage", "kind": "urgent"|"call_request", "delay_s": 0..300, "talker": "minicpm"|"cascade"}
      {"type": "answer", "call_id": ...}
      {"type": "decline"|"later"|"text_me", "call_id": ...}
      {"type": "hangup"}
      {"type": "ping", "id", "t"}               the page's round-trip probe, answered with a pong
      {"type": "player_stats", "player": {...}, "samples": [{"age_ms", "buffered_secs"}], "ws": {...}}
                                                the page's playback and connection, every 2 s and at the end:
                                                player = {underruns, underrun_secs, context_rate, base_latency,
                                                output_latency, lead_secs}; samples = its buffer level, age_ms
                                                before this message; ws = {rtt_ms, jitter_ms}
                                                (both kept in the call record's "audio")
      binary: microphone PCM16 mono at 16 kHz, any whole number of samples;
              accepted only during the call this page answered
      (ping and player_stats are heard only from the page in the call; others are ignored)
    server -> page
      {"type": "hello", "kinds": [...], "pages": n}     n: the pages connected, this one included
      {"type": "pages", "count": n}               when a page connects or goes (window 2: two tabs rang)
      {"type": "warming", "state": "preparing"|"ready"|"failed", "talker", "secs"?, "error"?}
                                                  the staged call's parts being prepared (the cold-start guard)
      {"type": "ring", "call_id", "kind", "talker", "title", "situation", "why_now"?, "questions", "brief"}
      {"type": "ring_ended", "call_id", "outcome": "declined"|"later"|"text_me"|"answered_elsewhere"}
      {"type": "state"|"transcript"|"finding"|"timing"|"decision"|"ended", ...}   (call_mode.CallConductor events)
      {"type": "pong", "id", "t"}                the ping's id and t, unchanged
      {"type": "error", "message"}
      binary: the talker's audio, PCM16 mono at 24 kHz, 20 ms per message, at real-time pace

The call's parts (talker, STT, brain, turn detector) come from a factory, so
the tests run the same server on the fake talker. Running it for real is
../call-demo/run.sh.
"""

from __future__ import annotations

import asyncio
import contextlib
import itertools
import json
import time
from dataclasses import dataclass, field
from pathlib import Path
from typing import Awaitable, Callable

from aiohttp import WSMsgType, web

from audio_io import FRAME_BYTES
from call_mode import KINDS, CallConductor, WsOutput, talker_is_shared
from talker_prompts import brief_item
from call_record import CallRecord

# The live responders the page can choose per call (answers of 2026-11-25,
# Q2 (c)): the speech-to-speech talker, or STT -> chat model -> TTS (cascade.py).
TALKERS = ("minicpm", "cascade")

MAX_RING_DELAY_S = 300
RING_TIMEOUT_S = 45  # Voice-Channel.md [voice.call] ring_timeout_s
VERDICT_TIMEOUT_S = 180.0  # the thinking assistant's final verdict, after the call (Claude Code may take a while)


@dataclass
class Parts:
    """What one call runs on. `close()` releases all of it."""

    args: object
    talker: object
    stt: object
    brain: object
    detector: object
    timeline: object

    async def close(self, keep_brain=False):
        """Close every part; with keep_brain, all but the brain (its verdict is still to come)."""
        with contextlib.suppress(Exception):
            await self.talker.close()
        for part in (self.stt, None if keep_brain else self.brain):
            if part is not None:
                with contextlib.suppress(Exception):
                    await part.close()
        close = getattr(self.detector, "close", None)
        if close is not None:
            with contextlib.suppress(Exception):
                close()


@dataclass
class Brief:
    """The staged call's brief, as the page shows it and the call uses it."""

    kind: str
    title: str
    situation: str
    questions: list
    markdown: str
    summary: str
    why_now: str | None = None
    identifiers: list = field(default_factory=list)  # the STT prompt for the call


@dataclass
class Ring:
    call_id: str
    kind: str
    brief: Brief
    talker: str = "minicpm"
    record: CallRecord | None = None
    answered_by: object = None
    conductor: CallConductor | None = None
    parts: Parts | None = None
    output: WsOutput | None = None
    tasks: list = field(default_factory=list)
    prepared: asyncio.Task | None = None  # the parts, prepared while it rings (warming)
    warm: dict | None = None  # what warming took: {"secs", "ok", "error"?, the talker's own parts}
    pending_audio: bytearray = field(default_factory=bytearray)
    sampler: object = None  # host_load.HostSampler, while the call runs


PartsFactory = Callable[[str, Brief, str], Awaitable[Parts]]
BriefProvider = Callable[[str], Brief]


class CallServer:
    def __init__(self, parts_factory: PartsFactory, brief_provider: BriefProvider, *,
                 max_duration: float = 600.0, ring_timeout: float = RING_TIMEOUT_S, records=None, static_dir=None,
                 log=print, warm: bool = True, host_sampler=None, keep_warm=None, keep_warm_every: float = 240.0):
        self.parts_factory = parts_factory
        self.warm = warm
        # While any page is open, `keep_warm()` (an async callable) runs at once and then
        # every keep_warm_every seconds, so the model is not cold when a call is answered
        # (window 3b: gpu-server-001 took 26 s to warm a cold model). None: never.
        self.keep_warm = keep_warm
        self.keep_warm_every = keep_warm_every
        self._keeping_warm: asyncio.Task | None = None
        # host_load.HostSampler factory taking the sink (a sample -> None), or None: no host samples.
        self.host_sampler = host_sampler
        self.warm_log: list[dict] = []  # each ring's warming, newest last
        self.brief_provider = brief_provider
        self.max_duration = max_duration
        self.ring_timeout = ring_timeout
        self.records = records  # the call records' root (call_record.py), or None to keep none
        # The WebUI's prebuilt static bundle (VITE_AH_LABS=1), served on the same
        # origin as the WebSocket; None serves no page (tests, a dev server's proxy).
        self.static_dir = None if static_dir is None else Path(static_dir).resolve()
        self.log = log
        self.pages: set[web.WebSocketResponse] = set()
        self.ring: Ring | None = None
        self.ids = itertools.count(1)
        self._staging: asyncio.Task | None = None
        self.calls: list[dict] = []  # the call records: id, kind, outcome, times, end reason
        self.verdicts: set[asyncio.Task] = set()  # verdicts still being written after their call ended
        self.verdict_timeout = VERDICT_TIMEOUT_S

    def app(self) -> web.Application:
        app = web.Application()
        app.router.add_get("/call-demo/ws", self.page)
        app.router.add_post("/call-demo/ring", self.ring_endpoint)
        app.router.add_get("/call-demo/health", self.health)
        if self.static_dir is not None:
            app.router.add_get("/{path:.*}", self.static)
        return app

    async def static(self, request):
        """A file of the bundle, or index.html for a client route (a path with
        no file extension). Paths are resolved and must stay inside the bundle."""
        rel = request.match_info["path"]
        target = (self.static_dir / rel).resolve()
        if not target.is_relative_to(self.static_dir):
            raise web.HTTPNotFound()
        if target.is_file():
            return web.FileResponse(target)
        if "." in Path(rel).name:
            raise web.HTTPNotFound()
        return web.FileResponse(self.static_dir / "index.html")

    # -- HTTP -----------------------------------------------------------------
    async def health(self, _request):
        return web.json_response({"pages": len(self.pages), "ringing": self._ringing(),
                                  "in_call": self._in_call()})

    async def ring_endpoint(self, request):
        try:
            body = await request.json()
        except (json.JSONDecodeError, UnicodeDecodeError):
            body = {}
        problem = await self.stage(body.get("kind", "urgent"), body.get("delay_s", 0), body.get("talker", "minicpm"))
        if problem:
            return web.json_response({"error": problem}, status=409 if "already" in problem else 400)
        return web.json_response({"staged": True, "pages": len(self.pages)})

    # -- staging --------------------------------------------------------------
    def _ringing(self):
        return self.ring is not None and self.ring.conductor is None

    def _in_call(self):
        return self.ring is not None and self.ring.conductor is not None

    async def stage(self, kind, delay_s, talker="minicpm") -> str | None:
        """Ring every page after `delay_s`; a problem string when refused."""
        if kind not in KINDS:
            return f"kind must be one of {', '.join(KINDS)}"
        if talker not in TALKERS:
            return f"talker must be one of {', '.join(TALKERS)}"
        try:
            delay = float(delay_s)
        except (TypeError, ValueError):
            return "delay_s must be a number"
        if not 0 <= delay <= MAX_RING_DELAY_S:
            return f"delay_s must be between 0 and {MAX_RING_DELAY_S}"
        if self.ring is not None or (self._staging is not None and not self._staging.done()):
            return "a call is already staged, ringing or in progress"
        if not self.pages:
            return "no page is connected to ring"
        self._staging = asyncio.create_task(self._ring_after(kind, delay, talker))
        return None

    async def _ring_after(self, kind, delay, talker):
        brief = self.brief_provider(kind)
        # Call ids are unique across restarts too, since each names a record directory.
        ring = Ring(call_id=f"call-{time.strftime('%Y%m%d-%H%M%S')}-{next(self.ids)}", kind=kind, brief=brief,
                    talker=talker)
        if self.warm:
            # Warming starts when the call is staged, so a ring delay is lead time too.
            ring.prepared = asyncio.create_task(self._prepare(ring))
        try:
            await asyncio.sleep(delay)
        except asyncio.CancelledError:
            await self._release_prepared(ring)
            raise
        self.ring = ring
        self.calls.append({"call_id": ring.call_id, "kind": kind, "talker": talker, "rang": time.time()})
        message = {"type": "ring", "call_id": ring.call_id, "kind": kind, "talker": talker, "title": brief.title,
                   "situation": brief.situation, "questions": brief.questions, "brief": brief.markdown}
        if brief.why_now:
            message["why_now"] = brief.why_now
        self.log(f"ringing {ring.call_id} ({kind}) on {len(self.pages)} page(s)")
        await self._broadcast(message)
        # The unanswered ring ends on its own task: staging is over once it rings.
        ring.tasks.append(asyncio.create_task(self._unanswered_after(ring)))

    async def _keep_warm_loop(self):
        while self.pages:
            try:
                await self.keep_warm()
            except Exception as e:  # noqa: BLE001 - a failed keep-warm is logged; the next one may work
                self.log(f"keep-warm failed: {e}")
            await asyncio.sleep(self.keep_warm_every)

    async def _prepare(self, ring) -> Parts:
        """The call's parts, made and warmed while it rings: the talker
        connected with the brief prefilled (and, for a cascaded talker, its
        model's prompt cache and TTS woken). Raises what the factory raises."""
        t0 = time.monotonic()
        warm = {"talker": ring.talker, "ok": False}
        ring.warm = warm
        self.warm_log.append(warm)
        await self._broadcast({"type": "warming", "state": "preparing", "talker": ring.talker})
        try:
            parts = await self.parts_factory(ring.kind, ring.brief, ring.talker)
            warm["connect_secs"] = round(time.monotonic() - t0, 3)
            if talker_is_shared(parts.talker):
                # Another client is on the talker: nothing goes into its model
                # (a second conversation would swap its KV cache); Answer refuses the call.
                warm["error"] = "the talker is in use by another client"
                return parts
            await parts.talker.inject_text(brief_item(ring.brief.summary), role="system", respond=False)
            if hasattr(parts.talker, "warm"):
                warm.update(await parts.talker.warm())
            warm["ok"] = "error" not in warm
            return parts
        except Exception as e:
            warm["error"] = f"{type(e).__name__}: {e}"[:300]
            raise
        finally:
            warm["secs"] = round(time.monotonic() - t0, 3)
            state = {"type": "warming", "state": "ready" if warm["ok"] else "failed", "talker": ring.talker,
                     "secs": warm["secs"]}
            if warm.get("error"):
                state["error"] = warm["error"]
            asyncio.get_running_loop().create_task(self._broadcast(state))

    @staticmethod
    async def _release_prepared(ring):
        """A ring that ends unanswered: stop its preparation, close what it made."""
        task, ring.prepared = ring.prepared, None
        if task is None:
            return
        if not task.done():
            task.cancel()
        try:
            parts = await task
        except BaseException:  # noqa: BLE001 - cancelled or failed: nothing to close
            return
        await parts.close()

    async def _unanswered_after(self, ring):
        await asyncio.sleep(self.ring_timeout)
        if self.ring is ring and ring.conductor is None and ring.answered_by is None:
            await self._end_ring("unanswered")

    async def _end_ring(self, outcome, except_page=None):
        ring, self.ring = self.ring, None
        if ring is None:
            return
        for task in ring.tasks:
            if task is not asyncio.current_task():
                task.cancel()
        self._record(ring.call_id, outcome=outcome)
        await self._release_prepared(ring)
        await self._broadcast({"type": "ring_ended", "call_id": ring.call_id, "outcome": outcome},
                              except_page=except_page)

    def _record(self, call_id, **data):
        for record in self.calls:
            if record["call_id"] == call_id:
                record.update(data)

    # -- the page -------------------------------------------------------------
    async def page(self, request):
        ws = web.WebSocketResponse(heartbeat=20, max_msg_size=1 << 20)
        await ws.prepare(request)
        self.pages.add(ws)
        if self.keep_warm is not None and (self._keeping_warm is None or self._keeping_warm.done()):
            self._keeping_warm = asyncio.create_task(self._keep_warm_loop())
        await ws.send_json({"type": "hello", "kinds": list(KINDS), "pages": len(self.pages)})
        await self._broadcast({"type": "pages", "count": len(self.pages)}, except_page=ws)
        try:
            async for msg in ws:
                if msg.type == WSMsgType.TEXT:
                    await self._on_text(ws, msg.data)
                elif msg.type == WSMsgType.BINARY:
                    await self._on_audio(ws, msg.data)
                elif msg.type == WSMsgType.ERROR:
                    break
        finally:
            self.pages.discard(ws)
            await self._broadcast({"type": "pages", "count": len(self.pages)})
            if self.ring is not None and self.ring.answered_by is ws:
                await self._finish("client_closed")
        return ws

    async def _on_text(self, ws, data):
        try:
            m = json.loads(data)
        except json.JSONDecodeError:
            await ws.send_json({"type": "error", "message": "not JSON"})
            return
        kind = m.get("type")
        if kind == "stage":
            problem = await self.stage(m.get("kind", "urgent"), m.get("delay_s", 0), m.get("talker", "minicpm"))
            if problem:
                await ws.send_json({"type": "error", "message": problem})
        elif kind == "answer":
            await self._answer(ws, m.get("call_id"))
        elif kind in ("decline", "later", "text_me"):
            if self._ringing() and m.get("call_id") == self.ring.call_id:
                await self._end_ring({"decline": "declined"}.get(kind, kind))
        elif kind == "hangup":
            if self.ring is not None and self.ring.answered_by is ws:
                await self._finish("client_closed")
        elif kind in ("ping", "player_stats"):
            ring = self.ring
            if ring is None or ring.answered_by is not ws or ring.conductor is None:
                return  # only the page in the call is measured
            if kind == "ping":
                await ws.send_json({"type": "pong", "id": m.get("id"), "t": m.get("t")})
            elif ring.record is not None:
                ring.record.page_stats(m)
        else:
            await ws.send_json({"type": "error", "message": f"unknown message type {kind!r}"})

    async def _on_audio(self, ws, data):
        ring = self.ring
        if ring is None or ring.answered_by is not ws or ring.conductor is None:
            return  # nothing is captured outside the call this page answered
        ring.pending_audio += data
        while len(ring.pending_audio) >= FRAME_BYTES:
            frame = bytes(ring.pending_audio[:FRAME_BYTES])
            del ring.pending_audio[:FRAME_BYTES]
            await ring.conductor.on_frame(frame)

    # -- the call -------------------------------------------------------------
    async def _answer(self, ws, call_id):
        ring = self.ring
        if ring is None or ring.call_id != call_id or ring.answered_by is not None:
            await ws.send_json({"type": "error", "message": "no such ringing call"})
            return
        ring.answered_by = ws
        answered_at = time.time()
        self._record(ring.call_id, answered=answered_at)
        await self._broadcast({"type": "ring_ended", "call_id": ring.call_id, "outcome": "answered_elsewhere"},
                              except_page=ws)

        def emit(event):
            if not ws.closed:
                asyncio.get_running_loop().create_task(self._send_json(ws, event))
            if event.get("type") == "ended":
                asyncio.get_running_loop().create_task(self._finish(event["reason"]))

        primed = ring.prepared is not None
        try:
            if primed:
                task, ring.prepared = ring.prepared, None
                parts = await task
            else:
                parts = await self.parts_factory(ring.kind, ring.brief, ring.talker)
        except Exception as e:  # noqa: BLE001 - reported to the page, the call does not open
            self.log(f"{ring.call_id}: the call's parts did not start: {e}")
            await self._send_json(ws, {"type": "error", "message": f"the call could not start: {e}"})
            await self._send_json(ws, {"type": "ended", "reason": "transport_lost"})
            self._record(ring.call_id, ended="transport_lost", error=str(e))
            self.ring = None
            return
        if talker_is_shared(parts.talker):
            await parts.close()
            await self._send_json(ws, {"type": "error", "message": "the talker is in use by another client"})
            await self._send_json(ws, {"type": "ended", "reason": "transport_lost"})
            self._record(ring.call_id, ended="transport_lost", error="talker shared")
            self.ring = None
            return
        ring.parts = parts
        if self.records is not None:
            try:
                ring.record = CallRecord(self.records, ring.call_id, kind=ring.kind, talker=ring.talker,
                                         brief_title=ring.brief.title)
            except OSError as e:  # the call goes on without a record, and the page is told
                self.log(f"{ring.call_id}: no call record: {e}")
                await self._send_json(ws, {"type": "error", "message": f"the call record could not be opened: {e}"})
        conductor = CallConductor(parts.args, parts.talker, parts.stt, parts.brain, parts.timeline, parts.detector,
                                  kind=ring.kind, summary=ring.brief.summary, emit=emit,
                                  max_duration=self.max_duration, stt_ids=ring.brief.identifiers, record=ring.record,
                                  primed=primed)
        if ring.record is not None:
            ring.record.data["brief"] = ring.brief.markdown  # what the facts said are checked against
            if ring.warm is not None:
                ring.record.data["warm"] = ring.warm
            if self.host_sampler is not None:
                record = ring.record

                def keep(sample, record=record):
                    sample = dict(sample, rel=round(max(0.0, sample["t"] - record.data["clock"]["wall0"]), 3))
                    record.data.setdefault("host_load", []).append(sample)

                ring.sampler = self.host_sampler(keep)
                ring.sampler.start()
        ring.conductor = conductor
        ring.output = WsOutput(conductor.player, lambda pcm: self._send_bytes(ws, pcm))
        ring.output.start()
        ring.tasks += [asyncio.create_task(conductor.talker_loop()), asyncio.create_task(conductor.ticker())]
        if parts.brain is not None:
            ring.tasks.append(asyncio.create_task(conductor.brain_loop()))
        await conductor.answer(at=answered_at)

    async def _finish(self, reason):
        """End the call (if any) and release everything it ran on."""
        ring = self.ring
        if ring is None:
            return
        self.ring = None
        record = next((r for r in self.calls if r["call_id"] == ring.call_id), None)
        if record is not None and "ended" not in record:
            record.update(ended=reason, ended_at=time.time())
        if ring.conductor is not None:
            await ring.conductor.end(reason)  # emits "ended" once; a repeat is a no-op
            await ring.conductor.close()
        if ring.output is not None:
            ring.output.stop()
        if ring.sampler is not None:
            ring.sampler.stop()
        for task in ring.tasks:
            if task is not asyncio.current_task():
                task.cancel()
        # The thinking assistant's verdict comes after the end, on its own task:
        # the talker is freed at once and the end never waits for the brain.
        verdict = (ring.parts is not None and ring.record is not None and ring.conductor is not None
                   and getattr(ring.parts.brain, "verdict", None) is not None)
        if ring.parts is not None:
            await ring.parts.close(keep_brain=verdict)
        if ring.record is not None:
            try:
                path = ring.record.close(ring.conductor)
                self.log(f"{ring.call_id}: call record {path}")
            except OSError as e:
                self.log(f"{ring.call_id}: call record not written: {e}")
        if verdict:
            task = asyncio.create_task(self._verdict(ring))
            self.verdicts.add(task)
            task.add_done_callback(self.verdicts.discard)
        self.log(f"{ring.call_id} ended: {reason}")

    async def _verdict(self, ring):
        """Ask the brain for the call's final verdict and keep it as verdict.md in
        the call record (the operator's addendum of 2026-11-26); its outcome goes
        into call.json, which is written again. The brain is closed after."""
        record, brain = ring.record, ring.parts.brain
        started = time.time()
        outcome = {"asked": started}
        try:
            reply = await asyncio.wait_for(
                brain.verdict(list(record.data.get("transcript", [])), list(ring.conductor.decisions),
                              timeout=self.verdict_timeout, open_items=list(ring.conductor.open_items)),
                self.verdict_timeout + 5)
            text = (reply.get("verdict") or "").strip()
            if reply.get("status") != "completed" or not text:
                raise RuntimeError(reply.get("error") or f"no verdict (status {reply.get('status')})")
            record.write_verdict(text + "\n")
            outcome.update(status="written", secs=round(time.time() - started, 3))
            self.log(f"{ring.call_id}: verdict.md written")
        except Exception as e:  # noqa: BLE001 - recorded; the call has already ended
            outcome.update(status="failed", error=f"{type(e).__name__}: {e}"[:300],
                           secs=round(time.time() - started, 3))
            self.log(f"{ring.call_id}: no verdict: {outcome['error']}")
        finally:
            with contextlib.suppress(Exception):
                await brain.close()
        record.data["verdict"] = outcome
        try:
            record.close(ring.conductor)
        except OSError as e:
            self.log(f"{ring.call_id}: call record not rewritten with the verdict: {e}")

    # -- sending --------------------------------------------------------------
    async def _broadcast(self, message, except_page=None):
        for ws in list(self.pages):
            if ws is not except_page:
                await self._send_json(ws, message)

    @staticmethod
    async def _send_json(ws, message):
        if not ws.closed:
            with contextlib.suppress(ConnectionError, RuntimeError):
                await ws.send_json(message)

    @staticmethod
    async def _send_bytes(ws, pcm):
        if not ws.closed:
            with contextlib.suppress(ConnectionError, RuntimeError):
                await ws.send_bytes(pcm)


# -- running it for real (../call-demo/run.sh) ---------------------------------

def demo_brief_provider(call_demo_dir):
    """The staged call's brief from ../call-demo/demo_brief.py (VUC-D1.1)."""
    import sys
    from pathlib import Path

    sys.path.insert(0, str(Path(call_demo_dir).resolve()))
    import demo_brief  # noqa: PLC0415 - a sibling prototype directory, imported by path

    def provide(kind):
        b = demo_brief.brief(kind)
        questions = [{"question": q.question, "options": [f"{o.label}. {o.description}" for o in q.options],
                      "recommendation": q.recommendation, "reason": q.reason} for q in b.questions]
        why_now = f"{b.why_now.text} {b.why_now.cost_of_waiting}" if b.why_now else None
        return Brief(kind=kind, title=b.title, situation=b.situation.replace("`", ""), questions=questions,
                     markdown=demo_brief.markdown(kind), summary=demo_brief.talker_summary(kind),
                     why_now=why_now, identifiers=list(demo_brief.IDENTIFIERS))

    return provide


def dir_brief_provider(brief_dir):
    """A brief written into a directory by ../call-demo/brief_from_session.py:
    situation.json (the writer's record), brief.md and summary.txt."""
    import re

    brief_dir = Path(brief_dir)
    record = json.loads((brief_dir / "situation.json").read_text())
    markdown = (brief_dir / "brief.md").read_text()
    summary = (brief_dir / "summary.txt").read_text().strip()
    inp = record.get("input") or {}

    def section(title):
        m = re.search(rf"^## {re.escape(title)}\s*\n(.*?)(?=^## |\Z)", markdown, flags=re.M | re.S)
        return m[1].strip() if m else ""

    question = re.sub(r"^[A-Z][A-Z0-9]*-Q\d+:\s*", "", inp.get("what_happened", "")).strip()
    rec = inp.get("recommendation") or {}
    questions = [{"question": question,
                  "options": [f"{o['id']}. {o['description']}" for o in inp.get("options", [])],
                  "recommendation": rec.get("option"), "reason": rec.get("reason")}]
    ids = re.findall(r"\b(?:[A-Z][A-Z0-9]*-)?(?:Q|M|AREQ)\d+\b", json.dumps(inp))
    ids += [r.get("head") for r in inp.get("repos", []) if r.get("head")]

    def provide(kind):
        why_now = None
        if kind == "urgent":
            why_now = section("Why now") or ("An agent session has stopped on this question and does no work "
                                             "until you answer it.")
        return Brief(kind=kind, title=record.get("title") or record.get("id", "call"),
                     situation=section("Situation") or inp.get("what_happened", ""), questions=questions,
                     markdown=markdown, summary=summary, why_now=why_now, identifiers=list(dict.fromkeys(ids)))

    return provide


def real_parts_factory(opts):
    """The call's real parts: the talker, STT and brain at opts' URLs, Silero VAD + Smart Turn."""
    from brain_client import BrainClient
    from call_mode import call_talker_instructions
    from conductor import parse_args
    from stt import make_stt
    from talkers import make_talker
    from timeline import Timeline
    from turns import TurnDetector

    async def make(kind, _brief, choice):
        args = parse_args(["--note-grace", str(opts.note_grace), "--vad-stop-secs", str(opts.vad_stop_secs),
                           "--smart-turn", opts.smart_turn, "--rebuffer-secs", str(opts.rebuffer_secs), "--quiet"])
        if choice == "cascade":
            from cascade import CascadedTalker

            talker = CascadedTalker(stt_url=opts.stt, llm_url=opts.llm, tts_url=opts.tts, stt_model=opts.stt_model,
                                    llm_model=opts.llm_model, voice=opts.tts_voice,
                                    instructions=call_talker_instructions(opts.name))
        else:
            talker = make_talker(opts.talker, instructions=call_talker_instructions(opts.name),
                                 prefill="incremental")
        stt = brain = None
        try:
            await talker.connect()
            stt = make_stt(opts.stt, opts.stt_model)
            if stt is not None:
                await stt.warm()
            if opts.brain != "none":
                brain = BrainClient(opts.brain, opts.name)
                if not await brain.check():
                    raise RuntimeError(f"no brain answers at {opts.brain}")
        except BaseException:
            await Parts(args, talker, stt, brain, None, None).close()
            raise
        detector = TurnDetector(vad_stop_secs=opts.vad_stop_secs, mode=opts.smart_turn, fallback_secs=3.0)
        return Parts(args=args, talker=talker, stt=stt, brain=brain, detector=detector,
                     timeline=Timeline(quiet=True))

    return make


def main(argv=None):
    import argparse
    from pathlib import Path

    here = Path(__file__).resolve().parent
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--host", default="127.0.0.1", help="listen address (the page reaches it through a tunnel)")
    ap.add_argument("--port", type=int, default=8790)
    ap.add_argument("--talker", required=True, help="the talker's Realtime WebSocket URL")
    ap.add_argument("--stt", required=True, help="the STT service URL (POST /v1/audio/transcriptions), or none")
    ap.add_argument("--stt-model", help="the STT model field")
    ap.add_argument("--llm", help="the cascaded talker's chat model, OpenAI-compatible base URL (.../v1)")
    ap.add_argument("--llm-model", default="local-default")
    ap.add_argument("--tts", help="the cascaded talker's TTS, OpenAI-compatible base URL (.../v1)")
    ap.add_argument("--tts-voice", default="af_heart")
    ap.add_argument("--records", default=str(Path.home() / "call-demo.noindex" / "records"),
                    help="where call records are kept (0700); 'none' keeps none")
    ap.add_argument("--static", help="the WebUI's prebuilt bundle to serve (built elsewhere with VITE_AH_LABS=1)")
    ap.add_argument("--brain", default="http://127.0.0.1:8787", help="the brain's URL (../brain/run.sh), or none")
    ap.add_argument("--name", default="Harbor", help="the Manager's name")
    ap.add_argument("--max-duration", type=float, default=600.0, metavar="SECS")
    ap.add_argument("--note-grace", type=float, default=0.6)
    # Window 2's MiniCPM-o blips: the talker sends whole 0.48 s chunks (12 speech tokens of
    # 40 ms) and can fall behind real time, so playback ran dry between chunks and resumed
    # at every one. A stalled reply resumes with more than one chunk in hand: fewer, longer
    # pauses instead of a stutter (audio_io.Player; tests/test_call_mode.py). 0: at once.
    ap.add_argument("--rebuffer-secs", type=float, default=0.6)
    # The turn end chosen for production: VAD stop 0.6 s, Smart Turn as a
    # veto (Voice-Channel.md, Persistent Voice Call Contract, step 3).
    ap.add_argument("--vad-stop-secs", type=float, default=0.6)
    ap.add_argument("--smart-turn", choices=["off", "gate", "veto"], default="veto")
    ap.add_argument("--sample-hosts", default="",
                    help="hosts whose load is sampled read-only over ssh during a call (comma-separated)")
    ap.add_argument("--sample-http", default="talker=http://gpu-server-002.home.arpa:8770/health,"
                                             "llm=http://gpu-server-001.home.arpa:8080/slots",
                    help="name=URL status endpoints sampled over HTTP during a call (comma-separated; '' none)")
    ap.add_argument("--sample-every", type=float, default=15.0, metavar="SECS")
    ap.add_argument("--keep-warm-every", type=float, default=240.0, metavar="SECS",
                    help="while a page is open, keep the cascade's model warm this often (0: never)")
    ap.add_argument("--no-warm", action="store_true",
                    help="prepare the talker at Answer, not while the call rings (for the before/after)")
    ap.add_argument("--brief-dir", help="stage calls from a brief written by ../call-demo/brief_from_session.py "
                                        "(situation.json, brief.md, summary.txt) instead of the demo brief")
    ap.add_argument("--call-demo-dir", default=str(here.parent / "call-demo"))
    opts = ap.parse_args(argv)

    from loguru import logger

    from host_load import HostSampler

    logger.remove()  # pipecat's analyzers log at DEBUG through loguru
    logger.add(__import__("sys").stderr, level="WARNING")
    briefs = dir_brief_provider(opts.brief_dir) if opts.brief_dir else demo_brief_provider(opts.call_demo_dir)

    async def keep_warm():
        """One token from the cascade's chat model, with the system prompt every call starts with."""
        import aiohttp

        from call_mode import call_talker_instructions
        from cascade import NO_THINKING

        body = {"model": opts.llm_model, "stream": False, "max_tokens": 1, "cache_prompt": True,
                "chat_template_kwargs": NO_THINKING,
                "messages": [{"role": "system", "content": call_talker_instructions(opts.name)}]}
        async with aiohttp.ClientSession(timeout=aiohttp.ClientTimeout(total=120)) as http:
            async with http.post(f"{opts.llm.rstrip('/')}/chat/completions", json=body) as resp:
                resp.raise_for_status()
                await resp.read()
    server = CallServer(real_parts_factory(opts), briefs,
                        max_duration=opts.max_duration, records=None if opts.records == "none" else opts.records,
                        static_dir=opts.static, warm=not opts.no_warm,
                        keep_warm=keep_warm if opts.llm and opts.keep_warm_every > 0 else None,
                        keep_warm_every=opts.keep_warm_every,
                        host_sampler=lambda sink: HostSampler(
                            [h for h in opts.sample_hosts.split(",") if h], every=opts.sample_every, sink=sink,
                            http=dict(p.split("=", 1) for p in opts.sample_http.split(",") if "=" in p)))
    print(f"call-demo server on http://{opts.host}:{opts.port}/call-demo/ws (talker {opts.talker}, "
          f"STT {opts.stt}, brain {opts.brain})", flush=True)
    web.run_app(server.app(), host=opts.host, port=opts.port, print=None)


if __name__ == "__main__":
    main()
