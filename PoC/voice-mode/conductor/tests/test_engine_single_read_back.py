# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""A call request's or urgent call's verdict read back before the call closes.

specs/Voice-Read-Back.md § What Is Read Back, "When a call's verdict is read back"
(approved 2026-12-18 by ZK, q25): on a surface that reads verdicts back, an end phrase
makes the engine say it is noting the decision, write the verdict, read it back and
take the answer; the call closes after the answer and its undo window. Hang up ends
the call at once and leaves the verdict to confirm. Without read-back, an end phrase
ends the call as before and the verdict is written after it.

Doubles, and why (as in test_engine_review.py, whose harness pieces this reuses): the
fake talker over a real WebSocket for the GPU talker; ScriptedDetector and FakeSTT for
turn detection and recognition, which are not under test; a scripted brain for the
thinking assistant's verdict. The spec's 10 s undo is shortened through the server's
settings. Nothing is played and no microphone is opened.
"""

import asyncio
import json
import tempfile
from pathlib import Path

import call_mode
from test_call_server import next_json
from test_engine_endpoint import EngineHarness, prepare_frame, speak, warmed
from test_engine_review import VERDICT, Verdicts, script
from test_realtime import Server

READ_BACK = {"verdict_review": "at_end", "read_back": True, "advance": "command"}


class SingleCall:
    """An answered urgent call over the hub socket, with the user's words scripted."""

    def __init__(self, said, review=READ_BACK, undo_secs=0.5, verdict_secs=0.05):
        self.said, self.review, self.undo_secs, self.verdict_secs = said, review, undo_secs, verdict_secs
        self.seen = []  # every JSON frame the hub got from the answer on

    async def __aenter__(self):
        self.talker_cm = Server("subset", canned="Noted.")
        self.talker = await self.talker_cm.__aenter__()
        self.talker.args.speed = 20.0
        self.brain = Verdicts([VERDICT])
        self.brain.delay = self.verdict_secs
        self.tmpdir = tempfile.TemporaryDirectory()
        self.records = Path(self.tmpdir.name) / "rec"
        self.h = EngineHarness(self.talker, stt_texts=self.said, script=script(len(self.said)),
                               brain=lambda: self.brain, review_undo_secs=self.undo_secs, records=self.records)
        await self.h.__aenter__()
        self.hub = await self.h.hub()
        frame = prepare_frame(talker="minicpm")
        if self.review is not None:
            frame["review"] = self.review
        await self.hub.send_json(frame)
        await warmed(self.hub)
        await self.hub.send_json({"type": "answer"})
        return self

    async def say(self):
        await speak(self.hub)

    async def frames(self, until, timeout=15):
        """The hub's JSON frames up to and including the first of type `until`."""
        got = []
        async with asyncio.timeout(timeout):
            while True:
                msg = await self.hub.receive()
                if msg.type.name != "TEXT":
                    continue
                frame = json.loads(msg.data)
                got.append(frame)
                self.seen.append(frame)
                if frame.get("type") == until:
                    return got

    def call_json(self):
        return json.loads(next(self.records.rglob("call.json")).read_text())

    async def __aexit__(self, *exc):
        if not self.hub.closed:
            await self.hub.close()
        await self.h.__aexit__(*exc)
        await self.talker_cm.__aexit__(*exc)
        self.tmpdir.cleanup()


def of_type(frames, *types):
    return [f for f in frames if f.get("type") in types]


async def test_an_end_phrase_reads_the_verdict_back_before_the_call_closes():
    async with SingleCall(["That's all.", "Yes."]) as c:
        await c.say()  # the end phrase
        before = await c.frames("readback")
        assert before[-1] == {"type": "readback", "n": None, "text": "One moment: noting the decision."}
        assert not of_type(before, "ended")
        got = await c.frames("readback")
        verdict = of_type(got, "verdict")
        assert len(verdict) == 1 and (verdict[0]["n"], verdict[0]["state"]) == (None, "written")
        assert got[-1]["text"] == "On ship now or wait: Wait, option B. Confirm, change, or discard?"
        await c.say()  # "Yes."
        got = await c.frames("ended")
        assert {"type": "verdict_state", "n": None, "state": "confirmed"} in got
        assert {"type": "readback", "n": None, "text": "Done. Say undo to take it back."} in got
        assert got[-1] == {"type": "ended", "reason": "user_requested"}
        await asyncio.sleep(0.5)
        assert [f["text"] for f in of_type(c.seen, "readback")].count("One moment: noting the decision.") == 1
        # The verdict written in the call is the call's verdict: not asked again after it.
        await asyncio.sleep(0.5)
        assert len(c.brain.verdicts) == 1
        assert c.call_json()["verdict"]["status"] == "written"


