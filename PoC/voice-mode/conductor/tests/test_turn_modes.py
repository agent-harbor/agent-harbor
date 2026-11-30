# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Smart Turn off the event loop, as a gate and as a veto (turns.py; README.md
"Turn end: gate or veto"): the real TurnDetector and, for the conversation
tests, the real Conductor against the fake talker over a WebSocket.

Doubles, and why each is justified:
- ScriptedVAD replaces Silero VAD. The scenarios are about what happens at
  and after a pause (when Smart Turn is asked, what its verdict does to the
  turn and to the talker's reply), so the pauses must fall on exact frames;
  Silero on generated speech would put them wherever its model judges, and a
  test of the veto would then also be a test of the VAD. The real VAD with
  the real Smart Turn is measured by ../latency/turn_bench.py.
- SlowModel / HeldModel replace the Smart Turn ONNX model. The no-blocking
  test needs inference that is slow by a known amount (0.5 s, `time.sleep`,
  which like ONNX Runtime releases the GIL while it waits), and the veto tests
  need a verdict that arrives at a chosen moment (before the talker's audio,
  or after it began playing) with a chosen answer; the real model answers in
  ~35 ms with its own judgement.
- fake_talker.py (through test_realtime.Server) stands in for the GPU talker:
  the same Realtime protocol over a real WebSocket, with response.cancel,
  truncate, a configurable delay before the first audio and real-time or
  faster streaming; it needs no GPU or network.
- RecordingSTT returns a scripted transcript and records the audio it got;
  transcription quality is not under test.
- FakeSources (test_screen_context.py) replaces the screen sources in the
  screen-update test: the real ones need the Screen Recording permission and
  read whatever is on the screen, and the test needs a known focus change at a
  chosen moment (its header has the full justification).
"""

import asyncio
import dataclasses
import io
import threading
import time

import numpy as np
import pytest
from pipecat.audio.vad.vad_analyzer import VADState

from audio_io import FRAME, FRAME_BYTES, OUT_RATE, ClockOutput
from conductor import Conductor, parse_args
from talkers import RealtimeTalker
from test_realtime import Server
from timeline import Timeline
from screen import Window
from test_screen_context import FakeSources
from turns import PROVISIONAL, TurnDetector

CANNED = "Let me check that for you, it will only take a moment."


class ScriptedVAD:
    """VAD states by frame number (1-based, the detector's frame_no): SPEAKING
    inside the given [first, last) intervals, QUIET elsewhere."""

    def __init__(self, speech):
        self.speech = speech
        self.n = 0

    async def analyze_audio(self, frame):
        self.n += 1
        return VADState.SPEAKING if any(a <= self.n < b for a, b in self.speech) else VADState.QUIET


class SlowModel:
    """Answers `p` after `secs` of blocking work on whatever thread calls it."""

    def __init__(self, p, secs):
        self.p, self.secs = p, secs
        self.threads = []
        self.segments = []

    def predict(self, segment):
        self.threads.append(threading.get_ident())
        self.segments.append(segment)
        time.sleep(self.secs)
        return self.p


class HeldModel:
    """Call i answers answers[i], but only once the test sets release[i]."""

    def __init__(self, answers):
        self.answers = list(answers)
        self.release = [threading.Event() for _ in answers]
        self.called = [threading.Event() for _ in answers]
        self.n = 0

    def predict(self, segment):
        i = self.n
        self.n += 1
        self.called[i].set()
        if not self.release[i].wait(30):
            raise TimeoutError(f"verdict {i} never released")
        return self.answers[i]


class RecordingSTT:
    def __init__(self, text):
        self.text = text
        self.audio = []

    async def transcribe(self, pcm, prompt=None):
        self.audio.append(len(pcm) // 2)
        await asyncio.sleep(0.02)
        return self.text


async def until(predicate, what, timeout=20.0):
    """A scenario precondition: wait, without feeding frames, until it holds."""
    try:
        async with asyncio.timeout(timeout):
            while not predicate():
                await asyncio.sleep(0.01)
    except TimeoutError:
        raise AssertionError(f"scenario precondition never held: {what}") from None


SPEECH = (np.sin(np.arange(FRAME) / 16000 * 2 * np.pi * 220) * 8000).astype(np.int16).tobytes()
SILENCE = bytes(FRAME_BYTES)


def frame_for(n, speech):
    return SPEECH if any(a <= n < b for a, b in speech) else SILENCE


async def converse(mode, speech, frames, model, at_frame=None, speed=20.0, first_audio_delay=0.0,
                   fallback=3.0, screen_sources=None, extra_args=()):
    """Feed `frames` real-time frames (speech inside `speech`), then silence until settled.
    With `screen_sources`, screen context is on (--screen mac) and reads from them."""
    at_frame = at_frame or {}
    async with Server("subset", canned=CANNED) as server:
        server.args.speed = speed
        server.args.first_audio_delay = first_audio_delay
        talker = RealtimeTalker(server.url, instructions="x")
        await talker.connect()
        tl = Timeline(out=io.StringIO())
        screen = ["--screen", "mac"] if screen_sources is not None else []
        args = parse_args(["--input-wav", "x.wav", "--smart-turn", mode, "--note-grace", "0.3", *screen,
                           *extra_args])
        detector = TurnDetector(mode=mode, vad=ScriptedVAD(speech), model=model, fallback_secs=fallback)
        stt = RecordingSTT("Which repositories are here?")
        c = Conductor(args, talker, stt, None, tl, detector, screen_sources=screen_sources)
        clock = ClockOutput(c.player)
        clock.start()
        tasks = [asyncio.create_task(c.talker_loop()), asyncio.create_task(c.ticker())]
        n = 0
        try:
            for _ in range(frames):
                n += 1
                if n in at_frame:
                    await at_frame[n](c)
                await c.on_frame(frame_for(n, speech))
                await asyncio.sleep(0.02)
            for _ in range(600):
                if c.settled():
                    break
                n += 1
                await c.on_frame(SILENCE)
                await asyncio.sleep(0.02)
            assert c.settled(), "the conversation never settled"
        finally:
            clock.stop()
            for t in tasks:
                t.cancel()
            await talker.close()
            detector.close()
        c.server_items = server.sessions[0].items
        c.stt_audio = stt.audio
        return c, [what for _, what in tl.events]


def replies(c):
    return [r for r in c.responses.values() if r["kind"] == "reply"]


# --------------------------------------------------------------------------
# no blocking
# --------------------------------------------------------------------------

async def test_smart_turn_never_blocks_the_event_loop():
    """0.5 s of inference at the pause: frames keep flowing in real time and
    the loop never lags, because the model runs on the worker thread."""
    model = SlowModel(p=0.9, secs=0.5)
    det = TurnDetector(mode="gate", vad=ScriptedVAD([(3, 30)]), model=model)
    applied = []
    det.listener = lambda j: applied.append((time.time(), det.apply(j)))
    lags, stop = [], asyncio.Event()

    async def probe():
        while not stop.is_set():
            t = time.perf_counter()
            await asyncio.sleep(0.005)
            lags.append((time.time(), time.perf_counter() - t - 0.005))

    probe_task = asyncio.create_task(probe())
    events, durations = [], []
    t0 = time.monotonic()
    for n in range(1, 80):
        t = time.perf_counter()
        events += [(n, e) for e in await det.process(frame_for(n, [(3, 30)]))]
        durations.append((time.time(), time.perf_counter() - t))
        await asyncio.sleep(max(0.0, t0 + n * 0.02 - time.monotonic()))
    stop.set()
    await probe_task
    det.close()

    judging = next(e for _, e in events if e[0] == "judging")
    j = judging[2]
    assert model.threads and model.threads[0] != threading.get_ident(), "the model ran on the loop's thread"
    assert j["secs"] >= 0.5  # vacuity: inference did take that long
    start, end = j["submitted"], j["applied"]
    during = [d for t, d in durations if start < t < end]
    assert len(during) >= 20, f"only {len(during)} frames were processed while Smart Turn ran"
    assert max(during) < 0.02, f"a frame took {max(during):.3f} s while Smart Turn ran"
    lag = [x for t, x in lags if start < t < end]
    assert len(lag) >= 50 and max(lag) < 0.05, f"loop lag {max(lag):.3f} s while Smart Turn ran"
    # And its verdict ended the turn once it came.
    assert [e[0] for e in applied[0][1]] == ["verdict", "turn_complete"]
    assert applied[0][1][1][2] == "smart turn"


# --------------------------------------------------------------------------
# gate: as before
# --------------------------------------------------------------------------

async def test_gate_ends_the_turn_only_on_complete_and_judges_the_whole_turn():
    """The gate's events: a pause judged incomplete keeps the turn open,
    speech again is the same turn, the next pause judged complete ends it.
    The judged audio runs from 35 frames (0.7 s) before the frame where the
    VAD reported speech up to and including the pause frame (5-60 here).
    That is NOT the inline version's segment: on the same VAD script it
    judged 6-59 (34 frames before, and without the pause frame, which it
    appended after the verdict); ../../latency/tests/test_gate_compare.py
    pins both, and conductor/README.md "Turn end: gate or veto" gives the
    effect on Smart Turn's verdicts."""
    model = SlowModel(p=0.2, secs=0.0)
    det = TurnDetector(mode="gate", vad=ScriptedVAD([(40, 60), (80, 100)]), model=model)
    got = []
    det.listener = lambda j: got.extend(det.apply(j))
    frames = [np.full(FRAME, n, dtype=np.int16).tobytes() for n in range(1, 140)]
    for n, f in enumerate(frames, start=1):
        if n == 95:
            model.p = 0.9
        got += await det.process(f)
        await asyncio.sleep(0.02)
    det.close()
    kinds = [e[0] for e in got if e[0] not in ("judging", "verdict")]
    assert kinds == ["speech_started", "pause", "resumed", "pause", "turn_complete"]
    assert got[[e[0] for e in got].index("turn_complete")][2] == "smart turn"
    values = sorted(set(np.round(model.segments[0] * 32768).astype(int)))
    assert values == list(range(40 - 35, 61)), "first judgement: from 35 frames before speech to the pause"
    second = sorted(set(np.round(model.segments[1] * 32768).astype(int)))
    assert second == list(range(40 - 35, 101)), "second judgement: the whole turn so far"
    assert not det.turn_open


@pytest.mark.parametrize("mode", ["gate", "veto"])
async def test_the_next_turn_is_judged_the_same_however_long_inference_took(mode):
    """A verdict that ends a turn ends it at the pause it judged: the next
    turn's judged audio starts right after that pause, whether the verdict
    took 0 or 0.2 s (10 frames) to come. Otherwise a slower inference (a
    loaded host) would change Smart Turn's next input, and its answer."""
    segments = []
    for secs in (0.0, 0.2):
        model = SlowModel(p=0.9, secs=secs)
        det = TurnDetector(mode=mode, vad=ScriptedVAD([(40, 60), (90, 120)]), model=model)
        det.listener = det.apply
        t0 = time.monotonic()
        for n in range(1, 160):
            await det.process(np.full(FRAME, n, dtype=np.int16).tobytes())
            await asyncio.sleep(max(0.0, t0 + n * 0.02 - time.monotonic()))
        det.close()
        assert len(model.segments) == 2
        segments.append(sorted(set(np.round(model.segments[1] * 32768).astype(int))))
    assert segments[0] == segments[1] == list(range(61, 121)), "the second turn's audio starts after the first pause"


async def test_gate_silence_fallback_ends_a_turn_judged_incomplete():
    det = TurnDetector(mode="gate", vad=ScriptedVAD([(5, 20)]), model=SlowModel(p=0.1, secs=0.0),
                       fallback_secs=0.5)
    got = []
    det.listener = lambda j: got.extend((None, e) for e in det.apply(j))
    for n in range(1, 60):
        for e in await det.process(SILENCE):
            got.append((n, e))
        await asyncio.sleep(0.02)
    det.close()
    ends = [(n, e) for n, e in got if e[0] == "turn_complete"]
    assert len(ends) == 1 and ends[0][1][2] == "silence fallback"
    assert ends[0][0] == 19 + 25  # 0.5 s of silence after the last speech frame (19)


async def test_gate_conversation_one_reply_after_the_complete_verdict():
    """The conductor with the gate: frames reach the talker while Smart Turn
    runs, the incomplete pause commits nothing, and the complete one commits
    the turn once, with STT once over the whole turn."""
    model = SlowModel(p=0.2, secs=0.3)
    speech = [(5, 30), (60, 90)]

    async def complete_next(c):
        model.p = 0.9

    c, lines = await converse("gate", speech, 100, model, at_frame={70: complete_next})
    assert [r["turn"] for r in replies(c)] == [1]
    assert [i[0] for i in c.server_items].count("user_audio") == 1
    assert any(line.startswith("speech again: same turn") for line in lines)
    t = c.turns[1]
    assert t["turn_end_how"] == "smart turn" and "retractions" not in t
    assert len(c.stt_audio) == 1 and c.stt_audio[0] >= (25 + 30) * FRAME
    # Audio kept going to the talker while the 0.3 s inference ran.
    verdicts = [e for e in c.log if e["stage"] == "smart_turn_verdict"]
    first = verdicts[0]
    sent = [a for a in t["appends"] if first["submitted"] < a[0] < first["t"]]
    assert len(sent) >= 10, f"only {len(sent)} frames went to the talker while Smart Turn ran"


# --------------------------------------------------------------------------
# veto
# --------------------------------------------------------------------------

async def test_veto_before_any_audio_cancels_the_reply_and_reopens_the_turn():
    """VAD ends the turn and the reply starts; Smart Turn says "not done"
    before the talker's first audio: the reply is cancelled, nothing of it is
    heard, the same turn goes on, and the turn's real end gets one reply to
    both parts, with STT once over all of it."""
    model = HeldModel([0.1, 0.9])
    speech = [(5, 30), (70, 95)]

    async def veto_after_response_created(c):
        await until(lambda: any(r["turn"] == 1 for r in replies(c)), "the talker started the first reply")
        assert not c.player.playing and not any(r.get("audio_bytes") for r in replies(c))
        model.release[0].set()
        await until(lambda: c.turns[1].get("retractions"), "the veto was applied")

    async def confirm(c):
        model.release[1].set()

    c, lines = await converse("veto", speech, 110, model, first_audio_delay=1.0,
                              at_frame={45: veto_after_response_created, 100: confirm})
    t = c.turns[1]
    assert len(c.turns) == 1, "the re-opened turn is the same turn"
    rec = t["retractions"][0]
    assert rec["how"] == "smart turn" and rec["heard_secs"] == 0.0
    assert rec["reply_state"] in ("generating", "requested")
    first, second = replies(c)
    assert first.get("retracted") and first.get("interrupted") and not first.get("play_start")
    assert c.player.played.get(first["id"], 0) == 0, "audio of the vetoed reply was played"
    assert first["audio_bytes"] == 0, "audio of the vetoed reply reached the player"
    assert second.get("play_start") and not second.get("interrupted")
    assert t["turn_confirmed_how"] == "smart turn"
    assert t["turn_end"] < t["turn_confirmed"]
    # The talker got the first part, then the rest; it answered once, after both.
    kinds = [i[0] for i in c.server_items]
    assert kinds.count("user_audio") == 2
    said = [i[1] for i in c.server_items if i[0] == "assistant"]
    assert said[0] == "" and said[-1] == CANNED
    # STT ran once, after the confirmation, over the whole turn.
    assert len(c.stt_audio) == 1 and c.stt_audio[0] >= (25 + 25) * FRAME
    stt = next(e for e in c.log if e["stage"] == "stt_request")
    assert stt["t"] >= t["turn_confirmed"]
    assert any(line.startswith("turn end withdrawn (Smart Turn says the user is not done") for line in lines)


async def test_veto_after_playback_began_stops_it_and_drops_the_rest():
    """A late verdict (the reply is already playing): playback stops at once,
    the talker is told to cancel and truncate, none of that reply's later
    audio is played or even queued, and the turn goes on."""
    model = HeldModel([0.1, 0.9])
    speech = [(5, 30), (100, 125)]
    at = {}

    async def veto_while_playing(c):
        await until(lambda: any(r.get("play_start") for r in replies(c)), "the first reply began playing")
        await asyncio.sleep(0.2)  # 0.2 s of it is heard
        resp = replies(c)[0]
        assert resp["id"] == c.active, "vacuity: the talker is still generating that reply"
        model.release[0].set()
        await until(lambda: c.turns[1].get("retractions"), "the veto was applied")
        at["played"] = c.player.played.get(resp["id"], 0)
        at["received"] = resp["audio_bytes"]

    async def confirm(c):
        model.release[1].set()

    c, lines = await converse("veto", speech, 140, model, speed=1.0,
                              at_frame={45: veto_while_playing, 130: confirm})
    first, second = replies(c)
    rec = c.turns[1]["retractions"][0]
    assert rec["reply_state"] == "playing" and rec["heard_secs"] >= 0.15
    assert c.player.played[first["id"]] == at["played"], "the vetoed reply kept playing"
    assert rec["heard_secs"] == at["played"] / 2 / OUT_RATE
    assert first["audio_bytes"] == at["received"], "audio of the vetoed reply arrived after the veto"
    said = [i[1] for i in c.server_items if i[0] == "assistant"]
    assert len(said[0].split()) < len(CANNED.split()), "vacuity: the talker had more to say"
    assert second.get("play_start") and not second.get("interrupted")
    assert first.get("done") and c.cancelled >= {first["id"]}


async def test_veto_confirmed_keeps_the_reply_and_starts_stt():
    model = HeldModel([0.9])
    speech = [(5, 30)]

    async def confirm(c):
        await until(lambda: replies(c), "the reply was requested")
        model.release[0].set()

    c, lines = await converse("veto", speech, 60, model, at_frame={34: confirm})
    t = c.turns[1]
    assert t["turn_end_how"] == PROVISIONAL and t["turn_confirmed_how"] == "smart turn"
    assert "retractions" not in t
    (reply,) = replies(c)
    assert reply.get("play_start") and not reply.get("interrupted")
    assert len(c.stt_audio) == 1


async def test_veto_a_stalled_verdict_holds_a_brain_note_until_the_end_stands():
    """Smart Turn stalls after a provisional end: the provisional reply plays
    out and the talker goes idle, and a brain note is pending past its grace
    period. The note must wait, since the verdict may still re-open the turn
    and the note would then land inside it; once the end is confirmed, the
    note is spoken."""
    model = HeldModel([0.9])
    note = "Five repositories."
    seen = {}

    async def stall(c):
        await until(lambda: replies(c) and replies(c)[0].get("done") and not c.talker_busy,
                    "the provisional reply played out and the talker is idle")
        assert c.detector.provisional is not None, "vacuity: the verdict is still outstanding"
        c.scheduler.add(note, time.time(), 1)
        await asyncio.sleep(c.args.note_grace + 0.5)  # the ticker tries every 0.1 s meanwhile
        cond = c.conditions()
        seen["blocked"] = c.scheduler.blocked_by(time.time(), cond)
        # Vacuity: only the provisional end holds the note back.
        seen["otherwise"] = c.scheduler.blocked_by(time.time(), dataclasses.replace(cond, turn_end_provisional=False))
        seen["notes_while_provisional"] = [r for r in c.responses.values() if r["kind"] == "note"]
        seen["pending"] = [n.text for n in c.scheduler.pending]
        model.release[0].set()
        await until(lambda: c.turns[1].get("turn_confirmed"), "the end was confirmed")

    c, lines = await converse("veto", [(5, 30)], 60, model, at_frame={40: stall})
    assert seen["notes_while_provisional"] == [], "a brain note was spoken during a provisional turn end"
    assert seen["pending"] == [note]
    assert seen["blocked"] == "turn end is provisional"
    assert seen["otherwise"] is None
    t = c.turns[1]
    assert t["turn_confirmed_how"] == "smart turn"
    notes = [r for r in c.responses.values() if r["kind"] == "note"]
    assert len(notes) == 1 and t["note_injected"] > t["turn_confirmed"]
    assert c.scheduler.pending == []


async def test_veto_speech_resumed_before_the_verdict_retracts_and_ignores_it():
    model = HeldModel([0.9, 0.9])
    speech = [(5, 30), (40, 60)]

    async def release_late(c):
        model.release[0].set()  # complete, but the user is already speaking again
        await until(lambda: any(e["stage"] == "smart_turn_verdict" for e in c.log), "the stale verdict arrived")
        model.release[1].set()

    c, lines = await converse("veto", speech, 80, model, first_audio_delay=1.0, at_frame={50: release_late})
    t = c.turns[1]
    assert [r["how"] for r in t["retractions"]] == ["speech resumed"]
    stale = next(e for e in c.log if e["stage"] == "smart_turn_verdict")
    assert stale["outcome"] == "stale: speech resumed"
    assert t["turn_confirmed_how"] == "smart turn"
    first, second = replies(c)
    assert c.player.played.get(first["id"], 0) == 0 and second.get("play_start")


async def test_veto_then_silence_ends_the_turn_by_the_fallback():
    """Vetoed, and the user says nothing more: the silence fallback ends the
    turn, its reply is the one heard, and STT runs then."""
    model = HeldModel([0.1])
    model.release[0].set()
    c, lines = await converse("veto", [(5, 30)], 40, model, first_audio_delay=1.0, fallback=1.0)
    t = c.turns[1]
    assert [r["how"] for r in t["retractions"]] == ["smart turn"]
    assert t["turn_end_how"] == "silence fallback"
    first, second = replies(c)
    assert c.player.played.get(first["id"], 0) == 0 and second.get("play_start")
    assert len(c.stt_audio) == 1


async def test_veto_a_stalled_verdict_holds_a_screen_update_until_the_end_stands():
    """As for a brain note: Smart Turn stalls after a provisional end, the
    provisional reply plays out and the talker goes idle, and the screen
    changes (a focus change). The user is silent and the talker idle by the
    VAD's and the talker's account, but the verdict may still re-open the
    turn, so the talker's screen item must wait (conductor-design.md "Screen
    context"); once the end is confirmed it is sent, the newest reading only."""
    model = HeldModel([0.9])
    src = FakeSources()
    terminal = Window(app="iTerm2", title="zsh — voice-campaign", window_id=7, pid=8)
    seen = {}

    async def stall(c):
        await until(lambda: replies(c) and replies(c)[0].get("done") and not c.talker_busy,
                    "the provisional reply played out and the talker is idle")
        assert c.detector.provisional is not None, "vacuity: the verdict is still outstanding"
        src.win, src.lines = terminal, ["$ git status", "On branch voice-campaign"]
        for _ in range(4):  # the watcher's polls; the debounce is 0 here
            await c.screen.check_focus()
            await c.screen.wait_idle()
            await asyncio.sleep(0.01)
        await asyncio.sleep(0.5)  # the ticker tries to deliver every 0.1 s meanwhile
        # Vacuity: by the checks that held before, the moment would do.
        seen["silent_and_idle"] = not (c.talker_busy or c.detector.speaking or c.detector.turn_open)
        seen["still_provisional"] = c.detector.provisional is not None
        seen["sent_while_provisional"] = [r["trigger"] for r in c.screen_items if "sent" in r]
        seen["pending"] = c.screen_pending and c.screen_pending["trigger"]
        model.release[0].set()
        await until(lambda: c.turns[1].get("turn_confirmed"), "the end was confirmed")

    c, lines = await converse("veto", [(5, 30)], 60, model, at_frame={40: stall}, screen_sources=src,
                              extra_args=["--screen-debounce", "0"])
    assert seen["sent_while_provisional"] == [], "a screen update reached the talker during a provisional turn end"
    assert seen == {"silent_and_idle": True, "still_provisional": True, "sent_while_provisional": [],
                    "pending": "focus_change"}, seen
    t = c.turns[1]
    assert t["turn_confirmed_how"] == "smart turn"
    sent = [r for r in c.screen_items if "sent" in r]
    assert [r["trigger"] for r in sent] == ["focus_change"]  # the speech-start reading was replaced
    assert sent[0]["sent"] > t["turn_confirmed"]
    said = [i for i in c.server_items if i[0] == "text" and i[1] == "system" and i[2].startswith("[screen update]")]
    assert len(said) == 1 and "app: iTerm2" in said[0][2]


@pytest.mark.xfail(strict=True, reason=(
    "issues/2026-11-30-a-late-veto-lets-the-user-hear-part-of-the-reply-the-voice-channel-spec-says-is-never-heard.org: "
    "audio of a reply started at a provisional turn end plays as it arrives, so a verdict later than the "
    "first audio is heard; the fix (Voice-Channel.md, Persistent Voice Call Contract, step 3: no reply "
    "audio is played while its turn end may still be retracted) flips this test"))
async def test_veto_after_the_first_audio_arrived_is_never_heard():
    """Voice-Channel.md, Persistent Voice Call Contract, step 3: a retraction's
    reply is not heard. The verdict is slower than the talker here: the first
    reply's audio has arrived before Smart Turn says "not done". Nothing of
    that reply may have been played."""
    model = HeldModel([0.1, 0.9])
    speech = [(5, 30), (100, 125)]
    at = {}

    async def veto_after_first_audio(c):
        await until(lambda: any(r.get("first_audio_received") for r in replies(c)),
                    "the first reply's audio arrived from the talker")
        await asyncio.sleep(0.2)  # the verdict is 0.2 s later than the first audio
        resp = replies(c)[0]
        assert c.detector.provisional is not None, "vacuity: the turn end can still be retracted"
        model.release[0].set()
        await until(lambda: c.turns[1].get("retractions"), "the veto was applied")
        at["id"] = resp["id"]

    async def confirm(c):
        model.release[1].set()

    c, lines = await converse("veto", speech, 140, model, speed=1.0,
                              at_frame={45: veto_after_first_audio, 130: confirm})
    rec = c.turns[1]["retractions"][0]
    assert c.player.played.get(at["id"], 0) == 0, "audio of the vetoed reply was played"
    assert rec["heard_secs"] == 0.0
