# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The conductor's flow with a scripted turn detector, the fake talker and a
scripted brain: when notes are injected, and what the brain is told."""

import asyncio
import io

from audio_io import FRAME_BYTES, ClockOutput
from brain_client import FakeBrainClient
from conductor import Conductor, parse_args
from talkers import RealtimeTalker
from test_realtime import Server
from timeline import Timeline


class ScriptedDetector:
    """Turn events at given frame numbers instead of VAD + Smart Turn."""

    def __init__(self, script):
        self.script = script  # frame number -> event kind
        self.frame = 0
        self.speaking = False
        self.turn_open = False
        self.last_probability = 0.9

    async def process(self, frame):
        import time

        now = time.time()
        kind = self.script.get(self.frame)
        self.frame += 1
        if kind == "start":
            self.speaking = self.turn_open = True
            return [("speech_started", now)]
        if kind == "end":
            self.speaking = self.turn_open = False
            return [("pause", now, now - 0.2), ("turn_complete", now, "smart turn")]
        return []

    def take_pre_roll(self):
        return [bytes(FRAME_BYTES)]


class FakeSTT:
    def __init__(self, texts):
        self.texts = list(texts)

    async def transcribe(self, pcm):
        await asyncio.sleep(0.05)
        return self.texts.pop(0)


async def converse(script, frames, brain, stt_texts, canned="Let me check that for you."):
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
        for _ in range(frames):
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
    brain = FakeBrainClient(["Five repositories.", None], delay=1.0)
    script = {0: "start", 20: "end", 90: "start", 200: "end"}
    c, lines = await converse(script, 230, brain, ["Which repositories?", "And the branches?"])
    injected = index(lines, "note injected")
    second_turn_end = [i for i, line in enumerate(lines) if line.startswith("turn complete")][1]
    assert injected > second_turn_end
    note_line = next(line for line in lines if line.startswith("brain note"))
    assert index(lines, note_line) < second_turn_end  # it was ready earlier, and waited
    # Turn 2's own reply came first; the note after it finished.
    finished = [i for i, line in enumerate(lines) if line.startswith("talker finished speaking")]
    assert any(second_turn_end < i < injected for i in finished)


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
