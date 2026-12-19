#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The conductor: runs the user's conversation with a talker while the brain (an
agent) thinks in parallel. See README.md and ../conductor-design.md.

The talker is the cascade (Whisper -> chat model -> Kokoro, cascade.CascadedTalker) by
default, as for calls (Voice-Channel.md, the engine's talkers and its default; the
operator after window 4b, 2026-11-28); a Realtime speech-to-speech talker such as
MiniCPM-o (ws://...) is selectable and experimental, and so are the cloud ones.

    mic ─► VAD + Smart Turn ─┬─► talker ───────────────────────────► speaker
                             │     ▲ brain notes   │ what it said
                             └─► STT ─► brain ◄────┘

Normally started through ./run.sh.
"""

import argparse
import asyncio
import json
import itertools
import os
import resource
import sys
import time
from collections import deque
from pathlib import Path

import numpy as np

from audio_io import (FRAME, FRAME_BYTES, IN_RATE, OUT_RATE, ClockOutput, Player, Recorder, load_wav_16k,
                      voiced_span)
from brain_client import BrainClient
from notes import NOTE_TEMPLATE
from scheduler import Conditions, NoteScheduler
from screen import HelperSources, ScreenContext, TokenCounter, capped_item, stt_prompt
from talker_prompts import TALKER_INSTRUCTIONS
from timeline import Timeline, short
from transcripts import SAME, change as transcript_change, normalize, stable
from turns import PROVISIONAL

STARTED = time.time()
CACHE = Path(os.environ.get("CONDUCTOR_CACHE", Path.home() / ".cache/agent-harbor/voice-poc/conductor"))

# TALKER_INSTRUCTIONS lives in talker_prompts.py (standard library only), with
# the call-brief variant; conductor.TALKER_INSTRUCTIONS still names it.

DEFAULT_LLM_URL = "http://127.0.0.1:8080/v1"  # the cascade's chat model on this host (llama.cpp's server)
DEFAULT_TTS_URL = "http://127.0.0.1:8772/v1"  # the cascade's Kokoro service on this host
CASCADE_VOICE = "af_heart"

SCREEN_CONTEXT = ("\n\nWhat is on the user's screen right now (a summary; refer to it when the user asks "
                  "about what they are looking at):\n{text}")
CONTEXT_UPDATE = "[screen update] What is on the user's screen now:\n{text}"


def parse_args(argv=None):
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--config", help="TOML file whose keys are these options (dashes or underscores); "
                                     "flags given on the command line win")
    g = ap.add_argument_group("parts")
    g.add_argument("--talker", default="cascade",
                   help="cascade (the default: --stt, --llm and --tts in a pipeline), ws://host:port (a "
                        "Realtime-subset talker such as MiniCPM-o speech-to-speech; experimental), openai, or gemini")
    g.add_argument("--llm", default=os.environ.get("VOICE_LLM_URL", DEFAULT_LLM_URL),
                   help="the cascade's chat model, an OpenAI-compatible base URL: $VOICE_LLM_URL, else %(default)s")
    g.add_argument("--llm-model", default="local-default", help="the cascade's chat model name (default %(default)s)")
    g.add_argument("--tts", default=os.environ.get("VOICE_TTS_URL", DEFAULT_TTS_URL),
                   help="the cascade's speech service (Kokoro), an OpenAI-compatible base URL: $VOICE_TTS_URL, "
                        "else %(default)s")
    g.add_argument("--talker-dialect", choices=["subset", "ga"], default="subset",
                   help="Realtime dialect of a ws:// talker: subset (ours) or ga (OpenAI's current API)")
    g.add_argument("--talker-model", help="openai: Realtime model (gpt-realtime); gemini: Live model")
    g.add_argument("--openai-url", help="talk the OpenAI dialect to this URL instead of api.openai.com (testing)")
    g.add_argument("--voice", help="talker voice name (the cascade's Kokoro voice: af_heart unless given)")
    g.add_argument("--talker-prefill", choices=["incremental", "commit"],
                   help="our talker only: session.x_prefill, when it prefills the user's audio (as it arrives, "
                        "or all at once on commit); the talker echoes it in session.updated when supported")
    g.add_argument("--stt", default="auto",
                   help="speech service URL (OpenAI /v1/audio/transcriptions), local[:small|turbo|tiny|<hf repo>] "
                        "(MLX Whisper in-process), openai, none, or auto: $VOICE_STT_URL, else "
                        "http://127.0.0.1:8771 if it answers, else local (default %(default)s)")
    g.add_argument("--stt-model", help="model field for an STT URL; local model name for local")
    g.add_argument("--stt-partials", type=float, default=0.0, metavar="SECS",
                   help="while the user speaks, re-transcribe the turn's audio so far every SECS (one request "
                        "in flight at most); 0 = off (default)")
    g.add_argument("--brain", default=os.environ.get("BRAIN_URL", "http://127.0.0.1:8787"),
                   help="brain base URL, or none (default %(default)s)")
    g = ap.add_argument_group("conversation")
    g.add_argument("--name", default="Harbor", help="the Manager's name")
    g.add_argument("--persona", default="", help="extra text appended to the talker's instructions")
    g.add_argument("--note-role", choices=["system", "user"], default="system",
                   help="role of the conversation item a brain note is inserted as (default %(default)s)")
    g.add_argument("--note-grace", type=float, default=0.6,
                   help="quiet seconds (user and talker) before a note is spoken (default %(default)s)")
    g.add_argument("--brain-wait-talker", type=float, default=2.0,
                   help="after STT, wait up to this long for the talker's reply text before asking the "
                        "brain, so it knows what the talker said (default %(default)s)")
    g.add_argument("--brain-early", action="store_true",
                   help="with --stt-partials: send a stable partial transcript to the brain at once; the final "
                        "transcript then confirms it, or amends or cancels the request in flight (transcripts.py)")
    g.add_argument("--brain-early-agree", type=int, default=2, metavar="N",
                   help="--brain-early: a partial is stable when it and the N-1 before it only grew (each begins "
                        "with every word of the one before; transcripts.py) (default %(default)s)")
    g.add_argument("--brain-early-words", type=int, default=3, metavar="N",
                   help="--brain-early: a stable partial has at least N words (default %(default)s)")
    g.add_argument("--context-file", metavar="PATH",
                   help="text appended to the talker's instructions as what is on the user's screen")
    g.add_argument("--context-update", metavar="PATH",
                   help="text inserted mid-session as a system conversation item (a screen update)")
    g.add_argument("--context-update-at", type=float, default=0.0, metavar="SECS",
                   help="when to insert --context-update: seconds after the conversation starts (file mode: "
                        "after feeding begins; default %(default)s)")
    g.add_argument("--screen", choices=["off", "mac"], default="off",
                   help="screen context (README.md \"Screen context\"): mac reads the front window and OCRs it "
                        "through ../screen-context/source.py (Screen Recording permission) on speech start and on "
                        "a focus change; the talker gets the compact summary as a system item, the brain all of it")
    g.add_argument("--screen-max-tokens", type=int, default=2000, metavar="N",
                   help="--screen: the talker's screen item is at most N tokens (default %(default)s)")
    g.add_argument("--screen-ids", type=int, default=40, metavar="N",
                   help="--screen: identifiers in the talker's summary and the STT prompt (default %(default)s)")
    g.add_argument("--screen-debounce", type=float, default=0.5, metavar="SECS",
                   help="--screen: read the screen once the focus has stayed put this long (default %(default)s)")
    g.add_argument("--screen-poll", type=float, default=1.0, metavar="SECS",
                   help="--screen: how often to check which window is in front (default %(default)s)")
    g.add_argument("--screen-no-ocr", action="store_true", help="--screen: window info only, no capture or OCR")
    g.add_argument("--screen-stt-prompt", action="store_true",
                   help="--screen: pass the on-screen identifiers to STT as its prompt (screen.stt_prompt)")
    g.add_argument("--vad-stop-secs", type=float, default=0.2)
    g.add_argument("--smart-turn", choices=["off", "gate", "veto"], default="gate",
                   help="what Smart Turn does at a VAD pause (README.md \"Turn end: gate or veto\"): gate ends "
                        "the turn only when it says complete; veto ends it at the pause at once and lets Smart "
                        "Turn retract that end; off ends it at every pause (default %(default)s)")
    g.add_argument("--no-smart-turn", action="store_true", help="the same as --smart-turn off")
    g.add_argument("--turn-fallback-secs", type=float, default=3.0, metavar="SECS",
                   help="with Smart Turn: the turn ends after this much silence whatever it said "
                        "(default %(default)s)")
    g = ap.add_argument_group("audio")
    g.add_argument("--input-device", help="PortAudio input device (index or name)")
    g.add_argument("--output-device", help="PortAudio output device (index or name)")
    g.add_argument("--list-devices", action="store_true")
    g.add_argument("--rebuffer-secs", type=float, default=0.0, metavar="SECS",
                   help="once a reply's playback has stalled (the talker fell behind real time), resume it "
                        "only with this much of it queued, or when it is complete (audio_io.Player); 0: at once")
    g.add_argument("--half-duplex", action="store_true",
                   help="ignore the microphone while the talker plays (speakers without headphones)")
    g = ap.add_argument_group("file mode (no devices)")
    g.add_argument("--input-wav", action="append", default=[], metavar="WAV",
                   help="the user's speech, one file per turn (repeatable); runs without devices")
    g.add_argument("--output-wav", metavar="WAV", help="file mode: stereo recording (L user, R talker)")
    g.add_argument("--barge-in-after", type=float, metavar="SECS",
                   help="start each following file this long after the talker starts speaking")
    g.add_argument("--max-wait", type=float, default=120,
                   help="file mode: give up waiting for the brain after this long (default %(default)s)")
    g.add_argument("--report-json", metavar="PATH",
                   help="write a machine-readable latency report: every stage of every turn, relative to the "
                        "true start and end of speech (file mode) and the VAD's estimate")
    g.add_argument("--audible-rms", type=float, default=300,
                   help="talker audio counts as audible from the first 20 ms window above this RMS "
                        "(default %(default)s)")
    ap.add_argument("--quiet", action="store_true", help="no live timeline, only the summary")
    args = ap.parse_args(argv)
    if args.config:
        import tomllib

        with open(args.config, "rb") as f:
            config = {k.replace("-", "_"): v for k, v in tomllib.load(f).items()}
        unknown = set(config) - set(vars(args))
        if unknown:
            raise SystemExit(f"{args.config}: unknown keys {sorted(unknown)}")
        ap.set_defaults(**config)
        args = ap.parse_args(argv)
    if args.no_smart_turn:
        args.smart_turn = "off"
    return args


def _device(value):
    if value is None:
        return None
    return int(value) if str(value).isdigit() else value


def heard_part(text, fraction):
    """The words of `text` the user probably heard before an interruption."""
    words = (text or "").split()
    return " ".join(words[: max(0, round(len(words) * min(1.0, fraction)))])


class Conductor:
    def __init__(self, args, talker, stt, brain, timeline, detector, screen_sources=None):
        self.args = args
        self.talker = talker
        self.stt = stt
        self.brain = brain
        self.tl = timeline
        self.detector = detector
        self.loop = asyncio.get_running_loop()
        self.recorder = Recorder() if args.input_wav else None
        self.player = Player(self.loop, on_start=self._on_play_start, on_drained=self._on_play_drained,
                             recorder=self.recorder, rebuffer_secs=getattr(args, "rebuffer_secs", 0.0))
        self.scheduler = NoteScheduler(grace=args.note_grace)
        # talker
        self.requests = deque()  # responses asked for, not yet started: {"kind", "turn", ...}
        self.responses = {}  # id -> {"kind", "turn", "text", "audio_bytes", ...}
        self.active = None  # id of the response being generated
        self.cancelled = set()
        self.deferred = deque()  # responses to ask for once the active (cancelled) one ends
        self.last_play_start = 0.0
        self.quiet_since = time.time()
        # turns
        self.turn_no = 0
        self.turns = {}  # n -> metrics
        self.cur = None
        self.turn_audio = bytearray()
        # Detector events come from frames (on_frame) and from Smart Turn's
        # verdicts, which arrive on their own (turns.py): one at a time.
        self.turn_lock = asyncio.Lock()
        if hasattr(detector, "listener"):
            detector.listener = self._on_verdict
        # brain
        self.brain_events = [{"type": "conversation_start", "turn": 0}]
        self.brain_trigger = asyncio.Event()
        self.brain_inflight = 0  # requests sent, not yet done (an amend runs beside the request it replaces)
        self.brain_pending_user = False
        self.brain_ids = itertools.count(1)
        self.stt_running = 0
        self.closed = False
        # latency report
        self.log = []  # every stage: {"stage", "t", "turn"?, ...}
        self.utts = []  # file mode: {"i", "wav", "true_start", "true_eos", "turns"}
        self.cur_utt = None
        self.commits = deque()  # turns whose commit awaits input_audio_buffer.committed
        self.item_turn = {}  # talker item id -> user turn
        self.timing_counts = {}  # (turn, stage) -> count, to keep prefill_chunk lines few
        self.brain_requests = []
        self.brain_now = False  # an early (partial) user event: ask the brain without waiting
        self.early = {}  # turn -> partial text sent to the brain early
        self.early_req = {}  # turn -> the brain request that carried it
        self.tasks = set()  # background tasks (amends), kept referenced until done
        self.partial_task = None
        self.context_updates = []
        self.feed_lag = 0.0  # file mode: how far feeding fell behind real time, at most
        # screen context (README.md "Screen context")
        self.screen = None
        self.screen_items = []  # every reading's talker item: {"reading", "text", "tokens", "sent"?, ...}
        self.screen_pending = None  # the newest item not yet given to the talker (older ones are replaced)
        self.screen_last_text = None  # the last item queued for the talker: an identical reading is not resent
        self.screen_brain_last = None  # the last full reading queued for the brain
        if screen_sources is not None:
            self.screen = ScreenContext(screen_sources, self._on_screen, debounce=args.screen_debounce,
                                        poll=args.screen_poll, use_ocr=not args.screen_no_ocr)
            self.screen_tokens = TokenCounter()

    # -- latency report ---------------------------------------------------
    def mark(self, stage, t=None, turn=None, **data):
        event = {"stage": stage, "t": time.time() if t is None else t}
        if turn is not None:
            event["turn"] = turn
        event.update(data)
        self.log.append(event)
        return event

    # -- state ------------------------------------------------------------
    @property
    def brain_busy(self):
        return self.brain_inflight > 0

    @property
    def talker_busy(self):
        return bool(self.requests or self.deferred) or self.active is not None or self.player.playing

    def conditions(self):
        # The player's own record of when it went silent, not only the
        # on_drained callback's update of quiet_since: the speaker can run dry
        # (on the audio thread, or the file-mode clock) an event-loop turn or
        # more before that callback runs, and in between "not playing" with a
        # stale quiet_since would let a note in with no grace period at all.
        playing, idle_since = self.player.snapshot()
        busy = bool(self.requests or self.deferred) or self.active is not None or playing
        return Conditions(user_speaking=self.detector.speaking, user_turn_open=self.detector.turn_open,
                          talker_busy=busy, quiet_since=max(self.quiet_since, idle_since),
                          turn_end_provisional=getattr(self.detector, "provisional", None) is not None)

    def settled(self):
        """Nothing left to happen without new input (file mode's end)."""
        return not (self.detector.turn_open or getattr(self.detector, "provisional", None) is not None
                    or self.talker_busy or self.brain_busy or self.brain_pending_user
                    or self.stt_running or self.scheduler.pending)

    def _true_eos(self, n):
        """End of speech of turn n: the true one (file mode, its clip's) if known, else the VAD's."""
        t = self.turns.get(n) or {}
        if t.get("utt") is not None:
            utt = self.utts[t["utt"] - 1]
            if utt.get("true_eos") and utt["turns"] and utt["turns"][-1] == n:
                return utt["true_eos"]
        return t.get("eos")

    def _eos_offset(self, now, n=None):
        eos = self._true_eos(n or self.turn_no)
        return f" ({now - eos:.2f}s after end of speech)" if eos else ""

    # -- microphone frames -------------------------------------------------
    async def on_frame(self, frame: bytes):
        if self.args.half_duplex and self.player.playing:
            frame = bytes(FRAME_BYTES)
        if self.recorder is not None:
            self.recorder.add("user", time.time(), frame)
        async with self.turn_lock:
            sent = await self._detector_events(await self.detector.process(frame))
            if not sent and self.detector.turn_open:
                await self._send_audio(frame)
        if self.args.stt_partials and self.stt is not None and self.detector.turn_open:
            self._maybe_partial()
        await self.maybe_deliver()

    def _on_verdict(self, judgement):
        """turns.TurnDetector.listener: a Smart Turn verdict is ready (on the loop)."""
        task = asyncio.create_task(self._verdict(judgement))
        self.tasks.add(task)
        task.add_done_callback(self.tasks.discard)

    async def _verdict(self, judgement):
        async with self.turn_lock:
            await self._detector_events(self.detector.apply(judgement))
        await self.maybe_deliver()

    async def _detector_events(self, events):
        """Act on the detector's events; True when the current frame was sent with the pre-roll."""
        sent = False
        for event in events:
            kind = event[0]
            if kind == "speech_started":
                await self._speech_started(event[1])
                for f in self.detector.take_pre_roll():
                    await self._send_audio(f)
                sent = True
            elif kind == "resumed":
                self.mark("vad_resumed", event[1], self.turn_no)
                self.tl.event("speech again: same turn, the user only paused")
            elif kind == "pause":
                self.cur["eos"] = event[2]
                self.cur["pause"] = event[1]
                self.mark("vad_pause", event[1], self.turn_no, vad_eos=event[2])
                if self.cur_utt is None or self.tl.eos is None:
                    self.tl.eos = event[2]  # file mode keeps the true end of speech
                if self.args.smart_turn != "veto":
                    self.tl.event(f"pause ({self.args.vad_stop_secs:.1f}s of silence): end-of-turn check")
            elif kind == "judging":
                self.mark("smart_turn_submitted", event[1], self.turn_no, seq=event[2]["seq"],
                          audio_secs=round(event[2]["audio_secs"], 3))
            elif kind == "verdict":
                j = event[2]
                self.mark("smart_turn_verdict", event[1], self.turn_no, seq=j["seq"], p=j.get("p"),
                          secs=j.get("secs"), outcome=j.get("outcome"), error=j.get("error"),
                          submitted=j["submitted"])
                if j.get("error"):
                    self.tl.event(f"Smart Turn failed ({j['error']}): the turn ends", event[1])
                elif str(j.get("outcome", "")).startswith("stale"):
                    self.tl.event(f"Smart Turn's verdict (p={j['p']:.2f}) came too late to count "
                                  f"({j['outcome']})", event[1])
            elif kind == "turn_complete":
                await self._turn_complete(event[1], event[2])
            elif kind == "turn_confirmed":
                self._turn_confirmed(event[1], event[2])
            elif kind == "retracted":
                await self._retract(event[1], event[2])
        return sent

    async def _send_audio(self, frame):
        self.turn_audio += frame
        t = time.time()
        await self.talker.append(frame)
        if self.cur is not None:
            # [sent at, seconds of audio, seconds the send took]
            self.cur.setdefault("appends", []).append((t, len(frame) / 2 / IN_RATE, time.time() - t))

    async def _speech_started(self, t):
        self.turn_no += 1
        self.cur = self.turns[self.turn_no] = {"n": self.turn_no, "speech_start": t, "detected": time.time()}
        if self.cur_utt is not None:
            self.cur["utt"] = self.cur_utt["i"]
            self.cur_utt["turns"].append(self.turn_no)
        self.mark("vad_speech_start", self.cur["detected"], self.turn_no, vad_start=t)
        if self.screen is not None:
            self.screen.speech_started()  # read the screen while the user speaks (a task; never waits)
        self.tl.new_turn(t)
        self.tl.event("speech detected (VAD)")
        if self.talker_busy:
            await self.barge_in()
        self.turn_audio = bytearray()
        await self.talker.begin_user_audio()

    async def barge_in(self):
        now = time.time()
        tag, played = self.player.flush()
        self._supersede_requests(lambda request: True)
        self.deferred.clear()  # its audio is committed; the new turn's response covers it
        rid = self.active or tag
        resp = self.responses.get(rid)
        if resp is not None:
            resp["interrupted"] = True
            resp["heard_secs"] = played if tag == rid else 0.0
            if self.active is not None:
                self.cancelled.add(rid)
                await self.talker.cancel(response_id=rid, item_id=resp.get("item_id"),
                                         audio_end_ms=self.player.played_ms(rid))
            elif resp.get("done"):
                # Fully generated, still playing: tell the brain what was heard.
                total = resp["audio_bytes"] / 2 / 24000 or 1
                self._brain_event({"type": "talker_interrupted", "turn": resp["turn"],
                                   "heard": heard_part(resp["text"], played / total)})
            what = "the note" if resp["kind"] == "note" else "its reply"
            if played == 0 and resp["kind"] == "reply" and resp["turn"] == self.turn_no - 1:
                self.tl.event("the user went on before the talker spoke: its reply is cancelled, "
                              "it will answer both parts", now)
            else:
                self.tl.event(f"interrupted: talker stops ({played:.1f}s of {what} was heard)", now)
                self.cur["barge_in"] = now
                self.mark("barge_in_stop", now, self.turn_no, response_id=rid, heard_secs=played)
        elif self.requests:
            self.tl.event("interrupted: the talker's pending response will be cancelled", now)
        self.quiet_since = now

    def _supersede_requests(self, which):
        """The user speaks again: the requests not yet started that `which`
        picks are not to be answered. A talker that answers them anyway
        (Realtime: every response.create gets a response) keeps them queued,
        marked to be cancelled as soon as each starts, so its responses still
        pair with their requests in order. One that does not
        (Gemini Live: talker.answers_superseded_requests False) gets every
        unstarted request dropped, since the next activityStart drops them all
        on its side too; kept, the first would claim the reply to a later turn
        and cancel it. Returns whether `which` picked any."""
        picked = [r for r in self.requests if which(r)]
        if self.talker.answers_superseded_requests:
            for request in picked:
                request["cancel"] = True  # cancelled as soon as the talker starts it
        else:
            self.requests.clear()
        return bool(picked)

    async def _turn_complete(self, now, how):
        p = self.detector.last_probability
        provisional = how == PROVISIONAL
        self.cur["turn_end"] = now
        self.cur["turn_end_how"] = how
        self.cur["provisional"] = provisional
        if how == "smart turn":
            self.cur["smart_turn_p"] = p
        self.mark("turn_complete", now, self.turn_no, how=how,
                  smart_turn_p=p if how == "smart turn" else None, provisional=provisional)
        if provisional:
            self.tl.event(f"pause ({self.args.vad_stop_secs:.1f}s of silence): turn ends -> talker "
                          "(Smart Turn may still veto; STT once it stands)")
        else:
            how = f"{how}, p={p:.2f}" if how == "smart turn" and p is not None else how
            self.tl.event(f"turn complete ({how}) -> talker + STT")
        n = self.turn_no
        self.cur["commit_sent"] = time.time()
        self.mark("commit_sent", self.cur["commit_sent"], n)
        self.commits.append(n)
        if self.active is not None and self.active in self.cancelled:
            # The talker is still winding down a cancelled response; a second
            # response.create would be refused. Commit now, respond after.
            await self.talker.commit_and_respond(respond=False)
            self.deferred.append({"kind": "reply", "turn": n})
            self.tl.event("talker still stopping its cancelled reply: the answer waits for it")
        else:
            self.requests.append({"kind": "reply", "turn": n})
            await self.talker.commit_and_respond()
        self.quiet_since = now
        if self.stt is not None and not provisional:
            asyncio.create_task(self._transcribe(n, bytes(self.turn_audio)))

    def _turn_confirmed(self, now, how):
        """Veto: Smart Turn (or the silence fallback) let the provisional end stand."""
        p = self.detector.last_probability
        t = self.cur
        t["turn_confirmed"] = now
        t["turn_confirmed_how"] = how
        if how == "smart turn":
            t["smart_turn_p"] = p
        self.mark("turn_confirmed", now, self.turn_no, how=how, smart_turn_p=p if how == "smart turn" else None,
                  secs=now - t["turn_end"])
        what = f"{how}, p={p:.2f}" if how == "smart turn" and p is not None else how
        self.tl.event(f"turn end stands ({what}, {(now - t['turn_end']) * 1000:.0f} ms after it) -> STT", now)
        if self.stt is not None:
            asyncio.create_task(self._transcribe(self.turn_no, bytes(self.turn_audio)))

    async def _retract(self, now, how):
        """Veto: the provisional end is withdrawn (README.md "Turn end: gate or
        veto"). The reply it started is cancelled: not yet begun, it is
        cancelled as soon as the talker starts it; being generated, the talker
        is told to stop and its late audio is dropped; already playing, playback
        stops at once (the user heard the start of it, as after a barge-in, and
        the talker's memory is truncated to what was played). The same turn
        then goes on: the audio since the pause is streamed after all, STT has
        not run, and the next turn end commits the rest, which the talker
        answers together with the first part."""
        n = self.turn_no
        t = self.cur
        rec = {"provisional_end": t.get("turn_end"), "retracted": now, "how": how,
               "lag": now - t["turn_end"] if t.get("turn_end") else None, "p": self.detector.last_probability}
        state = "none"
        if self._supersede_requests(lambda request: request.get("turn") == n and request["kind"] == "reply"):
            state = "requested"
        for request in [r for r in self.deferred if r.get("turn") == n and r["kind"] == "reply"]:
            self.deferred.remove(request)  # never asked for: nothing to cancel
            state = "deferred"
        resp = next((r for r in self.responses.values() if r["turn"] == n and r["kind"] == "reply"
                     and not r.get("retracted") and not r.get("interrupted")), None)
        if resp is not None:
            rid = resp["id"]
            resp["retracted"] = now
            if self.player.playing:
                self.player.flush()  # only this reply can be playing: notes wait for an idle talker
            heard = self.player.played.get(rid, 0) / 2 / OUT_RATE
            resp["interrupted"] = True
            resp["heard_secs"] = heard
            if not resp.get("done"):
                self.cancelled.add(rid)  # its late audio is dropped
                await self.talker.cancel(response_id=rid, item_id=resp.get("item_id"), audio_end_ms=heard * 1000)
                state = "playing" if heard else "generating"
            else:
                # Fully generated already (a very late verdict): what had not played is dropped,
                # and the brain, told what the talker said, learns what was heard.
                state = "played"
                total = resp["audio_bytes"] / 2 / OUT_RATE or 1
                self._brain_event({"type": "talker_interrupted", "turn": n,
                                   "heard": heard_part(resp["text"], heard / total)})
            rec.update(response_id=rid, audio_received_secs=resp["audio_bytes"] / 2 / OUT_RATE, heard_secs=heard)
        rec["reply_state"] = state
        t.setdefault("retractions", []).append(rec)
        t.pop("turn_end", None)
        t.pop("provisional", None)
        self.mark("turn_retracted", now, n, **{k: v for k, v in rec.items() if k != "retracted"})
        heard = rec.get("heard_secs") or 0.0
        why = "Smart Turn says the user is not done" if how == "smart turn" else "the user went on"
        what = (f"{heard:.2f}s of the reply was heard" if heard else "nothing of the reply was heard")
        p = f", p={rec['p']:.2f}" if how == "smart turn" and rec["p"] is not None else ""
        self.tl.event(f"turn end withdrawn ({why}{p}, {rec['lag'] * 1000:.0f} ms after it): reply cancelled, "
                      f"{what}; the turn goes on", now)
        self.quiet_since = now
        await self.talker.begin_user_audio()  # Gemini: stops its reply; Realtime: an empty buffer for the rest
        for f in self.detector.take_held():
            await self._send_audio(f)

    def stt_prompt(self):
        """The STT prompt: the identifiers of the latest screen reading (--screen-stt-prompt), or None."""
        if not self.args.screen_stt_prompt or self.screen is None or self.screen.latest is None:
            return None
        return stt_prompt(self.screen.latest.ids[: self.args.screen_ids])

    async def _stt(self, pcm, record):
        prompt = self.stt_prompt()
        if prompt is None:
            return await self.stt.transcribe(pcm)
        record["stt_prompt_chars"] = len(prompt)
        return await self.stt.transcribe(pcm, prompt=prompt)

    async def _transcribe(self, n, pcm):
        self.stt_running += 1
        started = time.time()
        t = self.turns[n]
        t["stt_request"] = started
        partial_busy = self.partial_task is not None and not self.partial_task.done()
        self.mark("stt_request", started, n, audio_secs=len(pcm) / 2 / IN_RATE, partial_in_flight=partial_busy)
        try:
            text = await self._stt(pcm, t)
        except Exception as e:
            self.tl.event(f"STT failed: {e}")
            if self.early.get(n) is not None:
                # No final words to compare: the partial the brain got stands.
                self._confirm_early(n, time.time(), "the final transcription failed")
            return
        finally:
            self.stt_running -= 1
        now = time.time()
        t["stt"] = now
        t["text"] = text
        self.mark("stt_result", now, n, secs=now - started, text=text)
        self.tl.event(f"STT heard: {text!r} ({now - started:.2f}s)")
        # When did a partial first say the same thing?
        final = normalize(text)
        for partial in t.get("partials", []):
            if partial.get("done") and final and normalize(partial.get("text")) == final:
                t["partial_match"] = partial["done"]
                self.mark("stt_partial_matched_final", partial["done"], n, audio_secs=partial["audio_secs"])
                break
        if self.brain is None:
            return
        early = self.early.get(n)
        if not text:
            if early is not None:
                self._confirm_early(n, now, "the final transcript is empty")
            return
        if early is not None:
            how = transcript_change(early, text)
            if how == SAME:
                self._confirm_early(n, now, "final transcript confirms what the brain got early")
                return
            req = self.early_req.get(n)
            self.mark("brain_early_corrected", now, n, early=early, change=how)
            if req is not None:
                self._amend(n, req, text, early, how, now)
                return
            # The partial has not gone out yet: send the final words instead.
            self.brain_events = [e for e in self.brain_events if not (e.get("partial") and e.get("turn") == n)]
            del self.early[n]
            self.brain_now = False  # the final words wait for the talker's reply, as without --brain-early
            self.tl.event(f"final transcript replaces the partial the brain had not been sent ({early!r})")
        self._brain_event({"type": "user", "turn": n, "text": text})
        self.brain_pending_user = True
        self.brain_trigger.set()

    # -- early partials: confirm, amend or cancel ------------------------------
    def _confirm_early(self, n, now, why):
        """The final transcript is the partial the brain got (README.md "Early
        partials"): its answer stands, so a note it already sent is released."""
        t = self.turns[n]
        t["early_confirmed"] = now
        self.mark("brain_early_confirmed", now, n)
        self.tl.event(why)
        req = self.early_req.get(n)
        if req is not None:
            req["confirmed"] = now
            held = req.pop("held_note", None)
            if held:
                self.tl.event("the early note is confirmed: it may be spoken")
                self._schedule_note(held, n)
        self.brain_trigger.set()  # the talker's reply text still goes with the next request

    def _amend(self, n, req, text, early, how, now):
        """The final transcript differs from the partial the brain is working
        on (or has answered): supersede that request instead of queueing
        behind it. "extends" amends it (the brain may reuse its work),
        "differs" cancels it and restarts on the final words; either way the
        brain stops its turn if it is still running, and the old answer is
        never spoken (it is held until confirmed, and dropped here)."""
        req["superseded"] = now
        events = []
        held = req.pop("held_note", None)
        if held:
            req["withdrawn"] = held
            self.mark("brain_note_withdrawn", now, n, request=req["id"], note=held)
            self.tl.event(f"early note withdrawn, never spoken: {short(held, 120)!r}")
            events.append({"type": "note", "turn": n, "text": held, "status": "withdrawn"})
        events.append({"type": "user", "turn": n, "text": text, "corrects": early, "change": how})
        action = "amends" if how == "extends" else "cancels and restarts"
        self.tl.event(f"final transcript {how} the partial ({early!r}): {action} the early brain request")
        task = asyncio.create_task(self._ask(events, amends=req["id"], change=how))
        self.tasks.add(task)
        task.add_done_callback(self.tasks.discard)

    def _schedule_note(self, note, n):
        self.scheduler.add(note, time.time(), n)
        self.turns[n]["note"] = note
        self.turns[n]["note_at"] = time.time()

    # -- streaming STT partials ------------------------------------------------
    def _maybe_partial(self):
        if self.partial_task is not None and not self.partial_task.done():
            return
        t = self.cur
        now = time.time()
        last = t.get("partial_launched") or t["detected"]
        audio_secs = len(self.turn_audio) / 2 / IN_RATE
        if now - last < self.args.stt_partials or audio_secs < 0.3:
            return
        t["partial_launched"] = now
        self.partial_task = asyncio.create_task(self._partial(t["n"], bytes(self.turn_audio), now))

    async def _partial(self, n, pcm, started):
        t = self.turns[n]
        partial = {"started": started, "audio_secs": len(pcm) / 2 / IN_RATE}
        t.setdefault("partials", []).append(partial)
        try:
            text = await self._stt(pcm, partial)
        except Exception as e:
            partial["error"] = str(e)
            self.tl.event(f"STT partial failed: {e}")
            return
        now = time.time()
        partial.update(done=now, text=text, secs=now - started, after_turn_end="turn_end" in t)
        self.mark("stt_partial", now, n, secs=now - started, audio_secs=partial["audio_secs"], text=text)
        self.tl.event(f"STT partial ({partial['audio_secs']:.1f}s of audio, {now - started:.2f}s): {text!r}", now)
        done = [p["text"] for p in t["partials"] if p.get("done")]
        if (self.args.brain_early and self.brain is not None and n not in self.early and "stt" not in t
                and stable(done, self.args.brain_early_agree, self.args.brain_early_words)):
            self.early[n] = text
            t["early_sent"] = now
            self.mark("brain_early_partial", now, n, text=text)
            self.tl.event(f"stable partial -> brain early: {text!r}", now)
            self._brain_event({"type": "user", "turn": n, "text": text, "partial": True})
            self.brain_pending_user = True
            self.brain_now = True
            self.brain_trigger.set()

    # -- talker events -------------------------------------------------------
    async def talker_loop(self):
        async for ev in self.talker.events():
            now = ev.at
            if ev.kind == "response_started":
                request = self.requests.popleft() if self.requests else {"kind": "unprompted", "turn": self.turn_no}
                resp = dict(request, id=ev.response_id, text="", audio_bytes=0, started=now)
                self.responses[ev.response_id] = resp
                self.active = ev.response_id
                self.mark("talker_response_created", now, resp["turn"], response_id=ev.response_id,
                          kind=resp["kind"])
                if resp["kind"] == "reply":
                    self.tl.event(f"talker response.created{self._eos_offset(now, resp['turn'])}", now)
                if request.get("cancel"):
                    self.cancelled.add(ev.response_id)
                    resp["interrupted"] = True
                    resp["heard_secs"] = 0.0
                    await self.talker.cancel(response_id=ev.response_id)
            elif ev.kind == "audio":
                rid = ev.response_id or self.active
                resp = self.responses.get(rid)
                if resp is None or rid in self.cancelled:
                    continue
                if not resp["audio_bytes"]:
                    resp["first_audio_received"] = now
                    self.mark("talker_first_audio_chunk", now, resp["turn"], response_id=rid,
                              audio_secs=len(ev.audio) / 2 / OUT_RATE)
                offset = self._audible_offset(ev.audio) if "first_audible_received" not in resp else None
                if offset is not None:
                    resp["first_audible_received"] = now
                    resp["audible_offset"] = (resp["audio_bytes"] + offset) / 2 / OUT_RATE
                    self.mark("talker_first_audible_audio", now, resp["turn"], response_id=rid,
                              offset_secs=resp["audible_offset"], kind=resp["kind"])
                    self.tl.event(f"talker first audible audio received ({resp['audible_offset']:.2f}s into its "
                                  f"reply){self._eos_offset(now, resp['turn'])}", now)
                    self.player.mark(rid, resp["audio_bytes"] + offset, self._on_audible_played)
                resp["audio_bytes"] += len(ev.audio)
                # Each chunk's arrival, for the talker's pace (call_mode.talker_audio_stats).
                resp.setdefault("chunk_log", []).append((now, len(ev.audio)))
                resp.setdefault("item_id", ev.item_id)
                self.player.enqueue(ev.audio, rid)
            elif ev.kind == "transcript":
                resp = self.responses.get(ev.response_id or self.active)
                if resp is not None:
                    if "first_text" not in resp and ev.text:
                        resp["first_text"] = now
                        self.mark("talker_first_text", now, resp["turn"], response_id=resp["id"], text=ev.text)
                    resp["text"] += ev.text
            elif ev.kind == "response_done":
                if ev.status == "failed":
                    details = ((ev.data or {}).get("response") or {}).get("status_details")
                    self.tl.event(f"talker response failed: {json.dumps(details)[:300]}", now)
                    self.mark("talker_response_failed", now, self.responses.get(ev.response_id, {}).get("turn"),
                              details=details)
                await self._response_done(ev.response_id or self.active, ev.status, now)
            elif ev.kind == "error":
                self.tl.event(f"talker error: {ev.text}")
                if "active response" in (ev.text or "") and self.requests:
                    # That response.create was refused: ask again once the active one ends.
                    request = self.requests.pop()
                    if self.active is None:
                        self.requests.append(request)
                        await asyncio.sleep(0.2)
                        await self.talker.respond()
                    else:
                        self.deferred.append(request)
            elif ev.kind == "user_transcript" and ev.text:
                self.tl.event(f"talker heard: {ev.text.strip()!r}")
            elif ev.kind == "committed":
                n = self.commits.popleft() if self.commits else self.turn_no
                if ev.item_id:
                    self.item_turn[ev.item_id] = n
                t = self.turns.get(n)
                if t is not None:
                    t["committed"] = now
                self.mark("talker_committed", now, n, item_id=ev.item_id)
                sent = (t or {}).get("commit_sent")
                self.tl.event(f"talker committed the audio ({(now - sent) * 1000:.0f} ms after commit)"
                              if sent else "talker committed the audio", now)
            elif ev.kind == "timing":
                self._talker_timing(ev, now)
            elif ev.kind == "other" and (ev.data or {}).get("type") == "x.talker.clients":
                n = ev.data.get("clients")
                self.tl.event(f"talker now has {n} client(s) connected (another client shares its model)", now)
                self.mark("talker_clients", now, clients=n)
            elif ev.kind == "item_created":
                for update in self.context_updates:
                    if "item_created" not in update and (ev.data or {}).get("item", {}).get("role") == "system":
                        update["item_created"] = now
                        self.mark("context_update_item_created", now, item_id=ev.item_id,
                                  secs=now - update["sent"])
                        self.tl.event(f"talker took the screen update ({now - update['sent']:.2f}s)", now)
                        break
            elif ev.kind == "closed":
                self.tl.event("talker connection closed")
                self.closed = True
                return
            await self.maybe_deliver()

    def _audible_offset(self, pcm):
        """Byte offset of the first 20 ms window of `pcm` above --audible-rms, or None."""
        samples = np.frombuffer(pcm[: len(pcm) // 2 * 2], dtype=np.int16).astype(np.float32)
        win = OUT_RATE // 50
        n = -(-len(samples) // win)
        if n == 0:
            return None
        padded = np.zeros(n * win, dtype=np.float32)
        padded[: len(samples)] = samples
        rms = np.sqrt((padded.reshape(n, win) ** 2).mean(axis=1))
        loud = np.nonzero(rms > self.args.audible_rms)[0]
        return int(loud[0]) * win * 2 if len(loud) else None

    def _on_audible_played(self, rid, t):
        resp = self.responses.get(rid)
        if resp is None or "audible_played" in resp:
            return
        resp["audible_played"] = t
        self.mark("talker_audible_playback", t, resp["turn"], response_id=rid, kind=resp["kind"])
        if resp["kind"] == "note":
            self.tl.event(f"the note is audible ({t - resp['injected']:.2f}s after injection)", t)
        else:
            self.tl.event(f"talker audible{self._eos_offset(t, resp['turn'])}", t)

    def _talker_timing(self, ev, now):
        d = ev.data or {}
        stage = d.get("stage", "?")
        resp = self.responses.get(ev.response_id) if ev.response_id else None
        n = resp["turn"] if resp else self.item_turn.get(ev.item_id, self.turn_no)
        extra = {k: v for k, v in d.items() if k not in ("type", "stage", "event_id")}
        self.mark("talker_timing", now, n, timing=stage, **extra)
        count = self.timing_counts[(n, stage)] = self.timing_counts.get((n, stage), 0) + 1
        if stage == "prefill_chunk" and count > 1 and (d.get("secs") or 0) < 0.1:
            return  # one line per turn, plus slow ones; the report has them all
        secs = d.get("secs")
        audio = f", {d['audio_secs']:.2f}s of audio" if d.get("audio_secs") is not None else ""
        self.tl.event(f"talker timing: {stage} {secs * 1000:.0f} ms{audio}" if isinstance(secs, (int, float))
                      else f"talker timing: {stage} {d}", now)

    async def _response_done(self, rid, status, now):
        resp = self.responses.get(rid)
        if self.active == rid:
            self.active = None
            if self.deferred:
                self.requests.append(self.deferred.popleft())
                await self.talker.respond()
        if resp is None or resp.get("done"):
            return
        resp["done"] = now
        self.player.complete(rid)  # all of it has arrived: a held remainder plays now
        cut = rid in self.cancelled or status == "cancelled"
        self.mark("talker_response_done", now, resp["turn"], response_id=rid, kind=resp["kind"],
                  status=status, cut=cut, audio_secs=resp["audio_bytes"] / 2 / OUT_RATE, text=resp["text"],
                  stalls=resp.get("stalls", 0), stall_secs=round(resp.get("gaps", 0.0), 3))
        text = resp["text"].strip()
        if cut and not text:
            heard = ""
            self.tl.event("talker's response cancelled before it said anything")
        elif cut:
            total = resp["audio_bytes"] / 2 / 24000 or 1
            heard = heard_part(text, resp.get("heard_secs", 0.0) / total)
            self.tl.event(f"talker was cut off; it had generated {short(text)!r}, the user heard ~{heard!r}")
        else:
            self.tl.event(f"talker said: {short(text, 240)!r}")
        if resp["kind"] == "note":
            self._brain_event({"type": "note", "turn": resp["turn"], "text": resp["note"],
                               "status": "interrupted" if cut else "spoken"})
        elif text:
            event = {"type": "talker", "turn": resp["turn"], "text": text if not cut else heard}
            if cut:
                event["interrupted"] = True
            self._brain_event(event)
        if not self.player.playing:
            if resp.get("ran_dry") and not cut:
                resp["play_end"] = resp.pop("ran_dry")
                self.tl.event(f"talker finished speaking{self._stalls(resp)}", now)
            self.quiet_since = now

    def _on_play_start(self, tag, now):
        resp = self.responses.get(tag)
        if resp is None:
            return
        self.last_play_start = now
        if "play_start" in resp:
            gap = now - resp.pop("ran_dry", now)
            resp["gaps"] = resp.get("gaps", 0) + gap
            resp["stalls"] = resp.get("stalls", 0) + 1
            self.mark("playback_stall", now, resp["turn"], response_id=tag, kind=resp["kind"], secs=round(gap, 3))
            if resp["stalls"] == 1:
                self.tl.event(f"talker audio resumes after a {gap:.2f}s gap (further stalls are summed up "
                              "at the end)", now)
            return
        resp["play_start"] = now
        self.mark("playback_start", now, resp["turn"], response_id=tag, kind=resp["kind"])
        if resp["kind"] == "note":
            waited = now - resp["injected"]
            self.mark("note_spoken", now, resp["turn"], secs_after_injection=waited)
            self.tl.event(f"talker speaking the note ({waited:.2f}s after injection)", now)
        else:
            t = self.turns.get(resp["turn"])
            if t is not None:
                t.setdefault("first_audio", now)
            self.tl.event(f"talker first audio{self._eos_offset(now, resp['turn'])}", now)

    @staticmethod
    def _stalls(resp):
        if not resp.get("stalls"):
            return ""
        return f" (playback stalled {resp['stalls']}x, {resp['gaps']:.1f}s in all, waiting for the talker)"

    def _on_play_drained(self, tag, now):
        resp = self.responses.get(tag)
        if resp is not None and not resp.get("done"):
            # The talker streams slower than real time: playback ran dry mid-reply.
            resp["ran_dry"] = now
            if not resp.get("stalls"):
                self.tl.event("talker audio ran dry: it streams slower than real time", now)
            return
        if resp is not None:
            resp["play_end"] = now
            self.tl.event(f"talker finished speaking{self._stalls(resp)}", now)
        self.quiet_since = now

    # -- brain ---------------------------------------------------------------
    def _brain_event(self, event):
        if self.brain is not None:
            self.brain_events.append(event)

    def _reply_done(self, n):
        return any(r["turn"] == n and r["kind"] == "reply" and r.get("done") for r in self.responses.values())

    async def brain_loop(self):
        while True:
            await self.brain_trigger.wait()
            self.brain_trigger.clear()
            # Let the user finish (a turn split by a pause is one request), then
            # give the talker's reply a moment so the brain knows what it said.
            deadline = None
            while True:
                if self.brain_now:
                    break  # a stable partial transcript: ask at once (--brain-early)
                if self.detector.turn_open or self.stt_running:
                    deadline = None
                else:
                    n = max((e["turn"] for e in self.brain_events if e["type"] == "user"), default=self.turn_no)
                    deadline = deadline or time.time() + self.args.brain_wait_talker
                    if self._reply_done(n) or time.time() >= deadline:
                        break
                await asyncio.sleep(0.05)
            self.brain_trigger.clear()
            if not any(e["type"] == "user" for e in self.brain_events):
                continue  # already sent with the previous request
            events = self.brain_events
            self.brain_events = []
            self.brain_pending_user = False
            self.brain_now = False
            await self._ask(events, early=any(e.get("partial") for e in events))

    async def _ask(self, events, early=False, amends=None, change=None):
        """One brain request (README.md "The brain protocol"): send, record its
        streamed events, then schedule, hold or drop its note."""
        order = {"conversation_start": -1, "screen": -0.7, "note": -0.5, "user": 0, "talker": 1,
                 "talker_interrupted": 2}
        events = sorted(events, key=lambda e: (e.get("turn", 0), order.get(e["type"], 9)))
        said = sum(e["type"] == "talker" for e in events)
        users = [e["text"] for e in events if e["type"] == "user"]
        user_turns = [e["turn"] for e in events if e["type"] == "user"]
        n = user_turns[-1] if user_turns else self.turn_no
        what = " early" if early else (f" ({change}: supersedes {amends})" if amends else "")
        self.tl.event(f"brain asked{what}: {short(' / '.join(users), 100)!r}"
                      f"{' + what the talker said' if said else ''}")
        self.brain_inflight += 1
        started = time.time()
        rid = f"{os.getpid()}-{next(self.brain_ids)}"
        request = {"id": rid, "sent": started, "turns": user_turns, "early": early, "amends": amends,
                   "change": change, "events": [{k: v for k, v in e.items() if k != "turn"} for e in events],
                   "stream": []}
        self.brain_requests.append(request)
        if early:
            self.early_req[n] = request
        for tn in user_turns:
            self.turns[tn].setdefault("brain_sent", started)
        self.mark("brain_sent", started, n, turns=user_turns, early=early, request=rid, amends=amends)

        def first(t):
            request["first"] = t
            self.mark("brain_first_event", t, n, request=rid)

        def on_event(event, t):
            request["stream"].append({"event": event.get("event"), "t": t, "server_t": event.get("t"),
                                      **{k: event[k] for k in ("tool", "kind", "status", "note", "amends")
                                         if k in event}})
            if event.get("event") == "note" and event.get("note") and "first_note" not in request:
                # The first event that carries a finding (not an acknowledgement or progress);
                # whether it answers the question is the bench's to judge (latency/brain_bench.py).
                request["first_note"] = t
                self.mark("brain_first_note", t, n, request=rid)
            elif event.get("event") == "accepted" and event.get("amends"):
                request["amended_state"] = event["amends"].get("state")

        try:
            body = await self.brain.send(events, on_first=first, on_event=on_event, request_id=rid,
                                         amends=amends, change=change)
        except Exception as e:
            self.tl.event(f"brain failed: {e}")
            body = {}
        finally:
            self.brain_inflight -= 1
        elapsed = time.time() - started
        request["done"] = time.time()
        request["status"] = body.get("status")
        request["note"] = body.get("note")
        request["server_elapsed"] = body.get("elapsed")
        self.mark("brain_done", request["done"], n, secs=elapsed, note=body.get("note"), request=rid,
                  status=body.get("status"), decision=body.get("decision"))
        for tn in user_turns:
            self.turns[tn]["brain_done"] = time.time()
        note = (body.get("note") or "").strip()
        if request.get("superseded"):
            if note:
                # It finished before the brain saw the amend: its answer is to the misheard partial.
                request["dropped_note"] = note
                self.mark("brain_note_dropped", time.time(), n, request=rid, note=note)
                self.tl.event(f"brain answered the superseded request; dropped, never spoken: {short(note, 120)!r}")
                self._brain_event({"type": "note", "turn": n, "text": note, "status": "withdrawn"})
            else:
                self.tl.event(f"brain stopped the superseded request ({body.get('status') or 'failed'}, "
                              f"{elapsed:.1f}s)")
        elif note and early and "confirmed" not in request:
            request["held_note"] = note
            self.tl.event(f"brain note after {elapsed:.1f}s, held until the final transcript confirms the "
                          f"partial: {short(note, 240)!r}")
        elif note:
            self._schedule_note(note, n)
            self.tl.event(f"brain note after {elapsed:.1f}s: {short(note, 240)!r}")
        elif body:
            self.tl.event(f"brain: nothing to add ({elapsed:.1f}s)")
        await self.maybe_deliver()

    async def maybe_deliver(self):
        await self._deliver_screen()
        if not self.scheduler.pending:
            return
        now = time.time()
        notes = self.scheduler.take_ready(now, self.conditions())
        if not notes:
            return
        text = self.scheduler.merge(notes)
        waited = now - notes[0].arrived
        self.tl.event(f"note injected ({waited:.2f}s after it arrived): {short(text)!r}", now)
        self.requests.append({"kind": "note", "turn": notes[-1].user_turn, "note": text, "injected": now})
        t = self.turns.get(notes[-1].user_turn)
        if t is not None:
            t["note_injected"] = now
        self.mark("note_injected", now, notes[-1].user_turn, waited=waited, text=text)
        await self.talker.inject_text(getattr(self, "note_template", NOTE_TEMPLATE).format(note=text),
                                      role=self.args.note_role)

    # -- screen context (README.md "Screen context") ------------------------------
    async def _on_screen(self, snap):
        """A screen reading finished: queue its full form for the brain and its
        compact item for the talker, unless it says what the last one said.

        The brain's part comes first and the talker's is guarded, so a failure
        in building the talker's item (a defect in capped_item or the token
        counter) costs the talker that one reading, never the brain. The
        failure is in the reading's record (`error`), the events log and the
        timeline."""
        content = snap.content()
        if self.brain is not None and content != self.screen_brain_last:
            # Compared without the trigger: the same screen read for another
            # reason (start, then speech start) is not news to the brain.
            self.screen_brain_last = content
            # Only the newest reading rides with the next brain request.
            self.brain_events = [e for e in self.brain_events if e["type"] != "screen"]
            self._brain_event({"type": "screen", "turn": self.turn_no, **snap.full()})
        rec = {"reading": len(self.screen.readings), "trigger": snap.trigger, "started": snap.started,
               "finished": snap.finished, "sources": list(snap.sources), "errors": snap.errors,
               "counter": self.screen_tokens.name, "turn": self.turn_no}
        self.screen_items.append(rec)
        try:
            item = capped_item(snap, self.args.screen_max_tokens, self.screen_tokens, max_ids=self.args.screen_ids)
        except Exception as e:  # noqa: BLE001 - the talker misses this reading; the brain already has it
            rec["error"] = f"{type(e).__name__}: {e}"
            self.mark("screen_item_failed", snap.finished, self.turn_no, trigger=snap.trigger, error=rec["error"])
            self.tl.event(f"screen item for the talker failed: {rec['error']}")
            return
        rec.update(text=item.text, tokens=item.tokens, ids_kept=item.ids_kept, ids_dropped=item.ids_dropped,
                   truncated=item.truncated)
        self.mark("screen_reading", snap.finished, self.turn_no, trigger=snap.trigger,
                  secs=round(snap.finished - snap.started, 4), tokens=item.tokens, sources=list(snap.sources))
        if item.text == self.screen_last_text:
            rec["unchanged"] = True
        else:
            if self.screen_pending is not None:
                self.screen_pending["replaced"] = True  # never sent: a newer reading came first
            self.screen_pending = rec
            self.screen_last_text = item.text
        await self.maybe_deliver()

    async def _deliver_screen(self):
        """Give the talker the pending screen item only while the user is
        silent and the talker idle (conductor-design.md "Screen context"):
        never in the middle of a reply, and not during the user's turn, where
        the talker would prefill it after the user's audio, on the reply's
        path (../latency/README.md "Screen context size"). A turn end that
        Smart Turn may still retract (veto mode) counts as the user's turn,
        as it does for brain notes (scheduler.NoteScheduler.blocked_by): the
        verdict may re-open the turn, and the item would then sit inside it.
        Until then it waits, and a newer reading replaces it. The brain and
        STT get the reading at once."""
        rec = self.screen_pending
        if rec is None:
            return
        c = self.conditions()  # the same view of "silent and idle" the note scheduler gets
        if c.talker_busy or c.user_speaking or c.user_turn_open or c.turn_end_provisional:
            return
        self.screen_pending = None
        rec["sent"] = time.time()
        update = {"sent": rec["sent"], "chars": len(rec["text"]), "screen_reading": rec["reading"]}
        self.context_updates.append(update)
        self.mark("screen_update_sent", rec["sent"], self.turn_no, reading=rec["reading"], tokens=rec["tokens"],
                  trigger=rec["trigger"])
        self.tl.event(f"screen update to the talker ({rec['trigger']}, {rec['tokens']} tokens)")
        await self.talker.inject_text(rec["text"], role="system", respond=False)

    async def send_context_update(self, text, delay):
        await asyncio.sleep(max(0.0, delay))
        update = {"sent": time.time(), "chars": len(text)}
        self.context_updates.append(update)
        self.mark("context_update_sent", update["sent"], chars=len(text))
        self.tl.event(f"screen update inserted ({len(text)} chars)")
        await self.talker.inject_text(CONTEXT_UPDATE.format(text=text), role="system", respond=False)

    async def ticker(self):
        while True:
            await asyncio.sleep(0.1)
            await self.maybe_deliver()

    # -- file mode -------------------------------------------------------------
    async def feed_files(self, files):
        clips = [load_wav_16k(f) for f in files]
        t0 = time.monotonic()
        sent = 0
        silence = np.zeros(FRAME, dtype=np.int16)

        async def push(pcm):
            nonlocal sent
            for i in range(0, len(pcm), FRAME):
                piece = pcm[i:i + FRAME]
                if len(piece) < FRAME:
                    piece = np.pad(piece, (0, FRAME - len(piece)))
                await self.on_frame(piece.tobytes())
                sent += FRAME
                delay = t0 + sent / IN_RATE - time.monotonic()
                if delay > 0:
                    await asyncio.sleep(delay)
                else:
                    self.feed_lag = max(self.feed_lag, -delay)

        async def silence_until(predicate, timeout):
            end = time.monotonic() + timeout
            while not predicate() and time.monotonic() < end and not self.closed:
                await push(silence)
            return predicate()

        await push(np.zeros(IN_RATE // 2, dtype=np.int16))
        for i, clip in enumerate(clips, start=1):
            onset, cut = voiced_span(clip)
            # The true start and end of speech: when the clip's first and
            # one-past-last voiced 20 ms windows have been fed (real-time paced).
            utt = {"i": i, "wav": str(files[i - 1]), "turns": [], "speech_secs": (cut - onset) / IN_RATE}
            self.cur_utt = utt
            self.utts.append(utt)
            await push(clip[:onset])
            utt["true_start"] = time.time()
            self.mark("true_speech_start", utt["true_start"], utt=i)
            await push(clip[onset:cut])
            utt["true_eos"] = time.time()
            self.mark("true_speech_end", utt["true_eos"], utt=i)
            if self.cur is not None and self.cur.get("utt") == i:
                self.tl.eos = utt["true_eos"]
                self.tl.event("true end of speech (file mode)", utt["true_eos"])
            await push(clip[cut:])
            finished = time.time()
            if i < len(clips):
                await silence_until(lambda: self.last_play_start > finished, 30)
                if self.args.barge_in_after is not None:
                    await silence_until(lambda: False, self.args.barge_in_after)
                else:
                    await silence_until(lambda: not self.talker_busy, 60)
                    await push(np.zeros(IN_RATE // 2, dtype=np.int16))
        # The last turn: wait for the talker, the brain and any note to finish.
        end = time.monotonic() + self.args.max_wait
        calm = None
        while time.monotonic() < end and not self.closed:
            await push(silence)
            if self.settled():
                calm = calm or time.monotonic()
                if time.monotonic() - calm >= 1.5:
                    break
            else:
                calm = None
        if not self.settled():
            self.tl.note(f"(stopped waiting after {self.args.max_wait:.0f}s; brain busy={self.brain_busy})")

    # -- latency report ------------------------------------------------------------
    def _reply_of(self, turns):
        """The talker reply the user heard for these turns: the first that played without being cut
        off (a turn split by a pause can get a reply that the rest of the speech interrupts), else
        the last that played, else the last asked."""
        replies = [r for r in self.responses.values() if r["kind"] == "reply" and r["turn"] in turns]
        played = [r for r in replies if r.get("play_start")]
        heard = [r for r in played if not r.get("interrupted")]
        if heard:
            return heard[0]
        return (played or replies or [None])[-1]

    def stages(self, turns, true_start=None, true_eos=None):
        """Absolute times of every stage of one utterance (one or more VAD turns)."""
        ts = [self.turns[n] for n in turns if n in self.turns]
        if not ts:
            return {}
        last = ts[-1]
        out = {
            "vad_speech_start": ts[0].get("speech_start"),  # the VAD's estimate of when speech began
            "vad_speech_detected": ts[0].get("detected"),
            "vad_eos": last.get("eos"),  # the VAD's estimate of the end of speech
            "vad_pause": last.get("pause"),
            "turn_complete": last.get("turn_end"),
            "turn_confirmed": last.get("turn_confirmed"),  # --smart-turn veto: when the end was confirmed
            "commit_sent": last.get("commit_sent"),
            "talker_committed": last.get("committed"),
            "stt_request": last.get("stt_request"),
            "stt_result": last.get("stt"),
            "stt_partial_first": min((p["done"] for p in last.get("partials", []) if p.get("done")), default=None),
            "stt_partial_matched_final": last.get("partial_match"),
            "barge_in_stop": next((t["barge_in"] for t in ts if t.get("barge_in")), None),
        }
        appends = [a for t in ts for a in t.get("appends", [])]
        if appends:
            out["talker_first_append"] = appends[0][0]
            out["talker_last_append"] = appends[-1][0]
        # The answer to the whole utterance: the reply to its last VAD turn (when Smart Turn split it,
        # the talker may have answered the first part before the user finished).
        reply = self._reply_of(turns[-1:]) or self._reply_of(turns)
        if reply is not None:
            out.update({
                "talker_response_created": reply.get("started"),
                "talker_first_text": reply.get("first_text"),
                "talker_first_audio_chunk": reply.get("first_audio_received"),
                "talker_first_audible_audio": reply.get("first_audible_received"),
                "playback_start": reply.get("play_start"),
                "audible_playback": reply.get("audible_played"),
                "talker_response_done": reply.get("done"),
            })
        req = next((r for r in reversed(self.brain_requests) if set(r["turns"]) & set(turns)), None)
        early = next((r for r in self.brain_requests if r["early"] and set(r["turns"]) & set(turns)), None)
        if req is not None:
            out.update({"brain_sent": req["sent"], "brain_first_event": req.get("first"),
                        "brain_done": req.get("done")})
        if early is not None:
            out.update({"brain_early_sent": early["sent"], "brain_early_done": early.get("done")})
        # The first finding for these turns: a note event of a request that was not superseded.
        notes = [r["first_note"] for r in self.brain_requests
                 if set(r["turns"]) & set(turns) and r.get("first_note") and not r.get("superseded")]
        if notes:
            out["brain_first_note"] = min(notes)
        note = next((r for r in self.responses.values() if r["kind"] == "note" and r["turn"] in turns), None)
        if note is not None:
            out.update({"note_injected": note.get("injected"), "note_spoken": note.get("play_start"),
                        "note_audible": note.get("audible_played")})
        return {k: v for k, v in out.items() if v is not None}

    def report(self, meta):
        def rel(stages, origin):
            return {k: round(v - origin, 4) for k, v in stages.items()} if origin else {}

        utterances = []
        units = self.utts or [{"i": n, "turns": [n]} for n in sorted(self.turns)]
        for u in units:
            turns = u["turns"]
            true_start, true_eos = u.get("true_start"), u.get("true_eos")
            vad_eos = self.turns[turns[-1]].get("eos") if turns else None
            stages = self.stages(turns, true_start, true_eos)
            ts = [self.turns[n] for n in turns]
            utterances.append({
                "utt": u["i"], "wav": u.get("wav"), "speech_secs": u.get("speech_secs"),
                "true_speech_start": true_start, "true_speech_end": true_eos, "vad_turns": turns,
                "split": len(turns) > 1,
                "transcript": " ".join(t.get("text", "") for t in ts).strip(),
                "turn_end_how": ts[-1].get("turn_end_how") if ts else None,
                "smart_turn_p": ts[-1].get("smart_turn_p") if ts else None,
                "retractions": [r for t in ts for r in t.get("retractions", [])],
                "reply_text": (self._reply_of(turns[-1:]) or self._reply_of(turns) or {}).get("text"),
                "note": next((t["note"] for t in ts if t.get("note")), None),
                "early": {"text": self.early.get(turns[-1]), "confirmed": "early_confirmed" in ts[-1],
                          "superseded": bool((self.early_req.get(turns[-1]) or {}).get("superseded")),
                          "change": next((e.get("change") for e in self.log if e["stage"] == "brain_early_corrected"
                                          and e.get("turn") == turns[-1]), None)}
                if turns and turns[-1] in self.early else None,
                "absolute": stages,
                "from_true_end": rel(stages, true_eos),
                "from_true_start": rel(stages, true_start),
                "from_vad_end": rel(stages, vad_eos),
                "partials": [dict(p, **{k + "_from_true_end": round(p[k] - true_eos, 4)
                                        for k in ("started", "done") if p.get(k) and true_eos})
                             for t in ts for p in t.get("partials", [])],
                "talker_appends": [[round(a[0] - (true_start or ts[0]["speech_start"]), 4), round(a[1], 4),
                                    round(a[2], 5)] for t in ts for a in t.get("appends", [])],
                "talker_timing": [dict({k: v for k, v in e.items() if k != "stage"},
                                       from_true_end=round(e["t"] - true_eos, 4) if true_eos else None)
                                  for e in self.log if e["stage"] == "talker_timing" and e.get("turn") in turns],
            })
        return {
            "meta": dict(meta, feed_lag_max=round(self.feed_lag, 4), load_end=os.getloadavg(),
                         talker_clients_max=getattr(self.talker, "clients_max", None)),
            "utterances": utterances,
            "brain_requests": self.brain_requests,
            "context_updates": self.context_updates,
            "screen": None if self.screen is None else {
                "items": self.screen_items, "requests": [[round(t, 4), why] for t, why in self.screen.requests],
                "coalesced": self.screen.coalesced,
                "failures": [list(f) for f in self.screen.failures]},
            "events": self.log,
        }

    # -- summary -----------------------------------------------------------------
    def summary(self):
        def ms(a, b):
            return f"{(b - a) * 1000:6.0f}" if a is not None and b is not None else "     -"

        print("\nPer turn, ms from end of speech" + (" (true end of speech, file mode)" if self.utts else "")
              + ":", flush=True)
        for n, t in sorted(self.turns.items()):
            eos = self._true_eos(n)
            print(f"[turn {n}] STT heard: {t.get('text', '')!r}\n"
                  f"          turn end {ms(eos, t.get('turn_end'))} | talker first audio {ms(eos, t.get('first_audio'))}"
                  f" | STT {ms(eos, t.get('stt'))} | brain done {ms(eos, t.get('brain_done'))}"
                  f" | note injected {ms(eos, t.get('note_injected'))}", flush=True)
            reply = self._reply_of([n])
            if reply is not None:
                print(f"          commit sent {ms(eos, t.get('commit_sent'))} | committed {ms(eos, t.get('committed'))}"
                      f" | response.created {ms(eos, reply.get('started'))}"
                      f" | first text {ms(eos, reply.get('first_text'))}"
                      f" | first audible received {ms(eos, reply.get('first_audible_received'))}"
                      f" | audible playback {ms(eos, reply.get('audible_played'))}", flush=True)
            if t.get("partials"):
                print(f"          {len(t['partials'])} STT partials; first matching the final "
                      f"{ms(eos, t.get('partial_match'))}", flush=True)
            if t.get("barge_in"):
                print(f"          (the talker stopped {ms(t["speech_start"], t["barge_in"]).strip()} ms after the user began "
                      "speaking over it)", flush=True)
        for resp in self.responses.values():
            if resp["kind"] == "note" and resp.get("play_start"):
                print(f"Note {resp['note'][:60]!r}...: injected -> talker speaking "
                      f"{ms(resp['injected'], resp['play_start']).strip()} ms", flush=True)
        ru = resource.getrusage(resource.RUSAGE_SELF)
        rss = ru.ru_maxrss / (1024 * 1024) if sys.platform == "darwin" else ru.ru_maxrss / 1024
        wall = time.time() - STARTED
        print(f"Peak RSS {rss:.0f} MiB; CPU {ru.ru_utime + ru.ru_stime:.1f} s over {wall:.1f} s wall", flush=True)


def build_talker(args, instructions):
    """The talker --talker names, constructed but not connected: the cascade by default
    (its STT is --stt when that is a URL, else $VOICE_STT_URL, else the local speech
    service, since the cascade transcribes over HTTP), or talkers.make_talker's."""
    if args.talker == "cascade":
        from cascade import CascadedTalker
        from stt import DEFAULT_SPEECH_URL

        stt_url = (args.stt if args.stt.startswith(("http://", "https://"))
                   else os.environ.get("VOICE_STT_URL") or DEFAULT_SPEECH_URL)
        return CascadedTalker(stt_url=stt_url, stt_model=args.stt_model, llm_url=args.llm, llm_model=args.llm_model,
                              tts_url=args.tts, voice=args.voice or CASCADE_VOICE, instructions=instructions)
    from talkers import make_talker

    return make_talker(args.talker, instructions=instructions, voice=args.voice, dialect=args.talker_dialect,
                       openai_url=args.openai_url, model=args.talker_model, prefill=args.talker_prefill)


async def run(args):
    from stt import make_stt
    from turns import TurnDetector

    tl = Timeline(quiet=args.quiet)
    load_start = os.getloadavg()
    instructions = TALKER_INSTRUCTIONS.format(name=args.name, persona=("\n\n" + args.persona) if args.persona else "")
    context = Path(args.context_file).read_text() if args.context_file else ""
    if context:
        instructions += SCREEN_CONTEXT.format(text=context)
    update_text = Path(args.context_update).read_text() if args.context_update else ""
    talker = build_talker(args, instructions)
    stt = make_stt(args.stt, args.stt_model)
    brain = None if args.brain == "none" else BrainClient(args.brain, args.name)
    if brain is not None and not await brain.check():
        await brain.close()
        raise SystemExit(f"nothing answers at {args.brain}/v1/models: start ../brain/run.sh, or pass --brain none")
    detector = TurnDetector(vad_stop_secs=args.vad_stop_secs, mode=args.smart_turn,
                            fallback_secs=args.turn_fallback_secs)
    if stt is not None:
        t = time.time()
        await stt.warm()
        tl.note(f"STT {stt.name} warm in {time.time() - t:.1f}s")
    t = time.time()
    try:
        await talker.connect()
    except (OSError, RuntimeError, asyncio.TimeoutError) as e:
        for part in (stt, brain):
            if part is not None:
                await part.close()
        raise SystemExit(f"talker {talker.name}: {e or type(e).__name__}") from None
    connect_secs = time.time() - t
    tl.note(f"talker {talker.name} connected in {connect_secs:.2f}s; brain {args.brain}; "
            f"STT {stt.name if stt else 'none'}")
    if args.talker_prefill:
        echo = talker.prefill_echo
        tl.note(f"talker prefill: asked {args.talker_prefill}, talker reports {echo or 'nothing (not supported)'}")
    meta = {
        "argv": sys.argv[1:], "started": STARTED, "talker": talker.name, "talker_session": talker.session
        if not context else {k: v for k, v in talker.session.items() if k != "instructions"},
        "talker_connect_secs": round(connect_secs, 4), "prefill_requested": args.talker_prefill,
        "prefill_echo": talker.prefill_echo, "stt": stt.name if stt else None, "brain": args.brain,
        "stt_partials": args.stt_partials, "brain_early": args.brain_early,
        "vad_stop_secs": args.vad_stop_secs, "smart_turn": args.smart_turn != "off",
        "smart_turn_mode": args.smart_turn,
        "context_chars": len(context), "context_update_chars": len(update_text),
        "instructions_chars": len(instructions), "audible_rms": args.audible_rms, "load_start": load_start,
        "host": os.uname().nodename,
    }

    screen_sources = HelperSources() if args.screen == "mac" else None
    conductor = Conductor(args, talker, stt, brain, tl, detector, screen_sources=screen_sources)
    tasks = [asyncio.create_task(conductor.talker_loop()), asyncio.create_task(conductor.ticker())]
    if conductor.screen is not None:
        conductor.screen.request("start")
        tasks.append(asyncio.create_task(conductor.screen.watch()))
    if brain is not None:
        tasks.append(asyncio.create_task(conductor.brain_loop()))
    if update_text:
        tasks.append(asyncio.create_task(conductor.send_context_update(update_text, args.context_update_at)))
    try:
        if args.input_wav:
            out = ClockOutput(conductor.player)
            out.start()
            try:
                await conductor.feed_files(args.input_wav)
            finally:
                out.stop()
        else:
            from audio_io import DeviceInput, DeviceOutput

            frames = asyncio.Queue()
            mic = DeviceInput(conductor.loop, frames, _device(args.input_device))
            speaker = DeviceOutput(conductor.player, _device(args.output_device))
            speaker.start()
            mic.start()
            tl.note(f"\n  Listening as {args.name}. Use headphones (no echo cancellation; or --half-duplex). "
                    "Ctrl-C to quit.\n")
            try:
                while not conductor.closed:
                    await conductor.on_frame(await frames.get())
            finally:
                mic.stop()
                speaker.stop()
    finally:
        for task in tasks:
            task.cancel()
        conductor.summary()
        if args.report_json:
            out = Path(args.report_json)
            out.parent.mkdir(parents=True, exist_ok=True)
            out.write_text(json.dumps(conductor.report(meta), indent=1, default=str))
            print(f"Latency report: {out}", flush=True)
        if args.input_wav:
            out_path = Path(args.output_wav or CACHE / "out/conversation.wav")
            out_path.parent.mkdir(parents=True, exist_ok=True)
            secs = conductor.recorder.write(out_path)
            print(f"Recording (L user, R talker): {out_path} ({secs:.1f}s)", flush=True)
        await talker.close()
        detector.close()
        if screen_sources is not None:
            await screen_sources.close()
        if stt is not None:
            await stt.close()
        if brain is not None:
            await brain.close()


def main(argv=None):
    args = parse_args(argv)
    if args.list_devices:
        from audio_io import list_devices

        list_devices()
        return
    from loguru import logger

    logger.remove()  # pipecat's analyzers log at DEBUG through loguru
    logger.add(sys.stderr, level="WARNING")
    try:
        asyncio.run(run(args))
    except KeyboardInterrupt:
        pass


if __name__ == "__main__":
    main()
