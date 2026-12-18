# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""VCP-M2 (VUC-C5, VMC7), the call engine's side: specs/Voice-Channel.md
§ "Milestone VMC7 - Call Requests And Briefs" (approved 2026-11-21 by ZK).

VMC7's tests, as far as they are the engine's:
- a declined or unanswered request never opens capture: nothing the hub sends before
  the answer is heard, transcribed, kept or given to the thinking assistant;
- an accepted one opens a call whose prompts carry the brief: the talker's, the
  recognizer's and the thinking assistant's;
- a decision is recorded only after its read-back is confirmed: the talker's "So: ...
  OK?" makes no decision until the user says yes, and a "no" makes none.
Publishing, accepting, deferring and declining the request, and relaying the decision
to the conversation that raised the call, are the hub's and the Manager's (VCP-M2's
other parts); the verdict read back before a call request closes is
test_engine_single_read_back.py.

Doubles, and why (as in test_engine_endpoint.py, whose harness this reuses): the fake
talker over a real WebSocket for the GPU talker; ScriptedDetector and a FakeSTT that
records each request, for turn detection and recognition, which are not under test; a
scripted brain. Nothing is played and no microphone is opened.
"""

import asyncio
from pathlib import Path

import pytest

from brain_client import FakeBrainClient
from test_call_server import next_json
from test_engine_endpoint import EngineHarness, prepare_frame, speak, warmed
from test_realtime import Server


class BriefHarness(EngineHarness):
    """The engine harness, keeping the brief each call's parts were made with (the
    thinking assistant is started with it)."""

    def __init__(self, *a, **kw):
        super().__init__(*a, **kw)
        self.briefs = []

    async def parts(self, kind, brief, talker_choice):
        self.briefs.append(brief)
        return await super().parts(kind, brief, talker_choice)


def request(**over):
    return prepare_frame(kind="call_request", talker="minicpm", **over)


def kept_audio(root):
    return [p for p in Path(root).rglob("*.wav")]


@pytest.mark.parametrize("ending", [{"type": "hangup", "reason": "declined"}, None],
                         ids=["declined", "unanswered"])
async def test_a_declined_or_unanswered_request_never_opens_capture(tmp_path, ending):
    brain = FakeBrainClient([])
    async with Server("subset", canned="Hello.") as talker:
        talker.args.speed = 20.0
        async with EngineHarness(talker, stt_texts=["Too early."], script={5: "start", 30: "end"},
                                 brain=lambda: brain, records=tmp_path / "rec") as h:
            hub = await h.hub()
            await hub.send_json(request())
            await warmed(hub)
            await speak(hub, frames=80)  # a whole turn's worth, while it rings
            if ending is not None:
                await hub.send_json(ending)
            await hub.close()  # unanswered: the hub goes away
            await asyncio.sleep(1.0)
            assert h.call_server.ring is None  # the ring ended
            assert h.stt.prompts == []  # nothing was transcribed
            assert brain.requests == []  # nothing reached the thinking assistant
            assert kept_audio(tmp_path) == []  # nothing was kept
            # Anti-vacuity: the same frames after an answer are heard (below), so the
            # silence here is the ring's, not the harness's.


async def test_the_same_frames_after_the_answer_are_heard(tmp_path):
    """The control for the test above: answered, the same turn is transcribed."""
    async with Server("subset", canned="Hello.") as talker:
        talker.args.speed = 20.0
        async with EngineHarness(talker, stt_texts=["Heard."], script={5: "start", 30: "end"},
                                 records=tmp_path / "rec") as h:
            hub = await h.hub()
            await hub.send_json(request())
            await warmed(hub)
            await hub.send_json({"type": "answer"})
            await speak(hub, frames=80)
            transcript = await next_json(hub, "transcript")
            while transcript["role"] != "user":
                transcript = await next_json(hub, "transcript")
            assert transcript["text"] == "Heard." and len(h.stt.prompts) == 1
            await hub.send_json({"type": "hangup"})
            await hub.close()


async def test_an_accepted_request_opens_a_call_whose_prompts_carry_the_brief():
    frame = request(brief="# Call brief: Retry budget\n\nShould rc1 ship without retry-budget?\n",
                    summary="Ship rc1 now, or wait for retry-budget?", identifiers=["retry-budget", "rc1"])
    async with Server("subset", canned="Hello.") as talker:
        talker.args.speed = 20.0
        async with BriefHarness(talker, stt_texts=["Wait for it."], script={5: "start", 30: "end"}) as h:
            hub = await h.hub()
            await hub.send_json(frame)
            await warmed(hub)
            await hub.send_json({"type": "answer"})
            await speak(hub, frames=80)
            await asyncio.sleep(1.0)
            # The talker: the summary, as the call's first item.
            assert talker.sessions[0].items[0] == ("text", "system",
                                                  "[call brief] Ship rc1 now, or wait for retry-budget?")
            # The recognizer: the brief's identifiers.
            assert h.stt.prompts and all("retry-budget" in p and "rc1" in p for p in h.stt.prompts)
            # The thinking assistant: started with the brief.
            assert [b.markdown for b in h.briefs] == [frame["brief"]]
            await hub.send_json({"type": "hangup"})
            await hub.close()


@pytest.mark.parametrize("answers, decided", [
    (["Let's do B.", "No, not yet."], []),
    (["Let's do B.", "Let me think about it."], []),
    (["Let's do B.", "OK."], ["option B"]),
], ids=["no", "neither", "yes"])
async def test_a_decision_is_recorded_only_after_its_read_back_is_confirmed(answers, decided):
    """The talker reads the decision back ("So: option B. OK?"); only a yes records it, and
    neither a no nor an answer that is neither does."""
    script = {5: "start", 30: "end", 65: "start", 90: "end"}
    async with Server("subset", canned="So: option B. OK?") as talker:
        talker.args.speed = 20.0
        async with EngineHarness(talker, stt_texts=answers, script=script) as h:
            hub = await h.hub()
            await hub.send_json(request())
            await warmed(hub)
            await hub.send_json({"type": "answer"})
            for _ in answers:
                await speak(hub, frames=60)
                await asyncio.sleep(0.8)  # the talker's read-back is heard before the next turn
            await asyncio.sleep(1.0)
            assert [d["text"] for d in h.call_server.ring.conductor.decisions] == decided
            await hub.send_json({"type": "hangup"})
            await hub.close()