async def test_undo_after_the_confirm_reads_the_verdict_back_again():
    async with SingleCall(["That's all.", "Yes.", "Undo.", "Discard it."], undo_secs=3.0) as c:
        await c.say()
        await c.frames("verdict")
        await c.frames("readback")  # the verdict read back
        await c.say()  # "Yes."
        done = await c.frames("readback")  # "Done. Say undo to take it back."
        assert done[-1]["text"] == "Done. Say undo to take it back."
        await c.say()  # "Undo."
        got = await c.frames("readback")  # the verdict, read back again
        states = [(f["n"], f["state"]) for f in of_type(got, "verdict_state")]
        assert states == [(None, "undone")] and got[-1]["text"].endswith("Confirm, change, or discard?")
        assert not of_type(got, "ended")


async def test_hang_up_during_the_read_back_ends_the_call_at_once_and_leaves_the_verdict_to_confirm():
    async with SingleCall(["That's all."]) as c:
        await c.say()
        await c.frames("verdict")
        await c.frames("readback")  # read back; no answer yet
        await c.hub.send_json({"type": "hangup", "reason": "user_requested"})
        got = await c.frames("ended", timeout=5)
        assert got[-1] == {"type": "ended", "reason": "user_requested"}
        assert not of_type(got, "verdict_state")
        await asyncio.sleep(0.5)
        assert len(c.brain.verdicts) == 1  # the one written in the call; nothing confirmed
        assert c.call_json()["verdict"]["status"] == "written"


async def test_without_read_back_an_end_phrase_ends_the_call_and_the_verdict_comes_after():
    for review in (None, dict(READ_BACK, read_back=False)):
        async with SingleCall(["That's all."], review=review) as c:
            await c.say()
            got = await c.frames("ended")
            assert got[-1] == {"type": "ended", "reason": "user_requested"}
            assert not of_type(got, "verdict", "readback")
            verdict = await next_json(c.hub, "verdict")
            assert (verdict["n"], verdict["state"]) == (None, "written")


async def test_a_surface_that_starts_reading_back_mid_call_gets_the_read_back():
    async with SingleCall(["That's all.", "Yes."], review=dict(READ_BACK, read_back=False)) as c:
        await c.hub.send_json({"type": "review", "read_back": True})
        await c.say()
        got = await c.frames("readback")
        assert got[-1]["text"] == "One moment: noting the decision."


async def test_the_end_phrase_grace_does_not_cut_a_slow_verdict_or_its_read_back(monkeypatch):
    """The end phrase's grace (the call ends if the talker's reply is never heard) does not
    end the call while its verdict is written and read back: a verdict slower than the
    grace is still read back and answered, and the close runs once."""
    # The grace passes while the verdict is still being written.
    monkeypatch.setattr(call_mode, "END_REPLY_GRACE_SECS", 2.0)
    async with SingleCall(["That's all.", "Yes."], verdict_secs=3.0) as c:
        await c.say()
        got = await c.frames("readback")  # "One moment: noting the decision."
        # The other way to the close (the talker's reply heard, or the grace) arriving while
        # the verdict is written: it must not start a second close.
        conductor = c.h.call_server.ring.conductor
        await conductor._close_after_end_phrase()
        got = await c.frames("verdict")
        assert not of_type(got, "ended")
        got = await c.frames("readback")
        assert got[-1]["text"].endswith("Confirm, change, or discard?") and not of_type(got, "ended")
        await c.say()  # "Yes."
        got = await c.frames("ended")
        assert {"type": "verdict_state", "n": None, "state": "confirmed"} in got
        await asyncio.sleep(0.5)
        assert [f["text"] for f in of_type(c.seen, "readback")].count("One moment: noting the decision.") == 1
        assert len(c.brain.verdicts) == 1
