# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Two failures that no test reached: a call whose talker cannot start, and a turn the
cascade's speech service cannot transcribe.

- specs/Voice-Channel.md § Persistent Voice Call Contract (`transport_lost`; the engine's
  warming state): when the call's talker cannot be made, the ring's warming says it
  failed, and an answer is told the call could not start and ends as transport_lost. The
  call's record says so, and the engine is free for the next call.
- § Realtime-Subset Talker Protocol, as the cascade meets it: a turn the speech service
  fails on is the talker's error, and the turn is empty. The model is not asked to answer
  nothing, and the next turn is heard and answered as usual.

Doubles, and why (as in test_engine_reset_opening.py and test_cascade.py): test_cascade's
local stub STT, chat and TTS services, which can fail on cue, so the cascade really calls
them; for the engine, a parts factory that fails, standing in for a talker host that does
not answer. Nothing is played and no microphone is opened.
"""

from test_call_server import next_json
from test_cascade import Stubs, collect
from test_engine_endpoint import CascadeEngineHarness, prepare_frame, warmed


class Unstartable(CascadeEngineHarness):
    """The cascade harness whose first `failures` talkers cannot be made."""

    def __init__(self, stubs, failures=1, **kw):
        super().__init__(stubs, **kw)
        self.failures = failures

    async def parts(self, kind, brief, talker_choice):
        if self.failures > 0:
            self.failures -= 1
            raise ConnectionError("the talker host did not answer")
        return await super().parts(kind, brief, talker_choice)


async def test_a_call_whose_talker_cannot_start_ends_as_transport_lost_and_the_engine_is_free():
    async with Stubs(sample=b"\x00\x40") as stubs, Unstartable(stubs) as h:
        hub = await h.hub()
        await hub.send_json(prepare_frame(talker=None))
        warming = await warmed(hub)
        assert warming["state"] == "failed" and "did not answer" in warming["error"]
        await hub.send_json({"type": "answer"})
        error = await next_json(hub, "error")
        assert error["message"].startswith("the call could not start") and "did not answer" in error["message"]
        assert (await next_json(hub, "ended"))["reason"] == "transport_lost"
        record = h.call_server.calls[-1]
        assert record["ended"] == "transport_lost" and "did not answer" in record["error"]
        assert h.call_server.ring is None
        await hub.close()
        # The next call is prepared and answered as usual.
        hub = await h.hub()
        await hub.send_json(prepare_frame(talker=None))
        assert (await warmed(hub))["state"] == "ready"
        await hub.send_json({"type": "answer"})
        assert (await next_json(hub, "timing"))["what"] == "opening"
        await hub.send_json({"type": "hangup"})
        await hub.close()


async def test_a_turn_the_speech_service_fails_on_is_the_talkers_error_and_the_next_turn_is_answered():
    async with Stubs(stt_failures=1) as s:
        t = s.talker
        await t.begin_user_audio()
        await t.append(b"\0\0" * 16000)
        await t.commit_and_respond()
        seen = await collect(t)
        errors = [e for e in seen if e.kind == "error"]
        assert len(errors) == 1 and errors[0].text.startswith("STT failed")
        assert not any(e.kind == "user_transcript" for e in seen)
        assert s.chat_bodies == [] and not any(e.kind == "audio" for e in seen)  # nothing asked, nothing said
        assert seen[-1].kind == "response_done" and seen[-1].status == "completed"
        # The next turn is heard and answered.
        await t.begin_user_audio()
        await t.append(b"\0\0" * 16000)
        await t.commit_and_respond()
        seen = await collect(t)
        assert any(e.kind == "user_transcript" and e.text == s.heard for e in seen)
        assert len(s.chat_bodies) == 1 and s.chat_bodies[0]["messages"][-1]["content"] == s.heard
        assert any(e.kind == "audio" for e in seen)
