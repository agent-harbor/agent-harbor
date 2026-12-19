# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The conductor's flow with a scripted turn detector, the fake talker and a
scripted brain: when notes are injected, and what the brain is told.

Doubles, and why each is justified:
- ScriptedDetector replaces Silero VAD + Smart Turn. These tests are about
  what the conductor does once a turn starts or ends, so the turn boundaries
  must be exact frame numbers; real VAD on generated speech would make them
  depend on the models' judgement. The detector is covered by the file-mode
  runs (run.sh --fake-talker --test) and the latency bench.
- fake_talker.py (through test_realtime.Server) stands in for the GPU talker.
  It speaks the same Realtime protocol over a real WebSocket, honours text
  injection, cancel and truncate, and needs no GPU or network.
- FakeSTT returns scripted transcripts; transcription quality is not under
  test here.
- FakeBrainClient / GatedBrain return scripted notes instead of running an
  agent session. GatedBrain answers when the scenario says so rather than
  after a wall-clock delay, so a scenario such as "the note arrives while the
  user is speaking" holds however slowly a loaded host runs the frame loop.
"""

import asyncio
import io
import time

from audio_io import FRAME_BYTES, ClockOutput
from brain_client import FakeBrainClient
from conductor import Conductor, parse_args
from talkers import RealtimeTalker
from test_realtime import Server
from timeline import Timeline
from turns import PROVISIONAL


class ScriptedDetector:
    """Turn events at given frame numbers instead of VAD + Smart Turn."""

    def __init__(self, script):
        self.script = script  # frame number -> event kind
        self.frame = 0
        self.speaking = False
        self.turn_open = False
        self.last_probability = 0.9
        self.held = []  # as turns.TurnDetector: frames since a provisional end, not streamed
        self.provisional = None  # as turns.TurnDetector: the pending provisional end, or None

    async def process(self, frame):
        now = time.time()
        kind = self.script.get(self.frame)
        self.frame += 1
        if self.provisional is not None and kind is None:
            self.held.append(frame)
        if kind == "start":
            self.speaking = self.turn_open = True
            return [("speech_started", now)]
        if kind == "end":
            self.speaking = self.turn_open = False
            return [("pause", now, now - 0.2), ("turn_complete", now, "smart turn")]
        # A provisional end that Smart Turn may still withdraw ("retract": the user went on)
        # or let stand ("confirm"). While it is provisional the turn is closed and the frames
        # are held, as turns.TurnDetector does; a retraction hands them over (take_held).
        if kind == "provisional":
            self.speaking = self.turn_open = False
            self.provisional = {"outcome": None}
            return [("pause", now, now - 0.2), ("turn_complete", now, PROVISIONAL)]
        if kind == "retract":
            self.speaking = self.turn_open = True
            self.provisional = None
            return [("retracted", now, "speech resumed"), ("resumed", now)]
        if kind == "confirm":
            self.provisional = None
            self.held = []
            return [("turn_confirmed", now, "smart turn")]
        return []

    def take_held(self):
        frames, self.held = self.held, []
        return frames

    def take_pre_roll(self):
        return [bytes(FRAME_BYTES)]


class FakeSTT:
    def __init__(self, texts):
        self.texts = list(texts)

    async def transcribe(self, pcm):
        await asyncio.sleep(0.05)
        return self.texts.pop(0)


class GatedBrain(FakeBrainClient):
    """A scripted brain whose answers wait for the scenario, not for the clock.

    Request i (0-based) sets asked[i] when it arrives and, if gated[i], waits
    for release[i] before answering. Ungated requests answer at once.
    """

    def __init__(self, replies, gated):
        super().__init__(replies, delay=0.0)
        self.gated = list(gated)
        self.asked = [asyncio.Event() for _ in replies]
        self.release = [asyncio.Event() for _ in replies]

    async def send(self, events, **kw):
        i = len(self.requests)
        if i < len(self.asked):
            self.asked[i].set()
            if self.gated[i]:
                await self.release[i].wait()
        return await super().send(events, **kw)


async def until(predicate, what, timeout=30.0):
    """Wait, without feeding frames, until predicate() holds.

    A scenario precondition, not a tolerance: the frames the test feeds stop
    while it waits, so the detector's state (speaking or not) is frozen, and
    the timeout only turns a conductor that never gets there into a failure
    instead of a hang.
    """
    try:
        async with asyncio.timeout(timeout):
            while not predicate():
                await asyncio.sleep(0.01)
    except TimeoutError:
        raise AssertionError(f"scenario precondition never held: {what}") from None


async def converse(script, frames, brain, stt_texts, canned="Let me check that for you.", at_frame=None):
    """Feed `frames` frames of the script, then silence until the conductor settles.

    at_frame maps a frame number to `async hook(conductor)`, awaited before
    that frame is fed: the scenario's synchronisation points.
    """
    at_frame = at_frame or {}
    async with Server("subset", canned=canned) as server:
        server.args.speed = 20.0
        talker = RealtimeTalker(server.url, instructions="x")
        await talker.connect()
        out = io.StringIO()
        tl = Timeline(out=out)
        args = parse_args(["--input-wav", "x.wav", "--note-grace", "0.3", "--brain-wait-talker", "1.0"])
        c = Conductor(args, talker, FakeSTT(stt_texts), brain, tl, ScriptedDetector(script))
        clock = ClockOutput(c.player)
        clock.start()
        tasks = [asyncio.create_task(c.talker_loop()), asyncio.create_task(c.brain_loop()),
                 asyncio.create_task(c.ticker())]
        silence = bytes(FRAME_BYTES)
        for i in range(frames):
            if i in at_frame:
                await at_frame[i](c)
            await c.on_frame(silence)
            await asyncio.sleep(0.02)
        for _ in range(500):  # until everything has happened
            if c.settled():
                break
            await c.on_frame(silence)
            await asyncio.sleep(0.02)
        clock.stop()
        for t in tasks:
            t.cancel()
        await talker.close()
        return c, [what for _, what in tl.events]


def index(lines, prefix):
    return next(i for i, line in enumerate(lines) if line.startswith(prefix))


async def test_note_waits_for_the_talker_then_is_spoken():
    brain = FakeBrainClient(["There are five repositories."], delay=0.2)
    c, lines = await converse({0: "start", 40: "end"}, 60, brain, ["Which repositories are here?"])
    # The brain heard the user and what the talker said.
    sent = brain.requests[0]
    assert sent[0]["type"] == "conversation_start"
    assert {"type": "user", "turn": 1, "text": "Which repositories are here?"} in sent
    assert any(e["type"] == "talker" and e["text"] == "Let me check that for you." for e in sent)
    # The note arrived during or after "let me check" and was injected only once the talker finished.
    assert index(lines, "talker finished speaking") < index(lines, "note injected")
    assert index(lines, "note injected") < index(lines, "talker speaking the note")
    note = [r for r in c.responses.values() if r["kind"] == "note"]
    assert note and note[0]["text"] == "Okay, I found it. There are five repositories."
    assert c.scheduler.pending == []


async def test_note_never_lands_while_the_user_speaks():
    # The brain answers turn 1 while the user is in the middle of turn 2.
    # The brain's answer is released by the scenario, not by a wall-clock
    # delay: with a fixed delay the note could arrive before turn 2 began
    # whenever the host ran the frame loop slower than real time, and the
    # test then exercised a different scenario (and failed on its order).
    brain = GatedBrain(["Five repositories.", None], gated=[True, False])
    script = {0: "start", 20: "end", 90: "start", 200: "end"}
    blocked = []

    async def before_turn_2(c):
        # Turn 1 has gone to the brain on its own, before the user speaks again.
        await until(brain.asked[0].is_set, "the brain was asked about turn 1 before turn 2")

    async def mid_turn_2(c):
        assert c.detector.speaking and c.detector.turn_open
        brain.release[0].set()
        await until(lambda: "note_at" in c.turns[1], "the brain's note for turn 1 arrived")
        # The note is ready while the user speaks: still pending, and the
        # scheduler says why it waits ("nothing pending" if it was injected).
        blocked.append(c.scheduler.blocked_by(time.time(), c.conditions()))

    c, lines = await converse(script, 230, brain, ["Which repositories?", "And the branches?"],
                              at_frame={80: before_turn_2, 140: mid_turn_2})
    assert blocked == ["user is speaking"]
    assert len(brain.requests) == 2 and brain.replies == []
    assert {"type": "user", "turn": 1, "text": "Which repositories?"} in brain.requests[0]
    starts = [i for i, line in enumerate(lines) if line.startswith("speech detected")]
    ends = [i for i, line in enumerate(lines) if line.startswith("turn complete")]
    assert len(starts) == len(ends) == 2
    note_line = index(lines, "brain note")
    assert starts[1] < note_line < ends[1]  # it was ready while the user spoke, and waited
    injected = index(lines, "note injected")
    assert injected > ends[1]
    assert len([line for line in lines if line.startswith("note injected")]) == 1
    # Turn 2's own reply came first; the note after it finished.
    finished = [i for i, line in enumerate(lines) if line.startswith("talker finished speaking")]
    assert any(ends[1] < i < injected for i in finished), "\n".join(lines)
    note = [r for r in c.responses.values() if r["kind"] == "note"]
    assert note and not note[0].get("interrupted")
    assert c.scheduler.pending == []


async def test_grace_period_counts_from_the_end_of_playback():
    # The speaker runs dry inside Player.take (the audio thread in live mode,
    # the clock task in file mode); on_drained reaches the conductor only on a
    # later event-loop turn. In between, the grace period must already count
    # from that moment, not from the last quiet_since the conductor recorded
    # (here the end of a user turn long ago), or a note lands the instant the
    # talker's reply stops.
    args = parse_args(["--input-wav", "x.wav", "--note-grace", "0.3"])
    c = Conductor(args, None, None, None, Timeline(out=io.StringIO()), ScriptedDetector({}))
    c.quiet_since = time.time() - 10.0
    c.scheduler.add("Five repositories.", time.time(), 1)
    c.player.enqueue(bytes(960), "reply")
    c.player.take(960)  # its last sample plays
    c.player.take(960)  # runs dry: on_drained is queued, not yet run
    assert not c.player.playing
    assert c.scheduler.blocked_by(time.time(), c.conditions()) == "grace period"
    await c.maybe_deliver()  # must not inject (the talker is None: injecting would raise)
    assert [n.text for n in c.scheduler.pending] == ["Five repositories."]
    # Once the grace period has passed, the note may go.
    assert c.scheduler.blocked_by(time.time() + 0.31, c.conditions()) is None


async def test_nothing_to_add_injects_nothing():
    brain = FakeBrainClient([None], delay=0.1)
    c, lines = await converse({0: "start", 30: "end"}, 50, brain, ["Hi there!"],
                              canned="Hi! What can I do for you?")
    assert any(line.startswith("brain: nothing to add") for line in lines)
    assert not any(line.startswith("note injected") for line in lines)
    assert all(r["kind"] != "note" for r in c.responses.values())


async def test_latency_report_has_every_stage():
    brain = FakeBrainClient(["There are five repositories."], delay=0.2)
    c, lines = await converse({0: "start", 40: "end"}, 60, brain, ["Which repositories are here?"])
    report = c.report({"test": True})
    u = report["utterances"][0]
    stages = u["from_vad_end"]
    for stage in ("turn_complete", "commit_sent", "talker_committed", "talker_response_created",
                  "talker_first_text", "talker_first_audible_audio", "playback_start", "audible_playback",
                  "stt_request", "stt_result", "brain_sent", "brain_first_event", "brain_done",
                  "note_injected", "note_spoken"):
        assert stage in stages, stage
    assert stages["commit_sent"] <= stages["talker_committed"] <= stages["talker_response_created"]
    assert stages["talker_first_audible_audio"] <= stages["audible_playback"]
    # The fake talker's x.talker.timing event reached the report and the timeline.
    assert [e["timing"] for e in u["talker_timing"]] == ["commit_prefill"]
    assert any(line.startswith("talker timing: commit_prefill") for line in lines)
    assert u["talker_appends"]
    import json

    json.dumps(report, default=str)


async def test_stt_partials_and_early_brain():
    class GrowingSTT:
        async def transcribe(self, pcm):
            await asyncio.sleep(0.02)
            return "Which repositories are here?"

    brain = FakeBrainClient(["Five."], delay=0.1)
    async with Server("subset") as server:
        server.args.speed = 20.0
        talker = RealtimeTalker(server.url, instructions="x")
        await talker.connect()
        tl = Timeline(out=io.StringIO())
        args = parse_args(["--input-wav", "x.wav", "--stt-partials", "0.2", "--brain-early"])
        c = Conductor(args, talker, GrowingSTT(), brain, tl, ScriptedDetector({0: "start", 60: "end"}))
        tasks = [asyncio.create_task(c.talker_loop()), asyncio.create_task(c.brain_loop())]
        for _ in range(120):
            await c.on_frame(bytes(FRAME_BYTES))
            await asyncio.sleep(0.02)
        for t in tasks:
            t.cancel()
        await talker.close()
    t = c.turns[1]
    assert len(t["partials"]) >= 2
    assert t["partial_match"] <= t["stt"]
    # The stable partial went to the brain before the turn ended; the final only confirmed it.
    assert brain.requests and any(e.get("partial") for e in brain.requests[0])
    assert t["early_sent"] < t["turn_end"]
    assert "early_confirmed" in t
    assert not any(e["type"] == "user" and not e.get("partial") for r in brain.requests for e in r)
