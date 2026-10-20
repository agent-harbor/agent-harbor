#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The conductor: runs the user's conversation with a speech-to-speech talker
while the brain (an agent) thinks in parallel. See README.md and
../conductor-design.md.

    mic ─► VAD + Smart Turn ─┬─► talker (Realtime WS) ─────────────► speaker
                             │     ▲ brain notes   │ what it said
                             └─► STT ─► brain ◄────┘

Normally started through ./run.sh.
"""

import argparse
import asyncio
import os
import resource
import sys
import time
from collections import deque
from pathlib import Path

import numpy as np

from audio_io import FRAME, FRAME_BYTES, IN_RATE, ClockOutput, Player, Recorder, load_wav_16k, voiced_span
from brain_client import BrainClient
from scheduler import Conditions, NoteScheduler
from timeline import Timeline, short

STARTED = time.time()
CACHE = Path(os.environ.get("CONDUCTOR_CACHE", Path.home() / ".cache/agent-harbor/voice-poc/conductor"))

TALKER_INSTRUCTIONS = """You are {name}, the voice of the user's Agent Harbor manager, in a live spoken conversation. Everything you say is heard, so keep every reply short and natural: one or two spoken sentences, no lists, no Markdown.

A silent assistant, the agent, follows the same conversation. It can read the user's workspace, code and repositories, look things up and do real work. You cannot. Never guess facts about the user's work, files, repositories, code, builds, tasks or schedule, or anything you are not sure of: for those, say briefly that you will check ("Let me check.", "One moment, I'll look.") and stop there; the agent's finding will reach you. Handle greetings, small talk and the conversation itself on your own.

