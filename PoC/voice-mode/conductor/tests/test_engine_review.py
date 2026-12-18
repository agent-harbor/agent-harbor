# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""VCP-M1j, the engine's side: the verdict reviewed in the call, and the inbox
commands (call-demo-to-call-surfaces-2026-12-09-inbox-experiment-and-readback.md,
items 1-6, built on the operator's go of 2026-12-12).

- specs/Voice-Channel.md § The Inbox Voice Mode: "The verdict, by surface" and
  "Moving between items" (approved 2026-11-30 by ZK, call-surfaces q4);
- specs/Voice-Read-Back.md § What Is Read Back, "A call's verdict";
- the rules this implements, the operator's two answers of 2026-12-12 to call-demo's
  read-back questions (approved 2026-12-12 by ZK; agents a688de5a7, Voice-Channel.md §
  Moving between items): "back" to a confirmed verdict reopens the item, and a
  delegated verdict is read back once as "Recorded: …";
- Voice-Read-Back.md's wording of the delegated rule, approved 2026-12-16 by ZK
  (call-demo q21; voice-mgr's transcript m4:/Users/zahary/.claude/projects/-Users-zahary-ah-voice-campaign/b0fa0530-ffcd-4c80-9aad-f22e64105a39.jsonl,
  line 50916).

The hub sends `prepare` with `review` ({verdict_review, read_back, advance}).
With per_item, an item's verdict is written and sent when the item ends, before
the next opens. With read_back, the engine reads it back through the talker
(a `readback` event) and parses the user's spoken answer; each outcome is a
`verdict_state` frame. A hub's `verdict_answer` answers it from a screen. next,
back and skip come as frames or spoken.

Doubles, and why (as in test_engine_endpoint.py, whose harness this reuses): the
fake talker over a real WebSocket for the GPU talker; ScriptedDetector and
FakeSTT for turn detection and recognition, which are not under test; a
scripted brain for the thinking assistant's verdicts. The spec's 10 s undo and
3 s auto-advance are shortened through the server's settings, so a test does
not wait for them. Nothing is played and no microphone is opened.
"""

import asyncio
import json
import tempfile
from pathlib import Path

import pytest

from brain_client import FakeBrainClient
from test_call_server import next_json
from test_engine_endpoint import EngineHarness, prepare_frame, speak, warmed
from test_realtime import Server

VERDICT = ("# Verdict\n\n## Question\nShip now or wait?\n\n## Decision\nWait, option B.\n\n"
           "## Confidence\nHigh: turn 1.\n")
AMENDED = VERDICT.replace("Wait, option B.", "Ship now, option A.")


class Verdicts(FakeBrainClient):
    """A brain whose verdicts come in order (the last one repeats)."""

    def __init__(self, verdicts):
        super().__init__([], delay=0.05)
        self.texts = list(verdicts)

    async def verdict(self, transcript, decisions, timeout=120.0, open_items=(), item=None):
        self.verdict_reply = self.texts.pop(0) if len(self.texts) > 1 else self.texts[0]
        return await super().verdict(transcript, decisions, timeout, open_items, item)


def script(turns):
    """One user turn per `speak` (60 frames each)."""
    s = {}
    for i in range(turns):
        s[60 * i + 5], s[60 * i + 30] = "start", "end"
    return s


ITEMS = [{"title": f"Item {n}", "brief": f"# Call brief: Item {n}\n", "summary": f"Summary {n}."} for n in (1, 2)]


def inbox(review, **over):
    return prepare_frame(kind="inbox", talker="minicpm", items=[dict(i) for i in ITEMS], arm="long", order=[0, 1],
                         review=review, **over)


PER_ITEM = {"verdict_review": "per_item", "read_back": True, "advance": "command"}


class Call:
    """An answered inbox call over the hub socket, with the user's words scripted."""

    def __init__(self, said, verdicts=(VERDICT,), review=PER_ITEM, frame=None, tmp_path=None, undo_secs=0.5):
        self.said, self.verdicts, self.review, self.frame, self.tmp_path = said, verdicts, review, frame, tmp_path
        self.undo_secs = undo_secs

    async def __aenter__(self):
        self.talker_cm = Server("subset", canned="Noted.")
        self.talker = await self.talker_cm.__aenter__()
        self.talker.args.speed = 20.0
        self.brain = Verdicts(list(self.verdicts))
        # Verdicts are written into the call record, so every call keeps one.
        self.tmpdir = tempfile.TemporaryDirectory() if self.tmp_path is None else None
        root = Path(self.tmpdir.name) if self.tmpdir is not None else self.tmp_path
        kw = {"records": root / "rec"}
        self.h = EngineHarness(self.talker, stt_texts=self.said, script=script(len(self.said)),
                               brain=lambda: self.brain, review_undo_secs=self.undo_secs, auto_advance_secs=0.5, **kw)
        await self.h.__aenter__()
        self.hub = await self.h.hub()
        await self.hub.send_json(self.frame or inbox(self.review))
        await warmed(self.hub)
        await self.hub.send_json({"type": "answer"})
        first = await next_json(self.hub, "item")
        assert first["n"] == 1
        return self

    async def say(self):
        await speak(self.hub)

    async def __aexit__(self, *exc):
        if not self.hub.closed:
            await self.hub.close()
        await self.h.__aexit__(*exc)
        await self.talker_cm.__aexit__(*exc)
        if self.tmpdir is not None:
            self.tmpdir.cleanup()


async def test_without_review_an_inbox_call_behaves_as_before():
    """No `review`: no verdict before the end, nothing read back (the engine as it was)."""
    async with Call(["next"], frame=inbox(None)) as c:
        await c.say()
        item = await next_json(c.hub, "item")
        assert item["n"] == 2
        assert c.brain.verdicts == []


async def test_per_item_the_verdict_is_written_read_back_and_confirmed_before_the_next_item():
    async with Call(["next", "Yes."]) as c:
        await c.say()  # "next": item 1 ends
        verdict = await next_json(c.hub, "verdict")
        assert (verdict["n"], verdict["state"], verdict["text"]) == (1, "written", VERDICT)
        rb = await next_json(c.hub, "readback")
        assert rb["n"] == 1 and rb["text"] == "On ship now or wait: Wait, option B. Confirm, change, or discard?"
        # The talker is asked to say it word for word.
        await asyncio.sleep(0.2)
        assert any(rb["text"] in str(x) for x in c.talker.sessions[0].items)
        await c.say()  # "Yes."
        assert await next_json(c.hub, "verdict_state") == {"type": "verdict_state", "n": 1, "state": "confirmed"}
        item = await next_json(c.hub, "item")
        assert item["n"] == 2
        # The assistant was not asked about the read-back's answer as a turn of the call.
        assert all("Yes." not in str(r) for r in c.brain.requests)


async def test_undo_within_the_window_reverses_a_confirm_and_reads_it_back_again():
    # A spoken turn takes about 0.65 s here, so the window is longer than the others' 0.5 s.
    async with Call(["next", "Yes.", "undo", "discard"], undo_secs=3.0) as c:
        await c.say()
        await next_json(c.hub, "readback")
        await c.say()
        assert (await next_json(c.hub, "verdict_state"))["state"] == "confirmed"
        await c.say()  # "undo", within the (shortened) window
        assert (await next_json(c.hub, "verdict_state"))["state"] == "undone"
        await next_json(c.hub, "readback")
        await c.say()
        assert (await next_json(c.hub, "verdict_state"))["state"] == "discarded"


async def test_a_correction_amends_the_verdict_and_it_is_read_back_again():
    async with Call(["next", "Change it to option A.", "Yes."], verdicts=(VERDICT, AMENDED)) as c:
        await c.say()
        await next_json(c.hub, "readback")
        await c.say()
        amended = await next_json(c.hub, "verdict_state")
        assert (amended["state"], amended["text"]) == ("amended", AMENDED)
        # The assistant was asked for the verdict again, with the user's correction.
        assert "Change it to option A." in str(c.brain.verdicts[-1]["transcript"])
        rb = await next_json(c.hub, "readback")
        assert "Ship now, option A." in rb["text"]
        await c.say()
        assert (await next_json(c.hub, "verdict_state"))["state"] == "confirmed"


async def test_doubt_is_asked_about_and_never_confirms():
    async with Call(["next", "hmm", "Yes."]) as c:
        await c.say()
        await next_json(c.hub, "readback")
        await c.say()  # "hmm"
        again = await next_json(c.hub, "readback")
        assert again["n"] == 1 and again["text"].endswith("Confirm, change, or discard?")
        await c.say()
        assert (await next_json(c.hub, "verdict_state"))["state"] == "confirmed"


async def test_next_while_a_read_back_is_pending_is_asked_about():
    async with Call(["next", "next", "Yes."]) as c:
        await c.say()
        await next_json(c.hub, "readback")
        await c.say()  # "next" again, with the read-back unanswered
        asked = await next_json(c.hub, "readback")
        assert asked["text"] == "Confirm, change or discard this one first?"
        await c.say()
        assert (await next_json(c.hub, "verdict_state"))["state"] == "confirmed"
        assert (await next_json(c.hub, "item"))["n"] == 2


async def test_an_answer_from_a_screen_ends_the_pending_read_back():
    async with Call(["next"]) as c:
        await c.say()
        await next_json(c.hub, "readback")
        await c.hub.send_json({"type": "verdict_answer", "n": 1, "action": "confirm"})
        assert (await next_json(c.hub, "verdict_state"))["state"] == "confirmed"
        assert (await next_json(c.hub, "item"))["n"] == 2


async def test_a_delegated_verdict_is_read_back_once_as_recorded_with_no_question():
    items = [dict(i, delegated=True) for i in ITEMS]
    frame = prepare_frame(kind="inbox", talker="minicpm", items=items, arm="long", order=[0, 1], review=PER_ITEM)
    async with Call(["next"], frame=frame) as c:
        await c.say()
        verdict = await next_json(c.hub, "verdict")
        assert verdict["delegated"] is True
        rb = await next_json(c.hub, "readback")
        assert rb["text"] == "Recorded: Wait, option B. Say undo to take it back."
        assert (await next_json(c.hub, "item"))["n"] == 2  # no answer awaited after the window


async def test_skip_leaves_the_item_waiting_with_no_verdict(tmp_path):
    async with Call([], tmp_path=tmp_path) as c:
        await c.hub.send_json({"type": "skip"})
        done = await next_json(c.hub, "item_done")
        assert done["reason"] == "user_skip"
        assert (await next_json(c.hub, "item"))["n"] == 2
        await c.hub.send_json({"type": "hangup"})
        await next_json(c.hub, "ended")
        await asyncio.sleep(0.3)
        assert 1 not in [v["item"] for v in c.brain.verdicts]


async def test_the_spoken_skip_is_a_skip_not_a_next():
    async with Call(["Skip this one."]) as c:
        await c.say()
        assert (await next_json(c.hub, "item_done"))["reason"] == "user_skip"


async def test_back_to_a_confirmed_item_reopens_it_and_its_new_verdict_is_amended():
    async with Call(["next", "Yes.", "next", "Yes."], verdicts=(VERDICT, AMENDED)) as c:
        await c.say()
        await next_json(c.hub, "readback")
        await c.say()
        assert (await next_json(c.hub, "verdict_state"))["state"] == "confirmed"
        assert (await next_json(c.hub, "item"))["n"] == 2
        await c.hub.send_json({"type": "back"})
        assert (await next_json(c.hub, "item_done"))["reason"] == "user_back"
        assert (await next_json(c.hub, "item"))["n"] == 1
        await c.say()  # "next": item 1 ends again; item 2 had no verdict yet (back left it)
        amended = await next_json(c.hub, "verdict_state")
        assert (amended["n"], amended["state"], amended["text"]) == (1, "amended", AMENDED)
        # Reviewed as a change to the confirmed verdict (Voice-Channel.md, approved 2026-12-12 by ZK).
        rb = await next_json(c.hub, "readback")
        assert (rb["n"], rb["text"]) == (1, "Change the decision to ship now, option A?")


async def test_auto_advance_announces_the_next_item_and_wait_holds_it():
    review = {"verdict_review": "at_end", "read_back": False, "advance": "auto"}
    async with Call(["wait"], review=review) as c:
        c.h.call_server.ring.conductor._decision({"decision": "Option A.", "turn": 1, "t": 0.0})
        nxt = await next_json(c.hub, "readback")
        assert nxt["text"] == "Next, item 2 of 2: Item 2."
        await c.say()  # "wait", within the (shortened) 3 s
        await asyncio.sleep(1.0)
        assert c.h.call_server.ring.item_idx == 0


async def test_a_bad_review_is_refused():
    async with Server("subset") as talker, EngineHarness(talker) as h:
        hub = await h.hub()
        await hub.send_json(inbox({"advance": "fast"}))
        err = await next_json(hub, "error")
        assert err["message"] == "review.advance must be one of auto, command, both"
        await hub.close()


# -- fleet-review-2's post-hoc review of VCP-M1j (2026-12-17), mediums 1-3 ---------------

def record_file(root, name):
    """A file of the call's record (one call per test)."""
    found = list(Path(root).glob(f"rec/*/{name}"))
    return found[0].read_text() if found else None


async def confirm_then_reopen_item_1(c):
    """Item 1's verdict confirmed, item 2 opened, then "back" to item 1."""
    await c.say()  # "next"
    await next_json(c.hub, "readback")
    await c.say()  # "Yes."
    assert (await next_json(c.hub, "verdict_state"))["state"] == "confirmed"
    assert (await next_json(c.hub, "item"))["n"] == 2
    await c.hub.send_json({"type": "back"})
    assert (await next_json(c.hub, "item"))["n"] == 1


async def test_a_screen_answer_for_another_verdict_goes_to_that_verdict():
    """Medium 1: while verdict 2 is read back, Discard on card 1 discards verdict 1, and
    verdict 2's read-back still waits for its own answer."""
    async with Call(["next", "later", "next", "Yes."]) as c:
        await c.say()  # "next": item 1 ends
        await next_json(c.hub, "readback")
        await c.say()  # "later"
        assert await next_json(c.hub, "verdict_state") == {"type": "verdict_state", "n": 1, "state": "later"}
        assert (await next_json(c.hub, "item"))["n"] == 2
        await c.say()  # "next": item 2 ends
        assert (await next_json(c.hub, "readback"))["n"] == 2
        await c.hub.send_json({"type": "verdict_answer", "n": 1, "action": "discard"})
        assert await next_json(c.hub, "verdict_state") == {"type": "verdict_state", "n": 1, "state": "discarded"}
        assert c.h.call_server.ring.ledger.state(2) == "to_confirm"
        await c.say()  # "Yes.": verdict 2's own answer
        assert await next_json(c.hub, "verdict_state") == {"type": "verdict_state", "n": 2, "state": "confirmed"}


async def test_a_screen_answer_during_next_item_is_applied():
    """Medium 1: a screen answer while "Next, item k of N" is said is not dropped."""
    review = {"verdict_review": "per_item", "read_back": False, "advance": "auto"}
    async with Call([], review=review) as c:
        c.h.call_server.ring.conductor._decision({"decision": "Option A.", "turn": 1, "t": 0.0})
        assert (await next_json(c.hub, "verdict"))["n"] == 1
        assert (await next_json(c.hub, "readback"))["text"] == "Next, item 2 of 2: Item 2."
        await c.hub.send_json({"type": "verdict_answer", "n": 1, "action": "confirm"})
        assert await next_json(c.hub, "verdict_state") == {"type": "verdict_state", "n": 1, "state": "confirmed"}
        assert (await next_json(c.hub, "item"))["n"] == 2  # and the announced item still opens


async def test_a_discarded_revision_leaves_the_confirmed_verdict_standing(tmp_path):
    """Medium 2: after "back", discarding the new verdict tells the hub the confirmed one
    stands, and verdict-1.md keeps the confirmed text; undo brings the revision back."""
    async with Call(["next", "Yes.", "next", "discard", "undo"], verdicts=(VERDICT, AMENDED),
                    tmp_path=tmp_path, undo_secs=3.0) as c:
        await confirm_then_reopen_item_1(c)
        await c.say()  # "next": item 1 ends again, its new verdict is written
        assert (await next_json(c.hub, "verdict_state"))["state"] == "amended"
        await next_json(c.hub, "readback")
        # The confirmed verdict stands while the revision is reviewed.
        assert record_file(tmp_path, "verdict-1.md") == VERDICT
        assert record_file(tmp_path, "verdict-1.revision.md") == AMENDED
        await c.say()  # "discard"
        assert await next_json(c.hub, "verdict_state") == {"type": "verdict_state", "n": 1,
                                                          "state": "revision_discarded", "text": VERDICT}
        assert c.h.call_server.ring.ledger.state(1) == "confirmed"
        assert record_file(tmp_path, "verdict-1.md") == VERDICT
        assert record_file(tmp_path, "verdict-1.revision.md") is None
        await next_json(c.hub, "readback")  # "Done. Say undo to take it back."
        await c.say()  # "undo"
        assert await next_json(c.hub, "verdict_state") == {"type": "verdict_state", "n": 1, "state": "undone",
                                                          "text": AMENDED}
        assert c.h.call_server.ring.ledger.text(1) == AMENDED
        assert record_file(tmp_path, "verdict-1.revision.md") == AMENDED


async def test_skip_after_back_keeps_the_confirmed_verdict(tmp_path):
    """Medium 3: "back", then skip: the item's confirmed verdict is still its verdict."""
    async with Call(["next", "Yes."], verdicts=(VERDICT, AMENDED), tmp_path=tmp_path) as c:
        await confirm_then_reopen_item_1(c)
        await c.hub.send_json({"type": "skip"})
        assert (await next_json(c.hub, "item"))["n"] == 2
        await c.hub.send_json({"type": "hangup"})
        await next_json(c.hub, "ended")
        await asyncio.sleep(0.5)
        assert [v["item"] for v in c.brain.verdicts].count(1) == 1
        assert record_file(tmp_path, "verdict-1.md") == VERDICT
        verdicts = json.loads(record_file(tmp_path, "call.json"))["verdicts"]
        assert [v["item"] for v in verdicts if v.get("status") == "written"].count(1) == 1


async def test_hang_up_after_back_writes_no_unconfirmed_verdict_over_the_confirmed_one(tmp_path):
    """Medium 3: "back", then hang up: the new verdict is written as a revision beside the
    confirmed one, which stands."""
    async with Call(["next", "Yes."], verdicts=(VERDICT, AMENDED), tmp_path=tmp_path) as c:
        await confirm_then_reopen_item_1(c)
        await c.hub.send_json({"type": "hangup"})
        await next_json(c.hub, "ended")
        await asyncio.sleep(0.5)
        assert record_file(tmp_path, "verdict-1.md") == VERDICT
        assert record_file(tmp_path, "verdict-1.revision.md") == AMENDED
        verdicts = json.loads(record_file(tmp_path, "call.json"))["verdicts"]
        ones = [v for v in verdicts if v.get("item") == 1]
        assert len(ones) == 1 and ones[0]["revision"] == "verdict-1.revision.md"


# -- fleet-review-2's re-review of call-demo-review-fixes, and its lows ---------------

LOW_AMENDED = AMENDED.replace("High: turn 1.", "Low: turn 1.")


async def test_a_discarded_revision_leaves_the_standing_verdicts_fields_in_the_record(tmp_path):
    """call.json's outcome for the item is the standing verdict's, not the rejected one's."""
    async with Call(["next", "Yes.", "next", "discard"], verdicts=(VERDICT, LOW_AMENDED), tmp_path=tmp_path) as c:
        await confirm_then_reopen_item_1(c)
        await c.say()  # "next": the revision is written
        assert (await next_json(c.hub, "verdict_state"))["confidence"]["level"] == "low"
        await next_json(c.hub, "readback")
        await c.say()  # "discard"
        assert (await next_json(c.hub, "verdict_state"))["state"] == "revision_discarded"
        assert (await next_json(c.hub, "item"))["n"] == 2  # after the (0.5 s) undo window
        await c.hub.send_json({"type": "hangup"})
        await next_json(c.hub, "ended")
        await asyncio.sleep(0.5)
        one = [v for v in json.loads(record_file(tmp_path, "call.json"))["verdicts"] if v["item"] == 1]
        assert one[0]["confidence"]["level"] == "high" and "revision" not in one[0]


async def test_back_on_the_first_item_says_so_and_stays():
    """fleet-review-2, low 7: there is no item before the first; it is not restarted.
    (Without review, so "next" opens item 2 at once.)"""
    async with Call([], frame=inbox(None)) as c:
        await c.hub.send_json({"type": "back"})
        assert (await next_json(c.hub, "readback"))["text"] == "This is the first item."
        assert c.h.call_server.ring.item_idx == 0 and len(c.h.call_server.ring.item_info) == 1
        await c.hub.send_json({"type": "next"})  # the item goes on, so the commands still work
        assert (await next_json(c.hub, "item"))["n"] == 2


async def test_spoken_answers_are_kept_in_the_record(tmp_path):
    """fleet-review-2, low 8: a spoken confirm is in verdict-answers.json, as a screen's is."""
    async with Call(["next", "Yes."], tmp_path=tmp_path) as c:
        await c.say()
        await next_json(c.hub, "readback")
        await c.say()  # "Yes."
        assert (await next_json(c.hub, "verdict_state"))["state"] == "confirmed"
        await asyncio.sleep(0.2)
        answers = json.loads(record_file(tmp_path, "verdict-answers.json"))
        assert [(a["n"], a["action"], a["source"]) for a in answers] == [(1, "confirm", "voice")]


@pytest.mark.parametrize("action", ["discard", "later"])
async def test_a_screen_answer_to_a_delegated_verdict_after_its_undo_acts_on_it(tmp_path, action):
    """fleet-review-2's re-review, low 9: a delegated verdict "back" never reopened has no
    revision. A screen discard after its undo window is a plain discard, not
    revision_discarded, and "later" writes no copy of it as verdict-1.revision.md."""
    items = [dict(i, delegated=True) for i in ITEMS]
    frame = prepare_frame(kind="inbox", talker="minicpm", items=items, arm="long", order=[0, 1], review=PER_ITEM)
    async with Call(["next"], frame=frame, tmp_path=tmp_path) as c:
        await c.say()
        assert (await next_json(c.hub, "verdict"))["delegated"] is True
        await next_json(c.hub, "readback")  # "Recorded: ..."
        assert (await next_json(c.hub, "item"))["n"] == 2  # the undo window is over
        await c.hub.send_json({"type": "verdict_answer", "n": 1, "action": action})
        state = "discarded" if action == "discard" else "later"
        assert await next_json(c.hub, "verdict_state") == {"type": "verdict_state", "n": 1, "state": state}
        await c.hub.send_json({"type": "hangup"})
        await next_json(c.hub, "ended")
        await asyncio.sleep(0.5)
        assert record_file(tmp_path, "verdict-1.md") == VERDICT
        assert record_file(tmp_path, "verdict-1.revision.md") is None
        one = [v for v in json.loads(record_file(tmp_path, "call.json"))["verdicts"] if v["item"] == 1]
        assert len(one) == 1 and "revision" not in one[0]
