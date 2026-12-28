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
      {"type": "stage", "kind": "urgent"|"call_request", "delay_s": 0..300, "talker": <an id from hello's talkers>}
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
      {"type": "hello", "kinds": [...], "pages": n, "talkers": [{"id", "label"}]}
                                                  n: the pages connected, this one included; talkers: the
                                                  choices this server offers (talker_choices.public)
      {"type": "pages", "count": n}               when a page connects or goes (window 2: two tabs rang)
      {"type": "warming", "state": "preparing"|"ready"|"failed", "talker", "secs"?, "error"?}
                                                  the staged call's parts being prepared (the cold-start guard)
      {"type": "ring", "call_id", "kind", "talker", "title", "situation", "why_now"?, "questions", "brief"}
      {"type": "ring_ended", "call_id", "outcome": "declined"|"later"|"text_me"|"answered_elsewhere"}
      {"type": "state"|"transcript"|"finding"|"timing"|"decision"|"ended", ...}   (call_mode.CallConductor events)
      {"type": "pong", "id", "t"}                the ping's id and t, unchanged
      {"type": "error", "message"}
      binary: the talker's audio, PCM16 mono at 24 kHz, 20 ms per message, at real-time pace

An inbox call (`items_provider`, the CLI's --brief-dirs; specs/Voice-Channel.md
§ The Inbox Voice Mode, approved 2026-11-26) goes through several briefs in
one call, in the arm and order staged:

    page -> server   {"type": "stage", ..., "arm"?: "reset"|"long", "order"?: [permutation of the briefs]}
    server -> page   {"type": "hello", ..., "items": n, "arms": [...]}
                     {"type": "ring", ..., "items": [titles in the call's order], "arm"}
                     {"type": "item", "n", "of", "title", "brief"}   each item as it begins
                     {"type": "item_done", "reason": "decided"|"user_next"|"user_skip"|"user_back",
                      "decisions"}  (call_mode)
                     {"type": "item_brief", "n", "applied": bool}   to the hub only: the answer to its
                      item_brief (the engine's frames, below); false when item n had already opened,
                      so it stays on the brief it opened with

An item ends once its decision is confirmed or the user says "next"
(call_mode.wants_next); the call ends after the last item (agent_completed).
The long arm keeps one talker conversation and one assistant session, and
gives each next item as a new brief and a transition. The reset arm gives
each item a fresh talker and a fresh assistant session (prepared ahead,
with the item's opening made ahead, where the talker allows it), a "so far" stitch, and the earlier items'
transcripts in items-so-far.md for the assistant to read on demand. Each
item gets its own verdict (verdict-<n>.md: the one that stands, so the confirmed one
while a reopened item's new verdict is reviewed; that revision is
verdict-<n>.revision.md until it is confirmed or discarded), and the record keeps the arm,
the order and each item's boundaries ("items") for call_analysis.py.

The call engine (VCP-1b; specs/Voice-Channel.md § Persistent Voice Call
Contract, "The call engine of the product's calls", approved 2026-11-27, and
"The prepared opening", approved 2026-11-28). The hub drives the product's
calls here, one WebSocket per call; it owns staging, ringing and the surfaces,
so the engine has no ring, no ring timeout and no pages. On only with a bearer
token (--engine: dev_credentials.py, file call-engine-token), compared in
constant time; without one, /engine/ answers 404. Everything else answers on
the loopback only. One call at a time, labs or engine.

    GET /engine/talkers                 -> [{"id", "label"}], the default (cascade) first
    GET /engine/calls/{call_id}         WebSocket; call_id names the call's record
                                        (1-128 of A-Z a-z 0-9 . _ -)
    hub -> engine
      {"type": "prepare", "kind": "urgent"|"call_request"|"inbox", "talker"?, "title", "situation"?,
       "why_now"?, "questions"?, "brief", "summary", "identifiers"?, "terms"?, "summary_bg"?,
       "items"?: [{"title", "brief", "summary", "situation"?, "identifiers"?, "terms"?}],
       "arm"?: "reset"|"long", "order"?: [permutation], "record"?: {"keep_audio": bool},
       "delegated"?: bool, "review"?: {"verdict_review"?: "per_item"|"at_end", "read_back"?: bool,
       "advance"?: "auto"|"command"|"both"}}
                                        items take "delegated"? too. true: the user has delegated
                                        the decision (a standing authorization the hub holds), so
                                        a verdict that records one is sent as decided
                                        when the call starts ringing: the talker is warmed and the
                                        opening made; "brief" goes to the thinking assistant, "summary"
                                        to the talker, "identifiers" and "terms" to the STT prompt; an
                                        inbox call's items replace "brief", in "order" (default random,
                                        recorded); no talker: the cascade. "review" (VCP-M1j,
                                        verdict_review.py): how the verdicts are reviewed in the call;
                                        the hub sets read_back from the surface and read_back_verdicts.
                                        Defaults at_end, false, command; without it, the engine reviews
                                        nothing in the call and an item ends on its decision
      {"type": "answer"}                the call starts; audio is taken only after it
      binary: microphone PCM16 mono at 16 kHz
      {"type": "hangup", "reason"?}     before the answer it ends the ring; after, the call, with
                                        "reason" when it is one of the call's end reasons (the hub
                                        sends user_requested for the user's Hang up, API.md), else
                                        client_closed
      {"type": "ping", "id", "t"} | {"type": "player_stats", ...}   the answering surface's, as the page's
      {"type": "verdict_answer", "n", "action": "confirm"|"discard"|"later"|"undo"|"change", "text"?}
                                        a verdict answered on a screen or a remote: kept in the record;
                                        it ends a pending read-back of it (confirmed anywhere is
                                        confirmed everywhere), else it is applied to the verdict's state
      {"type": "next"|"back"|"skip"}    the inbox commands (Voice-Channel.md § Moving between items):
                                        the item ends at once (a command never waits); while a verdict
                                        is read back, "next" is asked about. skip: no verdict for the
                                        item; back: the item before reopens, its confirmed verdict
                                        standing until a new one is confirmed. Also spoken, as the
                                        whole utterance, when "review" is set
      {"type": "review", "read_back": bool}   the surface changed: read verdicts back or not, from now
      {"type": "item_brief", "n", "brief", "summary", "identifiers"?, "terms"?}
                                        a later brief for item n (1-based, in the call's order) of an
                                        inbox call (Voice-Channel.md § The Inbox Voice Mode → Briefs):
                                        an item not yet open takes it, and what was prepared from the
                                        old brief is prepared again (item 1 while it rings, the reset
                                        arm's next item); an item already open stays on its brief.
                                        Absent identifiers or terms are none, as in prepare
    engine -> hub
      {"type": "warming", "state": "preparing"|"ready"|"failed", "talker", "opening":
       "preparing"|"ready"|"failed"|"none", "secs"?, "opening_secs"?, "error"?}
      the call's events, as the page gets them (state, transcript, finding, brain, timing with
      prepared on the opening's, decision, open, item, item_done, ended), and pong
      {"type": "verdict", "n": null|item, "state": "written"|"failed", "text"?, "error"?,
       "confidence"?: null|{"level": "high"|"medium"|"low", "turns": [n]}, "delegated"?: bool}
                                        after the end, once the verdict is written (if the socket is open);
                                        a written one carries its confidence (null when it states no
                                        level) and delegated: true when the call or item was delegated
                                        and the verdict records a decision (verdict_fields.py). With
                                        review per_item, an item's verdict is sent when the item ends,
                                        before the next opens; at_end with read_back, after the last
                                        item, before the call ends. A call request's or urgent call's
                                        (n null), with read_back, after an end phrase, before the call
                                        ends (Voice-Read-Back.md § What Is Read Back, "When a call's
                                        verdict is read back"); hang up meanwhile leaves it to confirm
      {"type": "readback", "n": null|item, "text"}   the engine's words, said by the talker word for
                                        word: a verdict read back (the short form; "Recorded: …" for a
                                        delegated one), "Done. Say undo to take it back.", a question
                                        after doubt or "next", "Next, item k of N: <title>", or "One
                                        moment: noting the decision." before a single call's verdict
      {"type": "verdict_state", "n", "state": "confirmed"|"discarded"|"later"|"amended"|"undone"|
       "revision_discarded", "text"?, "confidence"?, "delegated"?}
                                        a verdict's review: amended carries the new text and fields
                                        (a correction, or a reopened item's new verdict); undone, an
                                        undo within 10 s of a confirm, a discard or a delegated record,
                                        with the text under review again; revision_discarded, a reopened
                                        item's new verdict discarded, with the confirmed text that stands.
                                        A hub's verdict_answer goes to its own n: to the read-back only
                                        when that is the verdict being read back
      item_done's "reason" is also user_skip or user_back
      {"type": "item_brief", "n", "applied": bool}   the answer to item_brief: false when item n was
                                        already open, so the brief changed nothing
      {"type": "done"}                  the last frame: the call or its ring has ended, its verdicts are
                                        written, and none of them waits to be confirmed. While one does,
                                        the engine keeps the connection for the answer, which it records
      {"type": "error", "message"}      a frame refused; the call goes on. A prepare refused as busy
                                        closes the socket too (1013, try again later)
      binary: the talker's audio, PCM16 mono at 24 kHz, 20 ms per message
    The socket closing ends the ring (hub_closed) or the call (client_closed). A
    shutdown closes it with 1001 (going away).

The call's parts (talker, STT, brain, turn detector) come from a factory, so
the tests run the same server on the fake talker. Running it for real is
../call-demo/run.sh.
"""

from __future__ import annotations

import asyncio
import contextlib
import hmac
import ipaddress
import itertools
import json
import random
import re
import time
from dataclasses import dataclass, field
from pathlib import Path
from typing import Awaitable, Callable

from aiohttp import WSCloseCode, WSMsgType, web

from audio_io import FRAME_BYTES
from call_mode import END_REASONS, LANGUAGES, KINDS, CallConductor, WsOutput, item_context, talker_is_shared
from talker_prompts import brief_item
from call_record import CallRecord
from talker_choices import BUILT_IN, find, public
from talker_choices import DEFAULT as DEFAULT_TALKER
from verdict_fields import verdict_fields
from verdict_review import (AUTO_ADVANCE_SECS, UNDO_SECS, ReviewSettings, VerdictLedger, parse_inbox_command,
                            parse_verdict_answer, read_back_text)

# The live responders the page can choose per call (answers of 2026-11-25,
# Q2 (c)): the built-in ones, plus any from --talkers (talker_choices.py; VMP's
# Bulgarian cascades, 2026-11-27).
TALKERS = tuple(c.id for c in BUILT_IN)
# The STT model of a Bulgarian cascade that names none: the Bulgarian test's best
# condition (large-v3, language=bg, the identifier prompt with its hint).
BG_STT_MODEL = "Systran/faster-whisper-large-v3"


def summary_for(brief, language: str) -> str:
    """The brief summary a talker in `language` gets: the brief's Bulgarian one for a
    Bulgarian call when it has one (the demo brief does), else the brief's own (the
    talker replies in Bulgarian from an English brief)."""
    if language == "bg" and getattr(brief, "summary_bg", None):
        return brief.summary_bg
    return brief.summary

MAX_RING_DELAY_S = 300
RING_TIMEOUT_S = 45  # Voice-Channel.md [voice.call] ring_timeout_s
VERDICT_TIMEOUT_S = 180.0  # the thinking assistant's final verdict, after the call (Claude Code may take a while)
# An inbox call's arms (Voice-Channel.md § The Inbox Voice Mode, the experiment):
# one long call through every item, or a reset per item (the working design).
ARMS = ("reset", "long")
HISTORY_FILE = "items-so-far.md"  # the earlier items' transcripts, for a reset item's assistant
# The hub's call ids name the call's record directory: a safe file name.
ENGINE_CALL_ID = re.compile(r"[A-Za-z0-9][A-Za-z0-9._-]{0,127}")
ENGINE_KINDS = (*KINDS, "inbox")  # "inbox": an inbox call, its items in `prepare` (the kind of its openings: call_request)
VERDICT_ANSWERS_FILE = "verdict-answers.json"  # the user's review of the verdicts, from the hub


@dataclass
class Parts:
    """What one call runs on. `close()` releases all of it."""

    args: object
    talker: object
    stt: object
    brain: object
    detector: object
    timeline: object
    warm: dict | None = None  # what preparing these parts took (CallServer._prepare)
    opening_prepared: bool = False  # an opening was made ahead on this talker (CallServer._prepare_opening)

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
    # The project's glossary terms the brief uses, each once, in glossary order: the
    # terms its writer was told to keep (call-demo/brief_from_session.py, terms.json).
    # The Bulgarian STT prompt leads with them (VUC, approved 2026-11-28); none keeps
    # the glossary prompt.
    terms: list = field(default_factory=list)
    summary_bg: str | None = None  # the summary in Bulgarian, for a Bulgarian talker (summary_for)
    # The user has delegated this decision (Voice-Channel.md, "How it ends": a narrow
    # standing authorization), so a verdict that records one is sent as decided
    # (verdict_fields.py). Only the hub knows it; prepare's "delegated", default false.
    delegated: bool = False


@dataclass
class Ring:
    call_id: str
    kind: str
    brief: Brief
    talker: str = DEFAULT_TALKER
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
    # An inbox call (Voice-Channel.md § The Inbox Voice Mode): its briefs in the
    # call's order, the arm, the order chosen, the current item (0-based), its
    # conductor's own tasks, the next item's parts prepared ahead, what each
    # item did (the record's "items"), and how the page's events are sent.
    items: list = field(default_factory=list)
    arm: str | None = None
    order: list | None = None
    item_idx: int = 0
    item_tasks: list = field(default_factory=list)
    next_prepared: asyncio.Task | None = None
    # Items the call has moved to: from the moment _go_to reads an item's brief, before the
    # reset arm's seconds of closing the old talker and preparing the new one, so an
    # item_brief in that gap is answered applied: false (it is too late for the talker).
    opening: set = field(default_factory=set)
    brain_session: asyncio.Task | None = None  # the first item's assistant session, made while it rings
    opening_prepared: bool = False  # the call's opening was made while it rang (Voice-Channel.md, "The prepared opening")
    item_info: list = field(default_factory=list)
    old_brains: list = field(default_factory=list)
    emit: object = None
    answered_at: float | None = None
    # A call the hub drives through the engine endpoint: its socket, which gets
    # everything the labs pages would (warming, the call's events and audio); the
    # pages see nothing of it. None: a labs call.
    engine: object = None
    keep_audio: bool = True  # the user's turns kept as WAVs in the record (prepare's record.keep_audio)
    verdict_answers: list = field(default_factory=list)
    # The verdict review in the call (VCP-M1j; verdict_review.py): prepare's `review`, or
    # None (the engine as it was: verdicts after the call, nothing read back); each
    # verdict's state; the verdicts written while the call ran (n -> outcome); and, while
    # the engine waits for an answer, the answers as they come (voice, screen or command).
    review: ReviewSettings | None = None
    ledger: VerdictLedger = field(default_factory=VerdictLedger)
    written: dict = field(default_factory=dict)
    answers: asyncio.Queue | None = None
    # The verdict being read back, as (n,), while its read-back waits: a hub's answer goes
    # to it only when it is for that n. And the items "back" reopened, whose verdict is
    # still to be written again (the confirmed one stands meanwhile).
    reading: tuple | None = None
    reopened: set = field(default_factory=set)
    # The call's events on their way to the surface; whether the call (or its ring) has
    # ended and its verdicts are written; and whether the hub was told `done`.
    sending: set = field(default_factory=set)
    over: bool = False
    done: bool = False


PartsFactory = Callable[[str, Brief, str], Awaitable[Parts]]
BriefProvider = Callable[[str], Brief]


class CallServer:
    def __init__(self, parts_factory: PartsFactory, brief_provider: BriefProvider, *,
                 max_duration: float = 600.0, ring_timeout: float = RING_TIMEOUT_S, records=None, static_dir=None,
                 log=print, warm: bool = True, host_sampler=None, keep_warm=None, keep_warm_every: float = 240.0,
                 items_provider=None, talkers=None, engine_token: str | None = None,
                 review_undo_secs: float = UNDO_SECS, auto_advance_secs: float = AUTO_ADVANCE_SECS):
        self.parts_factory = parts_factory
        # The verdict review's times (verdict_review.py): the spec's 10 s undo and 3 s
        # before the next item; settable so tests need not wait for them.
        self.review_undo_secs = review_undo_secs
        self.auto_advance_secs = auto_advance_secs
        # The engine endpoint's bearer token (dev_credentials: call-engine-token), or None:
        # the endpoint is off and answers 404.
        self.engine_token = engine_token
        self.engines: set[web.WebSocketResponse] = set()  # the hub's open call sockets
        self.talkers = list(talkers) if talkers is not None else list(BUILT_IN)  # talker_choices.TalkerChoice
        # An inbox call's briefs (kind -> [Brief]), or None: every call has one brief.
        self.items_provider = items_provider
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

    def _language(self, talker: str):
        """The call language (call_mode.CallLanguage) of a talker choice: its `language` option."""
        chosen = find(self.talkers, talker)
        return LANGUAGES[chosen.language if chosen is not None else "en"]

    def app(self) -> web.Application:
        app = web.Application(middlewares=[self._labs_loopback_only])
        app.router.add_get("/engine/talkers", self.engine_talkers)
        app.router.add_get("/engine/calls/{call_id}", self.engine_call)
        app.router.add_get("/call-demo/ws", self.page)
        app.router.add_post("/call-demo/ring", self.ring_endpoint)
        app.router.add_get("/call-demo/health", self.health)
        if self.static_dir is not None:
            app.router.add_get("/{path:.*}", self.static)
        app.on_shutdown.append(self._on_shutdown)
        return app

    async def _on_shutdown(self, _app):
        """The server is stopping (SIGTERM): close every page, so its handler ends and
        a call in progress finishes as the page closing would. aiohttp closes the port,
        then waits for open handlers and never closes a WebSocket itself; in window 4b
        an open page kept the server alive after SIGTERM until it was killed.
        https://docs.aiohttp.org/en/stable/web_advanced.html#graceful-shutdown"""
        for ws in [*self.pages, *self.engines]:
            with contextlib.suppress(Exception):
                await ws.close(code=WSCloseCode.GOING_AWAY, message=b"server shutting down")

    @web.middleware
    async def _labs_loopback_only(self, request, handler):
        """Everything but the engine endpoint is the labs prototype's, unauthenticated:
        it answers only on the loopback (a page reaches it through a tunnel), even when
        the server listens wider for the hub."""
        if not request.path.startswith("/engine/") and not _is_loopback(request.remote):
            raise web.HTTPForbidden(text="the labs endpoints answer on the loopback only")
        return await handler(request)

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
        problem = await self.stage(body.get("kind", "urgent"), body.get("delay_s", 0),
                                   body.get("talker", DEFAULT_TALKER), arm=body.get("arm"), order=body.get("order"))
        if problem:
            return web.json_response({"error": problem}, status=409 if "already" in problem else 400)
        return web.json_response({"staged": True, "pages": len(self.pages)})

    # -- staging --------------------------------------------------------------
    def _ringing(self):
        return self.ring is not None and self.ring.conductor is None

    def _in_call(self):
        return self.ring is not None and self.ring.conductor is not None

    async def stage(self, kind, delay_s, talker=DEFAULT_TALKER, arm=None, order=None) -> str | None:
        """Ring every page after `delay_s`; a problem string when refused.

        For an inbox call (items_provider): `arm` is "long" or "reset" (the
        default, the working design), and `order` a permutation of the items'
        indexes (default: a random one, recorded in the call record)."""
        if kind not in KINDS:
            return f"kind must be one of {', '.join(KINDS)}"
        if find(self.talkers, talker) is None:
            return f"talker must be one of {', '.join(c.id for c in self.talkers)}"
        if self.items_provider is not None:
            arm = arm or "reset"
            if arm not in ARMS:
                return f"arm must be one of {', '.join(ARMS)}"
            n = len(self.items_provider(kind))
            if order is None:
                order = random.sample(range(n), n)
            elif not isinstance(order, list) or sorted(order) != list(range(n)):
                return f"order must be a permutation of 0..{n - 1}"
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
        self._staging = asyncio.create_task(self._ring_after(kind, delay, talker, arm, order))
        return None

    async def _ring_after(self, kind, delay, talker, arm=None, order=None):
        items = []
        if self.items_provider is not None:
            briefs = self.items_provider(kind)
            items = [briefs[i] for i in order]
        brief = items[0] if items else self.brief_provider(kind)
        # Call ids are unique across restarts too, since each names a record directory.
        ring = Ring(call_id=f"call-{time.strftime('%Y%m%d-%H%M%S')}-{next(self.ids)}", kind=kind, brief=brief,
                    talker=talker, items=items, arm=arm if items else None, order=order if items else None)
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
        message = {"type": "ring", "call_id": ring.call_id, "kind": kind, "talker": talker,
                   "talker_label": find(self.talkers, talker).label, "title": brief.title,
                   "situation": brief.situation, "questions": brief.questions, "brief": brief.markdown}
        if brief.why_now:
            message["why_now"] = brief.why_now
        if ring.items:
            message.update(items=[b.title for b in ring.items], arm=ring.arm)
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

    async def _prepare(self, ring, brief=None, opening=None) -> Parts:
        """The call's parts, made and warmed while it rings: the talker
        connected with the brief prefilled (and, for a cascaded talker, its
        model's prompt cache and TTS woken). Raises what the factory raises.

        With `brief`, an inbox call's next item, prepared while the current one
        is discussed: the pages are not told, and what warming took is kept on
        the parts (`parts.warm`) for that item's record. With `opening` too (the
        reset arm's next item), that item's opening is made ahead from this note
        (Voice-Channel.md, "The prepared opening": "a later item's opening is made
        while the item before it is discussed")."""
        t0 = time.monotonic()
        announce = brief is None
        brief = brief or ring.brief
        warm = {"talker": ring.talker, "ok": False}
        if announce:
            ring.warm = warm
            self.warm_log.append(warm)
            chosen = find(self.talkers, ring.talker)
            # A cascade makes its opening ahead; a speech-to-speech talker opens live.
            warm["opening"] = "preparing" if chosen is not None and chosen.kind == "cascade" else "none"
            await self._tell(ring, {"type": "warming", "state": "preparing", "talker": ring.talker,
                                    "opening": warm["opening"]})
        parts = None
        try:
            parts = await self.parts_factory(ring.kind, brief, ring.talker)
            parts.warm = warm
            warm["connect_secs"] = round(time.monotonic() - t0, 3)
            if talker_is_shared(parts.talker):
                # Another client is on the talker: nothing goes into its model
                # (a second conversation would swap its KV cache); Answer refuses the call.
                warm["error"] = "the talker is in use by another client"
                return parts
            if announce and ring.items and parts.brain is not None and hasattr(parts.brain, "prepare_session"):
                # The first item's fresh assistant session (window 4b), beside the talker's warming.
                ring.brain_session = asyncio.create_task(parts.brain.prepare_session())
            await parts.talker.inject_text(brief_item(summary_for(brief, self._language(ring.talker).code)),
                                           role="system", respond=False)
            if hasattr(parts.talker, "warm"):
                warm.update(await parts.talker.warm())
            warm["ok"] = "error" not in warm
            if announce or opening is not None:
                await self._prepare_opening(ring, parts, warm, t0, note=opening)
            return parts
        except BaseException as e:
            if not isinstance(e, asyncio.CancelledError):
                warm["error"] = f"{type(e).__name__}: {e}"[:300]
            # Parts the factory made and nobody will get: a preparation released while it
            # warmed (the user went back, the ring ended) or one that failed after the talker
            # connected. A prepared talker holds a talker session until it is closed.
            if parts is not None:
                with contextlib.suppress(Exception):
                    await parts.close()
            raise
        finally:
            warm["secs"] = round(time.monotonic() - t0, 3)
            if announce:
                state = {"type": "warming", "state": "ready" if warm["ok"] else "failed", "talker": ring.talker,
                         "secs": warm["secs"], "opening": warm.get("opening", "none")}
                if warm.get("error"):
                    state["error"] = warm["error"]
                asyncio.get_running_loop().create_task(self._tell(ring, state))

    def _call_opening(self, ring) -> str:
        """The system item the call opens with: an inbox call's first item's, else the kind's."""
        return self._first_item_opening(ring) if ring.items else self._language(ring.talker).opening(ring.kind)

    async def _prepare_opening(self, ring, parts, warm, t0, note=None):
        """Make an opening ahead (Voice-Channel.md, "The prepared opening", approved
        2026-11-28): its words and speech, unheard until the conductor releases them. A
        talker that cannot (MiniCPM-o, no separate TTS) opens live, as before.

        Without `note`, the call's opening, made while it rings: its state also goes to
        the pages as one more `warming`. With `note`, the reset arm's next item's
        opening, made from that note while the item before it is discussed: its state
        stays in `warm`, the item's record. `parts.opening_prepared` says whether the
        conductor that runs on these parts has an opening to release."""
        prepare = getattr(parts.talker, "prepare_response", None)
        if prepare is None or not warm["ok"]:
            warm["opening"] = "none" if prepare is None else "failed"
            return
        await parts.talker.inject_text(note or self._call_opening(ring), role="system", respond=False)
        await prepare()
        parts.opening_prepared = True
        if note is None:
            ring.opening_prepared = True
        warm["opening"] = "preparing"

        async def made():
            while not parts.talker.prepared_done():
                if parts.talker.prepared is None:  # answered and released before it was made
                    return
                await asyncio.sleep(0.05)
            warm["opening"] = "failed" if parts.talker.prepared_failed() else "ready"
            warm["opening_secs"] = round(time.monotonic() - t0, 3)
            if note is not None:
                return
            if self.ring is ring or ring.conductor is None:
                await self._tell(ring, {"type": "warming", "state": "ready", "talker": ring.talker,
                                        "secs": warm.get("secs"), "opening": warm["opening"],
                                        "opening_secs": warm["opening_secs"]})

        ring.tasks.append(asyncio.create_task(made()))

    @staticmethod
    async def _release_prepared(ring):
        """A ring that ends unanswered: stop its preparation, close what it made."""
        task, ring.prepared = ring.prepared, None
        await CallServer._release_task(task)
        session, ring.brain_session = ring.brain_session, None
        if session is not None and not session.done():
            session.cancel()  # a session the brain made anyway is its spare, for the next fresh item

    @staticmethod
    async def _release_task(task):
        """Stop a preparation task and close the parts it made, if any."""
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
        if ring.engine is None:  # the hub ended an engine ring itself: it needs no word of it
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
        hello = {"type": "hello", "kinds": list(KINDS), "pages": len(self.pages), "talkers": public(self.talkers)}
        if self.items_provider is not None:
            hello.update(items=len(self.items_provider("call_request")), arms=list(ARMS))
        await ws.send_json(hello)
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
            problem = await self.stage(m.get("kind", "urgent"), m.get("delay_s", 0), m.get("talker", DEFAULT_TALKER),
                                       arm=m.get("arm"), order=m.get("order"))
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
            await self._on_measure(ws, m)
        else:
            await ws.send_json({"type": "error", "message": f"unknown message type {kind!r}"})

    async def _on_measure(self, ws, m):
        """A ping or player_stats from the page (or the hub's surface) in the call."""
        ring = self.ring
        if ring is None or ring.answered_by is not ws or ring.conductor is None:
            return  # only the page in the call is measured
        if m.get("type") == "ping":
            await ws.send_json({"type": "pong", "id": m.get("id"), "t": m.get("t")})
        elif ring.record is not None:
            ring.record.page_stats(m)

    async def _on_audio(self, ws, data):
        ring = self.ring
        if ring is None or ring.answered_by is not ws or ring.conductor is None:
            return  # nothing is captured outside the call this page answered
        ring.pending_audio += data
        while len(ring.pending_audio) >= FRAME_BYTES:
            frame = bytes(ring.pending_audio[:FRAME_BYTES])
            del ring.pending_audio[:FRAME_BYTES]
            await ring.conductor.on_frame(frame)

    # -- the engine endpoint (VCP-1b): the hub's side ---------------------------
    def _authorized(self, request) -> bool:
        """The hub's `Authorization: Bearer <token>`, compared in constant time
        (hmac.compare_digest), so how long a refusal takes says nothing of the token."""
        scheme, _, given = request.headers.get("Authorization", "").partition(" ")
        if scheme.lower() != "bearer" or not given:
            return False
        return hmac.compare_digest(given.strip().encode(), self.engine_token.encode())

    def _engine_gate(self, request):
        """404 while the engine is off (no token configured); 401 without the token."""
        if self.engine_token is None:
            raise web.HTTPNotFound()
        if not self._authorized(request):
            raise web.HTTPUnauthorized(headers={"WWW-Authenticate": "Bearer"})

    async def engine_talkers(self, request):
        """`GET /engine/talkers`: the talkers this engine runs, [{id, label}], default first."""
        self._engine_gate(request)
        return web.json_response(public(self.talkers))

    async def engine_call(self, request):
        """`GET /engine/calls/{call_id}`: one WebSocket per call, from the hub (see the module doc)."""
        self._engine_gate(request)
        call_id = request.match_info["call_id"]
        if not ENGINE_CALL_ID.fullmatch(call_id) or call_id.endswith("."):
            raise web.HTTPBadRequest(text="the call id must be 1-128 of A-Z a-z 0-9 . _ -, not starting with .")
        ws = web.WebSocketResponse(heartbeat=20, max_msg_size=1 << 20)
        await ws.prepare(request)
        self.engines.add(ws)
        mine: dict = {"ring": None}  # this socket's call, once prepared
        try:
            async for msg in ws:
                if msg.type == WSMsgType.TEXT:
                    await self._on_engine_text(ws, call_id, mine, msg.data)
                elif msg.type == WSMsgType.BINARY:
                    await self._on_audio(ws, msg.data)
                elif msg.type == WSMsgType.ERROR:
                    break
        finally:
            self.engines.discard(ws)
            ring = mine["ring"]
            if ring is not None and self.ring is ring:
                if ring.answered_by is ws:
                    await self._finish("client_closed")
                else:
                    await self._end_ring("hub_closed")
        return ws

    async def _on_engine_text(self, ws, call_id, mine, data):
        try:
            m = json.loads(data)
        except json.JSONDecodeError:
            await ws.send_json({"type": "error", "message": "not JSON"})
            return
        kind = m.get("type") if isinstance(m, dict) else None
        ring = mine["ring"]
        if kind == "prepare":
            if ring is not None:
                await ws.send_json({"type": "error", "message": "this call is already prepared"})
                return
            try:
                ring = self._engine_ring(call_id, m, ws)
            except ValueError as e:
                await ws.send_json({"type": "error", "message": str(e)})
                return
            if self.ring is not None or (self._staging is not None and not self._staging.done()):
                await ws.send_json({"type": "error", "message": "busy: the engine has a call staged, ringing or "
                                                                "in progress (one call at a time)"})
                # Nothing can come of this call: the hub learns that now, not at the answer.
                await ws.close(code=WSCloseCode.TRY_AGAIN_LATER, message=b"busy")
                return
            mine["ring"] = self.ring = ring
            self.calls.append({"call_id": ring.call_id, "kind": ring.kind, "talker": ring.talker,
                               "rang": time.time(), "via": "engine"})
            self.log(f"preparing {ring.call_id} ({ring.kind}) for the hub")
            if self.warm:
                ring.prepared = asyncio.create_task(self._prepare(ring))
        elif kind in ("answer", "hangup", "ping", "player_stats", "verdict_answer"):
            if ring is None:
                await ws.send_json({"type": "error", "message": f"{kind} before prepare"})
            elif kind == "answer":
                await self._answer(ws, ring.call_id)
            elif kind == "hangup":
                if self.ring is ring:
                    if ring.answered_by is ws:
                        await self._finish(_hangup_reason(m))
                    else:
                        await self._end_ring("hub_hangup")
                        await self._over(ring)
            elif kind == "verdict_answer":
                await self._on_verdict_answer(ring, m)
            else:
                await self._on_measure(ws, m)
        elif kind == "item_brief":
            await self._on_item_brief(ws, ring, m)
        elif kind in ("next", "back", "skip"):
            # The inbox commands (Voice-Channel.md § Moving between items, approved 2026-11-30 by ZK).
            if ring is None or ring.conductor is None or not ring.items:
                await ws.send_json({"type": "error", "message": f"{kind} outside an inbox call"})
            elif ring.answers is not None:
                ring.answers.put_nowait(("command", kind, None))  # a read-back waits: asked about, or ignored
            else:
                ring.conductor.command(kind)
        elif kind == "review":
            if ring is None or ring.review is None or not isinstance(m.get("read_back"), bool):
                await ws.send_json({"type": "error", "message": "review needs a prepared review and read_back: bool"})
            else:  # the surface changed (a companion display appeared or went): read back or not, from now on
                ring.review = ReviewSettings(ring.review.verdict_review, m["read_back"], ring.review.advance)
        else:
            await ws.send_json({"type": "error", "message": f"unknown message type {kind!r}"})

    def _engine_ring(self, call_id, m, ws) -> Ring:
        """The Ring a `prepare` frame describes; ValueError naming what is wrong."""
        kind = m.get("kind", "urgent")
        if kind not in ENGINE_KINDS:
            raise ValueError(f"kind must be one of {', '.join(ENGINE_KINDS)}")
        talker = m.get("talker") or DEFAULT_TALKER
        if find(self.talkers, talker) is None:
            raise ValueError(f"talker must be one of {', '.join(c.id for c in self.talkers)}")
        record = m.get("record") or {}
        if not isinstance(record, dict) or not isinstance(record.get("keep_audio", True), bool):
            raise ValueError("record.keep_audio must be true or false")
        items, arm, order = [], None, None
        if kind == "inbox":
            raw = m.get("items")
            if not isinstance(raw, list) or not raw:
                raise ValueError("an inbox call needs items: [{title, brief, summary, identifiers?, terms?}]")
            given = [_engine_brief(it, "call_request", f"items[{i}].") for i, it in enumerate(raw)]
            arm = m.get("arm") or "reset"
            if arm not in ARMS:
                raise ValueError(f"arm must be one of {', '.join(ARMS)}")
            order = m.get("order")
            if order is None:
                order = random.sample(range(len(given)), len(given))  # recorded: the experiment's
            elif not isinstance(order, list) or sorted(order) != list(range(len(given))):
                raise ValueError(f"order must be a permutation of 0..{len(given) - 1}")
            items = [given[i] for i in order]
            kind = "call_request"  # an inbox call opens as a call request does
        review = ReviewSettings.from_prepare(m["review"]) if m.get("review") is not None else None
        brief = items[0] if items else _engine_brief(m, kind, "")
        return Ring(call_id=call_id, kind=kind, brief=brief, talker=talker, items=items, arm=arm, order=order,
                    engine=ws, keep_audio=record.get("keep_audio", True), review=review)

    async def _on_item_brief(self, ws, ring, m):
        """A later brief for an inbox call's item (Voice-Channel.md § The Inbox Voice Mode →
        Briefs; operator decision, 2026-12-17):
        the hub passes each brief on as it is written.
        An item that has not opened takes it, and whatever was prepared from the old brief
        is prepared again; an item already open stays on what it opened with. Either way
        the hub is told whether it was applied."""
        if ring is None:
            await self._send_json(ws, {"type": "error", "message": "item_brief before prepare"})
            return
        if not ring.items:
            await self._send_json(ws, {"type": "error", "message": "item_brief outside an inbox call"})
            return
        n, of = m.get("n"), len(ring.items)
        if not isinstance(n, int) or isinstance(n, bool) or not 1 <= n <= of:
            await self._send_json(ws, {"type": "error", "message": f"item_brief.n must be an item of the call: 1 to {of}"})
            return
        old = ring.items[n - 1]
        try:
            # The brief, its summary, identifiers and terms are the frame's; the item's
            # title, questions and delegation stay the ones `prepare` gave it.
            new = _engine_brief({"title": old.title, "situation": old.situation, "questions": old.questions,
                                 "why_now": old.why_now, "delegated": old.delegated, "brief": m.get("brief"),
                                 "summary": m.get("summary"), "identifiers": m.get("identifiers", []),
                                 "terms": m.get("terms", [])}, old.kind, "item_brief.")
        except ValueError as e:
            await self._send_json(ws, {"type": "error", "message": str(e)})
            return
        opened = (any(info["n"] == n for info in ring.item_info) or n in ring.opening
                  or (n == 1 and ring.answered_by is not None))
        await self._send_json(ws, {"type": "item_brief", "n": n, "applied": not opened})
        if opened:
            return
        ring.items[n - 1] = new
        if n == 1:
            ring.brief = new
            if ring.prepared is not None:  # the call rings, prepared from the old brief: prepare it again
                await self._release_prepared(ring)
                ring.prepared = asyncio.create_task(self._prepare(ring))
        elif ring.next_prepared is not None and n - 1 == ring.item_idx + 1:
            # The reset arm's next item, prepared ahead from the old brief.
            task, ring.next_prepared = ring.next_prepared, None
            await self._release_task(task)
            ring.next_prepared = asyncio.create_task(self._prepare_ahead(ring, n - 1))

    async def _on_verdict_answer(self, ring, m):
        """A verdict answered on a screen or a remote. While its read-back is pending, the
        answer ends it (a verdict confirmed anywhere is confirmed everywhere); otherwise it
        is applied to the verdict's state. Either way it is kept in the record."""
        n, action = m.get("n"), m.get("action")
        if action not in ("confirm", "discard", "later", "undo", "change") or (n is not None and not isinstance(n, int)):
            await self._send_json(ring.engine, {"type": "error", "message": "verdict_answer needs n and an action: "
                                                "confirm, discard, later, undo or change"})
            return
        self._keep_verdict_answer(ring, m, "screen")
        if ring.answers is not None and ring.reading == (n,):
            ring.answers.put_nowait(("screen", action, m.get("text")))
        elif n in ring.ledger.entries and action != "change":
            # Another card's answer, or one while no read-back waits ("Next, item k of N"
            # listens too): applied to its own verdict, never to the one being read back.
            await self._answer_verdict(ring, n, action)
            await self._say_done(ring)

    async def _answer_verdict(self, ring, n, action) -> list:
        """An answer applied to verdict `n`: the hub told, and the record's files kept
        in step with what stands. The frames it sent (none when it changed nothing)."""
        frames = ring.ledger.answer(n, action)
        for frame in frames:
            await self._tell_engine(ring, frame)
        if frames:
            self._keep_verdict_files(ring, n)
            # The item's outcome carries the fields of the verdict that is kept: a discarded
            # revision's are replaced by the standing verdict's again.
            if n in ring.written and ring.ledger.fields(n) is not None:
                ring.written[n].update(ring.ledger.fields(n))
        return frames

    @staticmethod
    def _write_verdict_files(ring, n):
        """verdict-<n>.md holds the verdict that stands; a reopened item's new verdict,
        until it is confirmed or discarded, is verdict-<n>.revision.md beside it."""
        stands, revision = ring.ledger.kept(n)
        ring.record.write_verdict(stands, item=n)
        ring.record.write_verdict_revision(revision, item=n)

    def _keep_verdict_files(self, ring, n):
        """The files kept in step with an answer or an amendment; a failure is logged and
        the review goes on (the hub has the verdict's state)."""
        if ring.record is None:
            return
        try:
            self._write_verdict_files(ring, n)
        except OSError as e:
            self.log(f"{ring.call_id}: verdict {n} not written: {e}")

    def _keep_verdict_answer(self, ring, m, source):
        """The user's review of a verdict, kept in the call's record for the Manager; the
        engine relays nothing itself."""
        n, action = m.get("n"), m.get("action")
        if action not in ("confirm", "discard", "later", "undo", "change") or (n is not None and not isinstance(n, int)):
            return
        ring.verdict_answers.append({"n": n, "action": action, "text": m.get("text"), "source": source,
                                     "t": round(time.time(), 3)})
        if ring.record is not None:
            try:
                ring.record.write_private(VERDICT_ANSWERS_FILE, json.dumps(ring.verdict_answers, indent=1))
            except OSError as e:
                self.log(f"{ring.call_id}: verdict answers not written: {e}")

    # -- the call -------------------------------------------------------------
    async def _answer(self, ws, call_id):
        ring = self.ring
        if ring is None or ring.call_id != call_id or ring.answered_by is not None:
            await ws.send_json({"type": "error", "message": "no such ringing call"})
            return
        ring.answered_by = ws
        answered_at = time.time()
        self._record(ring.call_id, answered=answered_at)
        if ring.engine is None:
            await self._broadcast({"type": "ring_ended", "call_id": ring.call_id, "outcome": "answered_elsewhere"},
                                  except_page=ws)

        def emit(event):
            if not ws.closed:
                sending = asyncio.get_running_loop().create_task(self._send_json(ws, event))
                ring.sending.add(sending)
                sending.add_done_callback(ring.sending.discard)
            if event.get("type") == "ended":
                asyncio.get_running_loop().create_task(self._finish(event["reason"]))
            elif event.get("type") == "item_done":
                # Tracked, so the call's end cancels a transition still waiting (a read-back's answer).
                ring.tasks.append(asyncio.get_running_loop().create_task(self._next_item(ring, event)))

        ring.emit = emit
        ring.answered_at = answered_at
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
            await self._over(ring)
            return
        if talker_is_shared(parts.talker):
            await parts.close()
            await self._send_json(ws, {"type": "error", "message": "the talker is in use by another client"})
            await self._send_json(ws, {"type": "ended", "reason": "transport_lost"})
            self._record(ring.call_id, ended="transport_lost", error="talker shared")
            self.ring = None
            await self._over(ring)
            return
        ring.parts = parts
        if self.records is not None:
            try:
                ring.record = CallRecord(self.records, ring.call_id, kind=ring.kind, talker=ring.talker,
                                         brief_title=ring.brief.title)
            except OSError as e:  # the call goes on without a record, and the page is told
                self.log(f"{ring.call_id}: no call record: {e}")
                await self._send_json(ws, {"type": "error", "message": f"the call record could not be opened: {e}"})
        if ring.record is not None:
            ring.record.keep_audio = ring.keep_audio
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
        if ring.items:
            await self._open_item(ring, 0, parts)
        await self._start_conductor(ring, parts, primed=primed, at=answered_at)
        if ring.items:
            self._prepare_next_item(ring)

    async def _start_conductor(self, ring, parts, *, primed, at, opening=None, stitch=None, opening_prepared=None):
        """Run a conductor on `parts` for the ring's current brief, and answer it.
        An inbox call's reset arm starts one per item, each from its own talker.
        `opening_prepared`: whether `parts` hold an opening made ahead (default: the
        call's own opening, made while it rang, for the call's first conductor)."""
        if opening_prepared is None:
            opening_prepared = ring.opening_prepared and opening is None
        brief = ring.items[ring.item_idx] if ring.items else ring.brief
        max_duration = self.max_duration
        if max_duration and ring.answered_at:
            max_duration = max(1.0, max_duration - (time.time() - ring.answered_at))  # the call's, not the item's
        conductor = CallConductor(parts.args, parts.talker, parts.stt, parts.brain, parts.timeline, parts.detector,
                                  kind=ring.kind, summary=summary_for(brief, self._language(ring.talker).code),
                                  language=self._language(ring.talker), emit=ring.emit, max_duration=max_duration,
                                  stt_ids=brief.identifiers, stt_terms=brief.terms, record=ring.record, primed=primed,
                                  multi=bool(ring.items),
                                  opening=opening if opening is not None or not ring.items
                                  else self._first_item_opening(ring),
                                  stitch=stitch, opening_prepared=opening_prepared)
        ring.opening_prepared = False  # the call's own opening is released once
        ring.parts = parts
        ring.conductor = conductor
        ws = ring.answered_by
        ring.output = WsOutput(conductor.player, lambda pcm: self._send_bytes(ws, pcm))
        ring.output.start()
        conductor.commands = ring.review is not None
        if not ring.items:
            conductor.before_end = lambda: self._read_back_before_close(ring)
        ring.item_tasks = [asyncio.create_task(conductor.talker_loop()), asyncio.create_task(conductor.ticker())]
        if parts.brain is not None:
            ring.item_tasks.append(asyncio.create_task(conductor.brain_loop()))
        await conductor.answer(at=at)

    def _first_item_opening(self, ring) -> str:
        """An inbox call's first item opens with the call's opening and, in English, where the
        call stands (item_context: window 4a's talker said "Goodbye." after item 1). The
        Bulgarian item texts are VMP's (talker_prompts_bg)."""
        language = self._language(ring.talker)
        opening = language.opening(ring.kind)
        return opening + " " + item_context(1, len(ring.items)) if language.code == "en" else opening

    # -- an inbox call's items (Voice-Channel.md § The Inbox Voice Mode) -----------
    async def _open_item(self, ring, idx, parts):
        """Item `idx` (0-based) begins: the record says so, the assistant gets its brief,
        and the page is told which item of how many."""
        ring.item_idx = idx
        brief, n, of = ring.items[idx], idx + 1, len(ring.items)
        info = {"n": n, "title": brief.title, "brief": brief.markdown, "started_rel": None, "ended_rel": None,
                "end_reason": None, "decisions": [], "open": []}
        if parts.warm is not None and idx and ring.arm == "reset":
            info["warm"] = parts.warm  # this item's own talker, prepared ahead or at the switch
        ring.item_info.append(info)
        if ring.record is not None:
            ring.record.item = n
            info["started_rel"] = ring.record.rel(time.time())
            ring.record.data.update(arm=ring.arm, order=ring.order, items=ring.item_info)
        brain = parts.brain
        if brain is not None and hasattr(brain, "item"):
            if idx == 0 and ring.brain_session is not None:
                task, ring.brain_session = ring.brain_session, None
                try:
                    await task  # the switch takes the session it made; without it, it makes one
                except Exception as e:  # noqa: BLE001
                    self.log(f"{ring.call_id}: no assistant session prepared while it rang: {e}")
            # A call's first item is a fresh session too: one brain serves call after
            # call, and window 4b's verdicts judged the previous call's item when its
            # primed session got the new brief only as a pending switch.
            fresh = ring.arm == "reset" or idx == 0
            history = None
            if fresh and ring.record is not None:
                history = str(ring.record.write_private(HISTORY_FILE, self._history_text(ring)))
            try:
                await brain.item(n, brief.markdown, fresh, history=history)
            except Exception as e:  # noqa: BLE001 - the item goes on; its assistant may lack the brief
                self.log(f"{ring.call_id}: the assistant did not take item {n}: {e}")
                info["brain_error"] = f"{type(e).__name__}: {e}"[:200]
        if ring.answered_by is not None:
            await self._send_json(ring.answered_by, {"type": "item", "n": n, "of": of, "title": brief.title,
                                                     "brief": brief.markdown})

    @staticmethod
    def _history_text(ring) -> str:
        """The earlier items' transcripts, for a reset item's assistant to read on demand."""
        data = ring.record.data if ring.record is not None else {}
        lines = ["# This call's earlier items", ""]
        for info in ring.item_info[:-1] if ring.item_info else []:
            lines += [f"## Item {info['n']}: {info['title']}", ""]
            for e in data.get("transcript", []):
                if e.get("item") == info["n"]:
                    who = "User" if e.get("role") == "user" else "Caller"
                    lines.append(f"- {who}: {e.get('text')}")
            if info.get("decisions"):
                lines.append(f"- Decided: {' '.join(info['decisions'])}")
            lines.append("")
        return "\n".join(lines)

    def _prepare_next_item(self, ring):
        """While an item is discussed, prepare the next one: its assistant session (the
        reset arm) and, for a talker that serves several clients (the cascade), its
        talker. MiniCPM-o serves one conversation at a time (talker_is_shared), so its
        next talker is connected only once the current one is closed."""
        if ring.arm != "reset" or ring.item_idx + 1 >= len(ring.items):
            return
        brain = ring.parts.brain if ring.parts is not None else None
        if brain is not None and hasattr(brain, "prepare_session"):
            async def session():
                try:
                    await brain.prepare_session()
                except Exception as e:  # noqa: BLE001 - the switch makes one itself
                    self.log(f"{ring.call_id}: no assistant session prepared ahead: {e}")

            ring.tasks.append(asyncio.create_task(session()))
        chosen = find(self.talkers, ring.talker)
        if chosen is not None and chosen.kind == "cascade":
            ring.next_prepared = asyncio.create_task(self._prepare_ahead(ring, ring.item_idx + 1))

    def _prepare_ahead(self, ring, idx):
        """Item `idx` (0-based) of the reset arm, prepared while the one before it is
        discussed: its talker, with its brief and its opening made ahead."""
        return self._prepare(ring, brief=ring.items[idx],
                             opening=self._language(ring.talker).next_item(idx + 1, len(ring.items)))

    async def _prepare_after_close(self, ring, brief, tries=3, wait=1.0):
        """The next item's parts, made just after the last item's talker closed: a
        one-conversation talker may still count the old connection for a moment, so a
        talker reported shared is closed and asked for again."""
        for attempt in range(tries):
            parts = await self._prepare(ring, brief=brief)
            if not talker_is_shared(parts.talker):
                return parts
            await parts.close()
            if attempt + 1 < tries:
                await asyncio.sleep(wait)
        raise RuntimeError("the talker is in use by another client")

    async def _next_item(self, ring, event):
        """The current item is done (call_mode's item_done): its verdict is reviewed (with
        the review's per_item), then the call moves on, back, or ends after the last."""
        if self.ring is not ring or ring.conductor is None or ring.conductor.ended:
            return
        reason, review, conductor = event.get("reason"), ring.review, ring.conductor
        if reason == "user_back" and ring.item_idx == 0:
            # No item before the first (fleet-review-2, low 7): said, and the item goes on.
            conductor.item_done_sent = conductor.item_decided = False
            conductor.next_turn = conductor.next_reason = None
            await self._say(ring, None, "This is the first item.")
            return
        info = ring.item_info[-1]  # this visit of the current item
        if review is not None and reason == "decided" and review.advance == "command":
            # `command`: the item changes only on the user's command; its decision stands.
            conductor.item_done_sent = conductor.item_decided = False
            return
        info["end_reason"] = reason
        info["decisions"] = list(event.get("decisions") or [])
        if ring.record is not None:
            info["ended_rel"] = ring.record.rel(time.time())
            info["open"] = [o.get("question") for o in ring.record.data.get("open", []) if o.get("item") == info["n"]]
        n, idx, of = info["n"], ring.item_idx, len(ring.items)
        if reason == "user_back":
            # Back reopens the item before (the operator, 2026-12-12): its confirmed verdict
            # stands until a new one is confirmed, so its outcome is kept (a skip or a
            # hang-up leaves it as it was). This item is left with no verdict.
            target = max(idx - 1, 0)
            ring.ledger.reopen(target + 1)
            ring.reopened.add(target + 1)
            await self._go_to(ring, target)
            return
        if review is not None and review.verdict_review == "per_item" and reason != "user_skip":
            await self._review(ring, [n])
            if self.ring is not ring or conductor.ended:
                return
        if idx + 1 >= of:
            if review is not None and review.verdict_review == "at_end" and review.read_back:
                await self._review(ring, self._unreviewed(ring))
            if not conductor.ended:
                await conductor.end("agent_completed")
            return
        if (review is not None and reason == "decided" and review.advance in ("auto", "both")
                and not await self._announce_next(ring, idx + 1)):
            conductor.item_done_sent = conductor.item_decided = False  # "wait": the item goes on
            return
        await self._go_to(ring, idx + 1)

    async def _go_to(self, ring, idx):
        """Open item `idx` (0-based): the long arm's same conversation, or the reset arm's
        fresh talker and assistant session with the "so far" stitch."""
        ring.opening.add(idx + 1)  # opened from here on: its brief is read now (before any wait)
        brief = ring.items[idx]
        if ring.arm == "long":
            await self._open_item(ring, idx, ring.parts)
            await ring.conductor.next_item(summary_for(brief, self._language(ring.talker).code), idx + 1,
                                           len(ring.items))
            return
        old_conductor, old_parts, old_output = ring.conductor, ring.parts, ring.output
        ring.item_info[-1]["audio"] = old_conductor.audio_stats()
        for task in ring.item_tasks:
            task.cancel()
        await old_conductor.close()
        old_output.stop()
        await old_parts.close(keep_brain=True)
        if old_parts.brain is not None:
            ring.old_brains.append(old_parts.brain)
        task, ring.next_prepared = ring.next_prepared, None
        if task is not None and idx != ring.item_idx + 1:  # prepared for the item after, not this one (back)
            await self._release_task(task)
            task = None
        try:
            parts = await task if task is not None else await self._prepare_after_close(ring, brief)
        except Exception as e:  # noqa: BLE001 - the call cannot go on without a talker
            self.log(f"{ring.call_id}: item {idx + 1} could not start: {e}")
            if ring.answered_by is not None:
                await self._send_json(ring.answered_by,
                                      {"type": "error", "message": f"the next item could not start: {e}"})
            await old_conductor.end("transport_lost")  # its tasks are stopped; ending it ends the call
            return
        language = self._language(ring.talker)
        stitch = language.so_far([{"title": i["title"], "decisions": i["decisions"], "open": i["open"]}
                                  for i in ring.item_info], idx + 1, len(ring.items))
        await self._open_item(ring, idx, parts)
        await self._start_conductor(ring, parts, primed=True, at=time.time(),
                                    opening=language.next_item(idx + 1, len(ring.items)), stitch=stitch,
                                    opening_prepared=parts.opening_prepared)
        self._prepare_next_item(ring)

    # -- the verdict reviewed in the call (VCP-M1j; verdict_review.py) -----------------
    @staticmethod
    def _latest_visits(ring) -> list:
        """Each item's last visit, in the call's order (an item may be visited again: back)."""
        latest = {}
        for info in ring.item_info:
            latest[info["n"]] = info
        return [latest[n] for n in sorted(latest)]

    def _unreviewed(self, ring) -> list:
        """The items still to get a verdict: not written in the call, or reopened since,
        and not skipped (a reopened item skipped keeps the verdict it had)."""
        return [i["n"] for i in self._latest_visits(ring)
                if (i["n"] not in ring.written or i["n"] in ring.reopened) and i.get("end_reason") != "user_skip"]

    @staticmethod
    def _keep_outcome(ring, n, outcome):
        """Item `n`'s outcome; a failed new verdict does not replace one written before."""
        if outcome.get("status") != "written" and (ring.written.get(n) or {}).get("status") == "written":
            return
        ring.written[n] = outcome

    def _item_inputs(self, ring, n):
        """Item `n`'s transcript, decisions and open items; a single call's (n None) are the
        whole call's, as its verdict after the call is asked with (_verdict)."""
        data = ring.record.data if ring.record is not None else {}
        if n is None and not ring.items and ring.conductor is not None:
            return (list(data.get("transcript", [])), list(ring.conductor.decisions),
                    list(ring.conductor.open_items))
        return ([e for e in data.get("transcript", []) if e.get("item") == n],
                [d for d in data.get("decisions", []) if d.get("item") == n],
                [o for o in data.get("open", []) if o.get("item") == n])

    async def _review(self, ring, ns):
        """Write items `ns`' verdicts now, in the call, and read each back if the review says so."""
        brain = ring.parts.brain if ring.parts is not None else None
        if brain is None or getattr(brain, "verdict", None) is None or ring.record is None:
            return
        for n in ns:
            if ring.conductor is None or ring.conductor.ended:
                return
            transcript, decisions, open_items = self._item_inputs(ring, n)
            outcome = await self._one_verdict(ring, brain, item=n, transcript=transcript, decisions=decisions,
                                              open_items=open_items)
            self._keep_outcome(ring, n, outcome)
            ring.reopened.discard(n)
            if outcome.get("status") == "written" and ring.review.read_back:
                await self._read_back(ring, n)

    async def _read_back_before_close(self, ring):
        """A call request's or urgent call's verdict, read back before the call closes
        (Voice-Read-Back.md § What Is Read Back, "When a call's verdict is read back",
        approved 2026-12-18 by ZK, q25): run after the talker's reply to an end phrase,
        when the surface reads verdicts back (the review's read_back, as it is now). The
        call's end follows (call_mode). Hang up meanwhile ends the call at once; the
        verdict written by then stays to confirm, and is not asked again after the call."""
        brain = ring.parts.brain if ring.parts is not None else None
        if (ring.review is None or not ring.review.read_back or ring.conductor is None or ring.conductor.ended
                or brain is None or getattr(brain, "verdict", None) is None or ring.record is None):
            return
        # The user's words while the verdict is written are not a turn: the talker has
        # said goodbye, and must not answer them.
        ring.conductor.listening = lambda text: None
        try:
            await self._say(ring, None, "One moment: noting the decision.")
            await self._review(ring, [None])
        finally:
            self._stop_listening(ring)

    async def _say(self, ring, n, text):
        """The engine's words in the call: told to the hub as a `readback` event, and said by the talker."""
        await self._tell_engine(ring, {"type": "readback", "n": n, "text": text})
        await ring.conductor.say(text)

    async def _heard(self, ring, timeout=None):
        """The next answer while the engine listens: (source, action-or-text, text), or None
        when `timeout` passes or the call ends."""
        get = asyncio.ensure_future(ring.answers.get())
        ended = asyncio.ensure_future(ring.conductor.ended_event.wait())
        try:
            done, _ = await asyncio.wait({get, ended}, timeout=timeout, return_when=asyncio.FIRST_COMPLETED)
            return get.result() if get in done else None
        finally:
            for f in (get, ended):
                if not f.done():
                    f.cancel()

    def _listen(self, ring):
        ring.answers = asyncio.Queue()
        ring.conductor.listening = lambda text: ring.answers.put_nowait(("voice", text, None))

    def _stop_listening(self, ring):
        ring.answers = None
        if ring.conductor is not None:
            ring.conductor.listening = None

    async def _read_back(self, ring, n):
        """Read verdict `n` back and take the user's answer (Voice-Read-Back.md § What Is
        Read Back): confirm, change, discard, later; undo within the undo window; doubt is
        asked about and never confirms or discards; "next" while it is pending is asked about.
        A delegated verdict is read once as "Recorded: …", with only the undo."""
        self._listen(ring)
        ring.reading = (n,)
        try:
            read = True
            while ring.conductor is not None and not ring.conductor.ended:
                state = ring.ledger.state(n)
                if state not in ("to_confirm", "delegated"):
                    return
                if read:
                    fields = ring.written.get(n) or {}
                    await self._say(ring, n, read_back_text(ring.ledger.text(n), confidence=fields.get("confidence"),
                                                            delegated=state == "delegated",
                                                            revision=ring.ledger.revising(n)))
                    read = False
                got = await self._heard(ring, timeout=self.review_undo_secs if state == "delegated" else None)
                if got is None:
                    return  # a delegated verdict not undone, or the call ended
                source, action, text = got
                if source == "voice":
                    if parse_inbox_command(action) == "next":
                        source, action = "command", "next"
                    else:
                        answer = parse_verdict_answer(action)
                        action, text = answer.action, answer.text
                        if action != "doubt":  # a spoken answer is kept as a screen's is
                            self._keep_verdict_answer(ring, {"n": n, "action": action, "text": text}, "voice")
                if source == "command":
                    if action == "next" and state == "to_confirm":
                        await self._say(ring, n, "Confirm, change or discard this one first?")
                    continue
                if state == "delegated" and action != "undo":
                    continue
                if action == "doubt":
                    await self._say(ring, n, "I didn't catch that. Confirm, change, or discard?")
                    continue
                if action == "change":
                    if await self._amend_verdict(ring, n, text or ""):
                        read = True
                    continue
                frames = await self._answer_verdict(ring, n, action)
                if action == "undo":
                    read = bool(frames)
                    continue
                if action in ("confirm", "discard"):
                    await self._say(ring, n, "Done. Say undo to take it back.")
                    got = await self._heard(ring, timeout=self.review_undo_secs)
                    if got is not None and (got[1] == "undo" or (got[0] == "voice"
                                                                  and parse_verdict_answer(got[1]).action == "undo")):
                        if got[0] == "voice":
                            self._keep_verdict_answer(ring, {"n": n, "action": "undo"}, "voice")
                        await self._answer_verdict(ring, n, "undo")
                        read = True
                        continue
                return
        finally:
            ring.reading = None
            self._stop_listening(ring)

    async def _amend_verdict(self, ring, n, correction) -> bool:
        """The user's correction: the thinking assistant writes the verdict again with it."""
        transcript, decisions, open_items = self._item_inputs(ring, n)
        transcript = transcript + [{"role": "user", "item": n, "text": f"(a correction to the verdict) {correction}"}]
        try:
            text, fields = await self._ask_verdict(ring, ring.parts.brain, item=n, transcript=transcript,
                                                   decisions=decisions, open_items=open_items)
        except Exception as e:  # noqa: BLE001 - the verdict stays as it was, and is read back again
            self.log(f"{ring.call_id}: verdict {n} not amended: {e}")
            return True
        frames = ring.ledger.amended(n, text + "\n", fields)
        self._keep_verdict_files(ring, n)
        ring.written.setdefault(n, {}).update(fields)
        for frame in frames:
            await self._tell_engine(ring, frame)
        return True

    async def _announce_next(self, ring, idx) -> bool:
        """`auto` and `both`: "Next, item k of N: <title>", then the next item after the
        advance time, unless the user says "wait" or "hold on" (False: the item stays)."""
        self._listen(ring)
        try:
            await self._say(ring, None, f"Next, item {idx + 1} of {len(ring.items)}: {ring.items[idx].title}.")
            loop = asyncio.get_running_loop()
            deadline = loop.time() + self.auto_advance_secs
            while (left := deadline - loop.time()) > 0:
                got = await self._heard(ring, timeout=left)
                if got is None:
                    break
                said = parse_inbox_command(got[1]) if got[0] == "voice" else got[1]
                if said == "wait":
                    return False
                if said == "next":
                    return True  # a command never waits for the 3 s
            return not (ring.conductor is None or ring.conductor.ended)
        finally:
            self._stop_listening(ring)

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
        for task in ring.tasks + ring.item_tasks:
            if task is not asyncio.current_task():
                task.cancel()
        await self._release_task(ring.next_prepared)
        ring.next_prepared = None
        if ring.item_info and ring.item_info[-1]["ended_rel"] is None:
            # The item in progress ends with the call.
            current = ring.item_info[-1]
            current["end_reason"] = reason
            if ring.record is not None:
                current["ended_rel"] = ring.record.rel(time.time())
                current["open"] = [o.get("question") for o in ring.record.data.get("open", [])
                                   if o.get("item") == current["n"]]
            if ring.conductor is not None:
                current["decisions"] = list(ring.conductor.item_decisions)
                if ring.arm == "reset":
                    current["audio"] = ring.conductor.audio_stats()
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
        else:
            await self._over(ring)
        self.log(f"{ring.call_id} ended: {reason}")

    async def _over(self, ring):
        """The call or its ring has ended, and whatever verdicts it has are written."""
        ring.over = True
        await self._say_done(ring)

    async def _say_done(self, ring):
        """Tell the hub, once, that nothing more comes, so that it closes the connection. Not
        while a verdict waits to be confirmed: its answer comes on this connection, and the
        call's record keeps it."""
        waits = any(entry.state in ("to_confirm", "later") for entry in ring.ledger.entries.values())
        if ring.engine is None or not ring.over or ring.done or waits:
            return
        ring.done = True
        # `ended` and the events before it are sent by tasks of their own: `done` is the last.
        if ring.sending:
            await asyncio.gather(*ring.sending, return_exceptions=True)
        await self._send_json(ring.engine, {"type": "done"})

    async def _verdict(self, ring):
        """Ask the brain for the call's final verdict and keep it as verdict.md in
        the call record (the operator's addendum of 2026-11-26); its outcome goes
        into call.json, which is written again. The brain is closed after."""
        record, brain = ring.record, ring.parts.brain
        try:
            if ring.items:
                # An inbox call: one verdict per item (verdict-<n>.md), each from what
                # was said during that item, asked in that item's assistant session.
                # Items whose verdict was written in the call (the review's per_item, or
                # at_end read back) are not asked again; a skipped item has none.
                # A reopened item's new verdict, written now, is its revision: the confirmed
                # one stands, and the outcome names the revision's file.
                for n in self._unreviewed(ring):
                    transcript, decisions, open_items = self._item_inputs(ring, n)
                    self._keep_outcome(ring, n, await self._one_verdict(ring, brain, item=n, transcript=transcript,
                                                                        decisions=decisions, open_items=open_items))
                outcomes = []
                for n in sorted(ring.written):
                    outcome = dict(ring.written[n])
                    outcome.pop("revision", None)
                    if n in ring.ledger.entries and ring.ledger.kept(n)[1] is not None:
                        outcome["revision"] = f"verdict-{n}.revision.md"
                    outcomes.append(outcome)
                record.data["verdicts"] = outcomes
            elif None in ring.written:
                # Written and read back in the call, before it closed: that is the verdict.
                record.data["verdict"] = ring.written[None]
            else:
                record.data["verdict"] = await self._one_verdict(
                    ring, brain, item=None, transcript=list(record.data.get("transcript", [])),
                    decisions=list(ring.conductor.decisions), open_items=list(ring.conductor.open_items))
        finally:
            for b in [brain, *ring.old_brains]:
                with contextlib.suppress(Exception):
                    await b.close()
        try:
            record.close(ring.conductor)
        except OSError as e:
            self.log(f"{ring.call_id}: call record not rewritten with the verdict: {e}")
        await self._over(ring)

    async def _ask_verdict(self, ring, brain, *, item, transcript, decisions, open_items):
        """The verdict's text and its review fields, asked of the thinking assistant."""
        kwargs = {"timeout": self.verdict_timeout, "open_items": open_items}
        if item is not None:
            kwargs["item"] = item
        reply = await asyncio.wait_for(brain.verdict(transcript, decisions, **kwargs), self.verdict_timeout + 5)
        text = (reply.get("verdict") or "").strip()
        if reply.get("status") != "completed" or not text:
            raise RuntimeError(reply.get("error") or f"no verdict (status {reply.get('status')})")
        # The review's confidence and "Recorded as decided" (WCALL-AREQ5), read from the
        # verdict; delegation is the brief's, the call's or this item's (n is 1-based).
        brief = ring.brief if item is None else ring.items[item - 1]
        return text, verdict_fields(text, brief.delegated)

    async def _one_verdict(self, ring, brain, *, item, transcript, decisions, open_items) -> dict:
        """One verdict asked and written (verdict.md, or verdict-<item>.md); its outcome."""
        started = time.time()
        outcome = {"asked": started} if item is None else {"item": item, "asked": started}
        name = "verdict.md" if item is None else f"verdict-{item}.md"
        try:
            text, fields = await self._ask_verdict(ring, brain, item=item, transcript=transcript,
                                                   decisions=decisions, open_items=open_items)
            # A reopened item's verdict is the amended one (the operator, 2026-12-12), kept
            # beside the confirmed one, which stands until it is confirmed.
            states = ring.ledger.written(item, text + "\n", delegated=fields["delegated"], fields=fields)
            self._write_verdict_files(ring, item)
            outcome.update(status="written", secs=round(time.time() - started, 3), **fields)
            self.log(f"{ring.call_id}: {name} written")
            await self._tell_engine(ring, {"type": "verdict", "n": item, "state": "written", "text": text + "\n",
                                           **fields})
            for frame in states:
                await self._tell_engine(ring, frame)
        except Exception as e:  # noqa: BLE001 - recorded; the call goes on, or has already ended
            outcome.update(status="failed", error=f"{type(e).__name__}: {e}"[:300],
                           secs=round(time.time() - started, 3))
            self.log(f"{ring.call_id}: no {name}: {outcome['error']}")
            await self._tell_engine(ring, {"type": "verdict", "n": item, "state": "failed",
                                           "error": outcome["error"]})
        return outcome

    # -- sending --------------------------------------------------------------
    async def _tell(self, ring, message):
        """What the ring's watchers are told before it is answered: the hub for an
        engine call, every labs page for a labs call."""
        if ring.engine is not None:
            await self._send_json(ring.engine, message)
        else:
            await self._broadcast(message)

    async def _tell_engine(self, ring, message):
        """An engine call's hub only (a verdict); a labs call's pages are not told."""
        if ring.engine is not None:
            await self._send_json(ring.engine, message)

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


def _is_loopback(remote) -> bool:
    """Whether a request's peer address is the loopback (127.0.0.0/8, ::1)."""
    try:
        return ipaddress.ip_address((remote or "").split("%")[0]).is_loopback
    except ValueError:
        return False


def _hangup_reason(m) -> str:
    """The end reason of the hub's `hangup` after the answer: the frame's `reason`
    when it is one of the call's end reasons (call_mode.END_REASONS), else
    client_closed. The hub sends user_requested for the user's Hang up
    (specs/REST-Service/API.md, `POST /api/v1/voice/calls/{callId}/hangup`); a
    frame without a reason, or with one the call does not know, keeps the
    behaviour before reasons were read, so a hang-up always ends the call."""
    reason = m.get("reason")
    return reason if isinstance(reason, str) and reason in END_REASONS else "client_closed"


def _engine_brief(m, kind, where) -> Brief:
    """A Brief from a `prepare` frame or one of its items; ValueError naming the field."""
    if not isinstance(m, dict):
        raise ValueError(f"{where or 'prepare'} must be an object")

    def text(name, required=True):
        v = m.get(name)
        if v is None and not required:
            return None
        if not isinstance(v, str) or (required and not v.strip()):
            raise ValueError(f"{where}{name} must be a non-empty string")
        return v

    def strings(name):
        v = m.get(name, [])
        if not isinstance(v, list) or not all(isinstance(x, str) for x in v):
            raise ValueError(f"{where}{name} must be a list of strings")
        return list(v)

    questions = m.get("questions", [])
    if not isinstance(questions, list):
        raise ValueError(f"{where}questions must be a list")
    markdown = text("brief")
    # The talker's summary is optional (specs/REST-Service/API.md, call requests:
    # "optionally the talker's `summary`"), and the hub sends null when the
    # publisher gave none. Without one, null or empty, the talker is briefed with
    # the whole brief (call-surfaces question 3).
    summary = text("summary", required=False) or markdown
    delegated = m.get("delegated", False)
    if not isinstance(delegated, bool):
        raise ValueError(f"{where}delegated must be true or false")
    return Brief(delegated=delegated, kind=kind, title=text("title"), situation=text("situation", required=False) or "",
                 questions=questions, markdown=markdown, summary=summary,
                 why_now=text("why_now", required=False), identifiers=strings("identifiers"),
                 terms=strings("terms"), summary_bg=text("summary_bg", required=False))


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
                     why_now=why_now, identifiers=list(demo_brief.IDENTIFIERS), terms=list(demo_brief.TERMS),
                     summary_bg=demo_brief.talker_summary_bg(kind))

    return provide


def dir_brief_provider(brief_dir):
    """A brief written into a directory by ../call-demo/brief_from_session.py:
    situation.json (the writer's record), brief.md, summary.txt and terms.json
    (a brief written before terms.json has no terms)."""
    import re

    brief_dir = Path(brief_dir)
    record = json.loads((brief_dir / "situation.json").read_text())
    markdown = (brief_dir / "brief.md").read_text()
    summary = (brief_dir / "summary.txt").read_text().strip()
    terms = _brief_terms(brief_dir / "terms.json")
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
                     markdown=markdown, summary=summary, why_now=why_now, identifiers=list(dict.fromkeys(ids)),
                     terms=list(terms))

    return provide


def _brief_terms(path) -> list[str]:
    """A brief directory's terms.json: a JSON list of strings, or [] when it has none.
    A malformed one is a broken brief directory, so it raises ValueError rather than
    giving the call a partial list."""
    try:
        text = path.read_text(encoding="utf-8")
    except FileNotFoundError:
        return []
    try:
        terms = json.loads(text)
    except json.JSONDecodeError as e:
        raise ValueError(f"{path}: terms.json is not JSON ({e})") from e
    if not isinstance(terms, list) or not all(isinstance(t, str) for t in terms):
        raise ValueError(f"{path}: terms.json must be a JSON list of strings")
    return terms


def dirs_items_provider(brief_dirs):
    """An inbox call's briefs, one per directory brief_from_session.py wrote (kind -> [Brief])."""
    providers = [dir_brief_provider(d) for d in brief_dirs]
    return lambda kind: [p(kind) for p in providers]


def cascade_settings(opts, choice) -> dict:
    """A cascade talker's settings: the server's --stt/--llm/--tts, overridden by the choice's options."""
    o = choice.options if choice is not None else {}
    return {"stt_url": o.get("stt_url", opts.stt), "stt_model": o.get("stt_model", opts.stt_model),
            "llm_url": o.get("llm_url", opts.llm), "llm_model": o.get("llm_model", opts.llm_model),
            "tts_url": o.get("tts_url", opts.tts), "tts_model": o.get("tts_model", "kokoro"),
            "voice": o.get("tts_voice", opts.tts_voice)}


def cascade_talker(opts, choice, brief):
    """The cascaded talker for a cascade choice: cascade_settings, plus what its call
    language sets (talker_choices `language`): STT pinned to it, the brief's identifier
    prompt with its hint (a Bulgarian one led by the brief's terms, CallLanguage.stt_prompt),
    its instructions and warm-up word. A Bulgarian cascade with
    no stt_model gets BG_STT_MODEL."""
    from call_mode import BULGARIAN, call_talker_instructions
    from cascade import CascadedTalker

    settings = cascade_settings(opts, choice)
    if choice is None or choice.language == "en":
        return CascadedTalker(**settings, instructions=call_talker_instructions(opts.name))
    language = LANGUAGES[choice.language]
    if "stt_model" not in choice.options:
        settings["stt_model"] = BG_STT_MODEL
    return CascadedTalker(**settings, instructions=language.instructions(opts.name),
                          name=f"{choice.id}:{settings['llm_model']}", stt_language=language.stt_language,
                          stt_prompt=language.stt_prompt(getattr(brief, "identifiers", None) or [],
                                                         getattr(brief, "terms", None) or []),
                          warm_text="Здравей." if language is BULGARIAN else "Hello.")


def real_parts_factory(opts, talkers=None):
    """The call's real parts: the talker, STT and brain at opts' URLs, Silero VAD + Smart Turn."""
    from brain_client import BrainClient
    from call_mode import call_talker_instructions
    from conductor import parse_args
    from stt import make_stt
    from talkers import make_talker
    from timeline import Timeline
    from turns import TurnDetector

    async def make(kind, brief, choice):
        args = parse_args(["--note-grace", str(opts.note_grace), "--vad-stop-secs", str(opts.vad_stop_secs),
                           "--smart-turn", opts.smart_turn, "--rebuffer-secs", str(opts.rebuffer_secs), "--quiet"])
        chosen = find(talkers if talkers is not None else BUILT_IN, choice)
        stt_url, stt_model, stt_language = opts.stt, opts.stt_model, "en"
        if chosen is not None and chosen.kind == "cascade":
            talker = cascade_talker(opts, chosen, brief)
            # The thinking assistant's copy of the user's words: the same model and
            # language as the talker's own STT (CallConductor adds the prompt and hint).
            if opts.stt != "none":
                stt_url, stt_model, stt_language = talker.stt_url, talker.stt_model, talker.stt_language
        else:
            talker = make_talker(opts.talker, instructions=call_talker_instructions(opts.name),
                                 prefill="incremental")
        stt = brain = None
        try:
            await talker.connect()
            stt = make_stt(stt_url, stt_model, language=stt_language)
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
    ap.add_argument("--talkers", help="a JSON file of more talker choices (talker_choices.py); the built-in "
                                      "cascade and minicpm are always offered unless a file entry replaces them")
    ap.add_argument("--brief-dir", help="stage calls from a brief written by ../call-demo/brief_from_session.py "
                                        "(situation.json, brief.md, summary.txt, terms.json) instead of the demo brief")
    ap.add_argument("--brief-dirs", help="an inbox call over several such briefs (comma-separated directories): "
                                         "each staged call goes through all of them, in the arm and order staged")
    ap.add_argument("--call-demo-dir", default=str(here.parent / "call-demo"))
    ap.add_argument("--engine", action="store_true",
                    help="also serve the hub's engine endpoint (/engine/...), its bearer token read from the "
                         "dev-credentials set agent-harbor-voice, file call-engine-token (dev_credentials.py)")
    opts = ap.parse_args(argv)
    engine_token = None
    if opts.engine:
        from dev_credentials import CredentialError, read_secret

        try:
            engine_token = read_secret("call-engine-token")
        except CredentialError as e:
            ap.error(f"--engine: {e}")

    from loguru import logger

    from host_load import HostSampler

    logger.remove()  # pipecat's analyzers log at DEBUG through loguru
    logger.add(__import__("sys").stderr, level="WARNING")
    items = None
    if opts.brief_dirs:
        dirs = [d for d in opts.brief_dirs.split(",") if d]
        items = dirs_items_provider(dirs)
        briefs = dir_brief_provider(dirs[0])
    elif opts.brief_dir:
        briefs = dir_brief_provider(opts.brief_dir)
    else:
        briefs = demo_brief_provider(opts.call_demo_dir)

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
    from talker_choices import load_choices

    talkers = load_choices(opts.talkers)
    server = CallServer(real_parts_factory(opts, talkers), briefs, talkers=talkers,
                        max_duration=opts.max_duration, records=None if opts.records == "none" else opts.records,
                        static_dir=opts.static, warm=not opts.no_warm,
                        keep_warm=keep_warm if opts.llm and opts.keep_warm_every > 0 else None,
                        keep_warm_every=opts.keep_warm_every, items_provider=items, engine_token=engine_token,
                        host_sampler=lambda sink: HostSampler(
                            [h for h in opts.sample_hosts.split(",") if h], every=opts.sample_every, sink=sink,
                            http=dict(p.split("=", 1) for p in opts.sample_http.split(",") if "=" in p)))
    print(f"call-demo server on http://{opts.host}:{opts.port}/call-demo/ws (talker {opts.talker}, "
          f"STT {opts.stt}, brain {opts.brain}){'; engine endpoint on /engine/' if engine_token else ''}",
          flush=True)
    web.run_app(server.app(), host=opts.host, port=opts.port, print=None)


if __name__ == "__main__":
    main()