Messages that begin with "[from the agent]" are the agent's findings, not the user's words. When one arrives, tell the user the finding right away, briefly and in your own words, as if you had found it yourself. Do not add facts it does not contain.{persona}"""

NOTE_TEMPLATE = "[from the agent] {note}\n(Tell the user this now, briefly and in your own words.)"


def parse_args(argv=None):
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--config", help="TOML file whose keys are these options (dashes or underscores); "
                                     "flags given on the command line win")
    g = ap.add_argument_group("parts")
    g.add_argument("--talker", default="ws://127.0.0.1:8770",
                   help="ws://host:port (a Realtime-subset talker server), openai, or gemini (default %(default)s)")
    g.add_argument("--talker-dialect", choices=["subset", "ga"], default="subset",
                   help="Realtime dialect of a ws:// talker: subset (ours) or ga (OpenAI's current API)")
    g.add_argument("--talker-model", help="openai: Realtime model (gpt-realtime); gemini: Live model")
    g.add_argument("--openai-url", help="talk the OpenAI dialect to this URL instead of api.openai.com (testing)")
    g.add_argument("--voice", help="talker voice name")
    g.add_argument("--stt", default="auto",
                   help="speech service URL (OpenAI /v1/audio/transcriptions), local[:small|turbo|tiny|<hf repo>] "
                        "(MLX Whisper in-process), openai, none, or auto: $VOICE_STT_URL, else "
                        "http://127.0.0.1:8771 if it answers, else local (default %(default)s)")
    g.add_argument("--stt-model", help="model field for an STT URL; local model name for local")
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
    g.add_argument("--vad-stop-secs", type=float, default=0.2)
    g.add_argument("--no-smart-turn", action="store_true", help="end the turn at every VAD pause")
    g = ap.add_argument_group("audio")
    g.add_argument("--input-device", help="PortAudio input device (index or name)")
    g.add_argument("--output-device", help="PortAudio output device (index or name)")
    g.add_argument("--list-devices", action="store_true")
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
    def __init__(self, args, talker, stt, brain, timeline, detector):
        self.args = args
        self.talker = talker
        self.stt = stt
        self.brain = brain
        self.tl = timeline
        self.detector = detector
        self.loop = asyncio.get_running_loop()
        self.recorder = Recorder() if args.input_wav else None
        self.player = Player(self.loop, on_start=self._on_play_start, on_drained=self._on_play_drained,
                             recorder=self.recorder)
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
        # brain
        self.brain_events = [{"type": "conversation_start", "turn": 0}]
        self.brain_trigger = asyncio.Event()
        self.brain_busy = False
        self.brain_pending_user = False
        self.stt_running = 0
        self.closed = False

    # -- state ------------------------------------------------------------
    @property
    def talker_busy(self):
        return bool(self.requests or self.deferred) or self.active is not None or self.player.playing

    def conditions(self):
        return Conditions(user_speaking=self.detector.speaking, user_turn_open=self.detector.turn_open,
                          talker_busy=self.talker_busy, quiet_since=self.quiet_since)

    def settled(self):
        """Nothing left to happen without new input (file mode's end)."""
        return not (self.detector.turn_open or self.talker_busy or self.brain_busy or self.brain_pending_user
                    or self.stt_running or self.scheduler.pending)

    def _eos_offset(self, now, n=None):
        t = self.turns.get(n or self.turn_no) or {}
        return f" ({now - t['eos']:.2f}s after end of speech)" if t.get("eos") else ""

    # -- microphone frames -------------------------------------------------
    async def on_frame(self, frame: bytes):
        if self.args.half_duplex and self.player.playing:
            frame = bytes(FRAME_BYTES)
        if self.recorder is not None:
            self.recorder.add("user", time.time(), frame)
        sent = False
        for event in await self.detector.process(frame):
            kind = event[0]
            if kind == "speech_started":
                await self._speech_started(event[1])
                for f in self.detector.take_pre_roll():
                    await self._send_audio(f)
                sent = True
            elif kind == "resumed":
                self.tl.event("speech again: same turn, the user only paused")
            elif kind == "pause":
                self.cur["eos"] = event[2]
                self.tl.eos = event[2]
                self.tl.event(f"pause ({self.args.vad_stop_secs:.1f}s of silence): end-of-turn check")
            elif kind == "turn_complete":
                await self._turn_complete(event[1], event[2])
        if not sent and self.detector.turn_open:
            await self._send_audio(frame)
        await self.maybe_deliver()

    async def _send_audio(self, frame):
        self.turn_audio += frame
        await self.talker.append(frame)

    async def _speech_started(self, t):
        self.turn_no += 1
        self.cur = self.turns[self.turn_no] = {"n": self.turn_no, "speech_start": t}
        self.tl.new_turn(t)
        self.tl.event("speech detected (VAD)")
        if self.talker_busy:
            await self.barge_in()
        self.turn_audio = bytearray()
        await self.talker.begin_user_audio()

    async def barge_in(self):
        now = time.time()
        tag, played = self.player.flush()
        for request in self.requests:
            request["cancel"] = True  # cancel it as soon as it starts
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
        elif self.requests:
            self.tl.event("interrupted: the talker's pending response will be cancelled", now)
        self.quiet_since = now

    async def _turn_complete(self, now, how):
        p = self.detector.last_probability
        how = f"{how}, p={p:.2f}" if how == "smart turn" and p is not None else how
        self.cur["turn_end"] = now
        self.tl.event(f"turn complete ({how}) -> talker + STT")
        n = self.turn_no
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
        if self.stt is not None:
            asyncio.create_task(self._transcribe(n, bytes(self.turn_audio)))

    async def _transcribe(self, n, pcm):
        self.stt_running += 1
        started = time.time()
        try:
            text = await self.stt.transcribe(pcm)
        except Exception as e:
            self.tl.event(f"STT failed: {e}")
            return
        finally:
            self.stt_running -= 1
        now = time.time()
        self.turns[n]["stt"] = now
        self.turns[n]["text"] = text
        self.tl.event(f"STT heard: {text!r} ({now - started:.2f}s)")
        if text and self.brain is not None:
            self._brain_event({"type": "user", "turn": n, "text": text})
            self.brain_pending_user = True
            self.brain_trigger.set()

    # -- talker events -------------------------------------------------------
    async def talker_loop(self):
        async for ev in self.talker.events():
            now = time.time()
            if ev.kind == "response_started":
                request = self.requests.popleft() if self.requests else {"kind": "unprompted", "turn": self.turn_no}
                resp = dict(request, id=ev.response_id, text="", audio_bytes=0, started=now)
                self.responses[ev.response_id] = resp
                self.active = ev.response_id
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
                resp["audio_bytes"] += len(ev.audio)
                resp.setdefault("item_id", ev.item_id)
                self.player.enqueue(ev.audio, rid)
            elif ev.kind == "transcript":
                resp = self.responses.get(ev.response_id or self.active)
                if resp is not None:
                    resp["text"] += ev.text
            elif ev.kind == "response_done":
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
            elif ev.kind == "closed":
                self.tl.event("talker connection closed")
                self.closed = True
                return
            await self.maybe_deliver()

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
        cut = rid in self.cancelled or status == "cancelled"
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
            if resp["stalls"] == 1:
                self.tl.event(f"talker audio resumes after a {gap:.2f}s gap (further stalls are summed up "
                              "at the end)", now)
            return
        resp["play_start"] = now
        if resp["kind"] == "note":
            waited = now - resp["injected"]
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
            order = {"conversation_start": -1, "user": 0, "talker": 1, "talker_interrupted": 2, "note": 3}
            events = sorted(self.brain_events, key=lambda e: (e.get("turn", 0), order.get(e["type"], 9)))
            self.brain_events = []
            self.brain_pending_user = False
            said = sum(e["type"] == "talker" for e in events)
            users = [e["text"] for e in events if e["type"] == "user"]
            self.tl.event(f"brain asked: {short(' / '.join(users), 100)!r}"
                          f"{' + what the talker said' if said else ''}")
            self.brain_busy = True
            started = time.time()
            try:
                body = await self.brain.send(events)
            except Exception as e:
                self.tl.event(f"brain failed: {e}")
                body = {}
            finally:
                self.brain_busy = False
            elapsed = time.time() - started
            for e in events:
                if e["type"] == "user":
                    self.turns[e["turn"]]["brain_done"] = time.time()
            note = (body.get("note") or "").strip()
            if note:
                self.scheduler.add(note, time.time(), n)
                self.turns[n]["note"] = note
                self.turns[n]["note_at"] = time.time()
                self.tl.event(f"brain note after {elapsed:.1f}s: {short(note, 240)!r}")
            elif body:
                self.tl.event(f"brain: nothing to add ({elapsed:.1f}s)")
            await self.maybe_deliver()

    async def maybe_deliver(self):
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
        await self.talker.inject_text(NOTE_TEMPLATE.format(note=text), role=self.args.note_role)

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

        async def silence_until(predicate, timeout):
            end = time.monotonic() + timeout
            while not predicate() and time.monotonic() < end and not self.closed:
                await push(silence)
            return predicate()

        await push(np.zeros(IN_RATE // 2, dtype=np.int16))
        for i, clip in enumerate(clips, start=1):
            onset, cut = voiced_span(clip)
            await push(clip[:cut])
            self.true_eos = getattr(self, "true_eos", {})
            self.true_eos[i] = time.time()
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

    # -- summary -----------------------------------------------------------------
    def summary(self):
        def ms(a, b):
            return f"{(b - a) * 1000:6.0f}" if a is not None and b is not None else "     -"

        print("\nPer turn, ms from end of speech:", flush=True)
        for n, t in sorted(self.turns.items()):
            eos = t.get("eos")
            print(f"[turn {n}] STT heard: {t.get('text', '')!r}\n"
                  f"          turn end {ms(eos, t.get('turn_end'))} | talker first audio {ms(eos, t.get('first_audio'))}"
                  f" | STT {ms(eos, t.get('stt'))} | brain done {ms(eos, t.get('brain_done'))}"
                  f" | note injected {ms(eos, t.get('note_injected'))}", flush=True)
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


async def run(args):
    from talkers import make_talker
    from stt import make_stt
    from turns import TurnDetector

    tl = Timeline(quiet=args.quiet)
    instructions = TALKER_INSTRUCTIONS.format(name=args.name, persona=("\n\n" + args.persona) if args.persona else "")
    talker = make_talker(args.talker, instructions=instructions, voice=args.voice, dialect=args.talker_dialect,
                         openai_url=args.openai_url, model=args.talker_model)
    stt = make_stt(args.stt, args.stt_model)
    brain = None if args.brain == "none" else BrainClient(args.brain, args.name)
    if brain is not None and not await brain.check():
        await brain.close()
        raise SystemExit(f"nothing answers at {args.brain}/v1/models: start ../brain/run.sh, or pass --brain none")
    detector = TurnDetector(vad_stop_secs=args.vad_stop_secs, smart_turn=not args.no_smart_turn)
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
    tl.note(f"talker {talker.name} connected in {time.time() - t:.2f}s; brain {args.brain}; "
            f"STT {stt.name if stt else 'none'}")

    conductor = Conductor(args, talker, stt, brain, tl, detector)
    tasks = [asyncio.create_task(conductor.talker_loop()), asyncio.create_task(conductor.ticker())]
    if brain is not None:
        tasks.append(asyncio.create_task(conductor.brain_loop()))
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
        if args.input_wav:
            out_path = Path(args.output_wav or CACHE / "out/conversation.wav")
            out_path.parent.mkdir(parents=True, exist_ok=True)
            secs = conductor.recorder.write(out_path)
            print(f"Recording (L user, R talker): {out_path} ({secs:.1f}s)", flush=True)
        await talker.close()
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
