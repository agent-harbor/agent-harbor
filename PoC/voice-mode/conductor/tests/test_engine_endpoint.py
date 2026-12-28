# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""VCP-1b, the conductor's side: the call engine endpoint the hub drives
(`GET /engine/calls/{call_id}`, a WebSocket per call, and `GET /engine/talkers`),
specs/Voice-Channel.md § Persistent Voice Call Contract, "The call engine of the
product's calls" (approved 2026-11-27, call-surfaces question 1, D2) and "The
prepared opening" (approved 2026-11-28, call-demo question 17, A). The frame set
is the one call-demo and call-surfaces agreed on 2026-11-27 and 2026-11-28
(call-demo-to-call-surfaces-2026-11-27.md, -28.md).

The hub owns staging, ringing and the surfaces: the engine gets the brief in
`prepare`, warms the talker and makes the opening while the call rings, starts
the call on `answer`, and sends the call's events and audio back on the same
socket. The labs page protocol (/call-demo/ws) is unchanged and sees none of it.

Doubles, and why (as in test_call_server.py, whose Harness this reuses): the
fake talker over a real WebSocket for the GPU talker; the cascade on
test_cascade's local stub services where the opening must really be prepared;
ScriptedDetector and FakeSTT for turn detection and recognition, which are not
under test; FakeBrainClient for the thinking assistant's verdict. The hub is a
real aiohttp WebSocket client. Nothing is played and no microphone is opened.
"""

import asyncio
import json
import stat

import pytest
from aiohttp import WSMsgType, WSServerHandshakeError

from audio_io import FRAME_BYTES
from test_call_server import CascadeHarness, Harness, next_json, wait_for
from test_conductor import FakeSTT
from test_realtime import Server

TOKEN = "engine-test-token-0123456789abcdef"


class PromptSTT(FakeSTT):
    """FakeSTT that takes the call's STT prompt, as the real STT client does, and keeps it:
    a brief with identifiers (prepare's) makes the conductor send one."""

    def __init__(self, texts):
        super().__init__(texts)
        self.prompts = []

    async def transcribe(self, pcm, prompt=None):
        self.prompts.append(prompt)
        return await super().transcribe(pcm)


def prepare_frame(**over):
    frame = {"type": "prepare", "kind": "urgent", "title": "Engine title", "situation": "Engine situation.",
             "why_now": "Engine why now.",
             "questions": [{"question": "A or B?", "options": ["A. a", "B. b"], "recommendation": "B"}],
             "brief": "# Call brief: Engine title\n", "summary": "Engine summary.",
             "identifiers": ["VCP-1b"], "terms": ["Call Brief"]}
    frame.update(over)
    return frame


class EngineHarness(Harness):
    """A call server with the engine endpoint on, and a hub that connects with the token."""

    def __init__(self, talker_server, token=TOKEN, **kw):
        super().__init__(talker_server, engine_token=token, **kw)
        self.stt = PromptSTT(self.stt_texts)

    async def parts(self, kind, brief, talker_choice):
        parts = await super().parts(kind, brief, talker_choice)
        parts.stt = self.stt
        return parts

    async def hub(self, call_id="hub-call-1", token=TOKEN):
        headers = {} if token is None else {"Authorization": f"Bearer {token}"}
        return await self.http.ws_connect(self.server.make_url(f"/engine/calls/{call_id}"), headers=headers)


class CascadeEngineHarness(CascadeHarness):
    def __init__(self, stubs, **kw):
        super().__init__(stubs, engine_token=TOKEN, **kw)

    hub = EngineHarness.hub


async def warmed(hub, timeout=10):
    """The warming frames until the call can be answered; the last one."""
    async with asyncio.timeout(timeout):
        while True:
            w = await next_json(hub, "warming")
            if w["state"] != "preparing":
                return w


async def speak(ws, frames=60):
    for _ in range(frames):
        await ws.send_bytes(bytes(FRAME_BYTES))
        await asyncio.sleep(0.01)


# -- access -------------------------------------------------------------------

async def test_without_a_token_configured_the_engine_is_off():
    async with Server("subset") as talker, Harness(talker) as h:
        resp = await h.http.get(h.server.make_url("/engine/talkers"))
        assert resp.status == 404
        with pytest.raises(WSServerHandshakeError) as e:
            await h.http.ws_connect(h.server.make_url("/engine/calls/c1"))
        assert e.value.status == 404


async def test_the_hub_must_present_the_token():
    async with Server("subset") as talker, EngineHarness(talker) as h:
        for headers in ({}, {"Authorization": "Bearer wrong"}, {"Authorization": TOKEN},
                        {"Authorization": f"Basic {TOKEN}"}):
            resp = await h.http.get(h.server.make_url("/engine/talkers"), headers=headers)
            assert resp.status == 401, headers
            assert resp.headers.get("WWW-Authenticate") == "Bearer"
            with pytest.raises(WSServerHandshakeError) as e:
                await h.http.ws_connect(h.server.make_url("/engine/calls/c1"), headers=headers)
            assert e.value.status == 401
        assert talker.sessions == []  # nothing was prepared


def test_the_token_is_compared_in_constant_time():
    """hmac.compare_digest, so the comparison's time doesn't tell how much of a guess was right."""
    import inspect

    import call_server

    assert "compare_digest" in inspect.getsource(call_server.CallServer._authorized)


async def test_a_call_id_that_cannot_name_a_record_is_refused():
    async with Server("subset") as talker, EngineHarness(talker) as h:
        for bad in ("..", ".hidden", "a b", "x" * 129):
            with pytest.raises(WSServerHandshakeError) as e:
                await h.hub(call_id=bad)
            assert e.value.status in (400, 404), bad


async def test_the_engine_lists_its_talkers_for_the_hub():
    async with Server("subset") as talker, EngineHarness(talker) as h:
        resp = await h.http.get(h.server.make_url("/engine/talkers"),
                                headers={"Authorization": f"Bearer {TOKEN}"})
        assert resp.status == 200
        talkers = await resp.json()
        assert talkers[0]["id"] == "cascade"  # the product's default (the operator after window 4b)
        assert {"id", "label"} <= set(talkers[0])
        assert "minicpm" in [t["id"] for t in talkers]


# -- a call -------------------------------------------------------------------

async def test_prepare_answer_hear_and_hang_up():
    """The opening arrives as audio, the events in order, hang-up ends it with client_closed."""
    async with Server("subset", canned="Let me check that.") as talker:
        talker.args.speed = 20.0
        async with EngineHarness(talker, stt_texts=["What failed?"], script={5: "start", 30: "end"}) as h:
            hub = await h.hub()
            await hub.send_json(prepare_frame(talker="minicpm"))
            first = await next_json(hub, "warming")
            assert first["state"] == "preparing" and first["talker"] == "minicpm" and first["opening"] == "none"
            assert (await warmed(hub))["state"] == "ready"
            # The prepare frame's summary is the talker's brief item.
            assert talker.sessions[0].items[0] == ("text", "system", "[call brief] Engine summary.")
            await hub.send_json({"type": "answer"})
            audio = []
            assert (await next_json(hub, "state", audio=audio))["state"] == "connected"
            opening = await next_json(hub, "transcript", audio=audio)
            assert opening["role"] == "assistant" and opening["kind"] == "opening"
            assert audio and all(len(f) == 960 for f in audio)  # 20 ms of 24 kHz PCM16
            await speak(hub)
            user = await _user_transcript(hub, 10)  # the reply may come before it (2026-11-29)
            assert user == {"type": "transcript", "role": "user", "turn": 1, "text": "What failed?"}
            assert "VCP-1b" in h.stt.prompts[0]  # prepare's identifiers are the call's STT prompt
            await hub.send_json({"type": "hangup"})
            assert (await next_json(hub, "ended")) == {"type": "ended", "reason": "client_closed"}
            assert h.call_server.ring is None
            assert h.call_server.calls[0]["call_id"] == "hub-call-1"
            await hub.close()


@pytest.mark.parametrize("frame, reason", [
    # The hub's hang-up for the user's Hang up (crates/ah-rest-server, the
    # engine contract's hangup{reason}); specs/REST-Service/API.md: the user
    # hangs up as `user_requested`. Found by call-surfaces, 2026-12-02.
    ({"type": "hangup", "reason": "user_requested"}, "user_requested"),
    ({"type": "hangup", "reason": "max_duration"}, "max_duration"),
    # No reason, or one that is not a call end reason: client_closed, as before.
    ({"type": "hangup"}, "client_closed"),
    ({"type": "hangup", "reason": "bored"}, "client_closed"),
    ({"type": "hangup", "reason": 7}, "client_closed"),
])
async def test_the_hubs_hangup_ends_the_call_with_its_reason(frame, reason):
    async with Server("subset", canned="Hello.") as talker:
        async with EngineHarness(talker) as h:
            hub = await h.hub()
            await hub.send_json(prepare_frame())
            await warmed(hub)
            await hub.send_json({"type": "answer"})
            assert (await next_json(hub, "state"))["state"] == "connected"
            await hub.send_json(frame)
            assert (await next_json(hub, "ended")) == {"type": "ended", "reason": reason}
            assert h.call_server.calls[0]["ended"] == reason
            await hub.close()


async def test_no_audio_is_taken_before_the_answer():
    async with Server("subset", canned="Hello.") as talker:
        talker.args.speed = 20.0
        async with EngineHarness(talker, stt_texts=["Too early."], script={5: "start", 30: "end"}) as h:
            hub = await h.hub()
            await hub.send_json(prepare_frame(talker="minicpm"))
            await warmed(hub)
            await speak(hub, frames=80)  # a whole turn's worth, before the answer
            await hub.send_json({"type": "answer"})
            await next_json(hub, "state")
            with pytest.raises(TimeoutError):
                await _user_transcript(hub, 1.5)
            await hub.send_json({"type": "hangup"})
            await hub.close()


async def _user_transcript(ws, timeout):
    async with asyncio.timeout(timeout):
        while True:
            m = await next_json(ws, "transcript", timeout=timeout)
            if m["role"] == "user":
                return m


async def test_the_opening_is_prepared_while_it_rings_and_plays_at_the_answer():
    """The prepared opening (question 17, A): warming reports the opening's state; the
    opening plays on answer without asking the model again; its timing says prepared."""
    from test_cascade import Stubs

    async with Stubs(sample=b"\x00\x40") as stubs, CascadeEngineHarness(stubs) as h:
        hub = await h.hub()
        await hub.send_json(prepare_frame())  # no talker: the engine's default, the cascade
        first = await next_json(hub, "warming")
        assert first["talker"] == "cascade" and first["opening"] == "preparing"
        async with asyncio.timeout(10):
            while True:
                w = await next_json(hub, "warming")
                if w.get("opening") == "ready":
                    break
        assert w["state"] == "ready" and w["opening_secs"] > 0
        asked = len(stubs.chat_bodies)
        await hub.send_json({"type": "answer"})
        timing = await next_json(hub, "timing")
        assert timing["what"] == "opening" and timing["prepared"] is True and timing["secs"] < 1.0
        assert len(stubs.chat_bodies) == asked
        await hub.send_json({"type": "hangup"})
        await hub.close()


async def test_the_engine_sends_the_verdict_when_it_is_written(tmp_path):
    from brain_client import FakeBrainClient

    async with Server("subset", canned="Shall we wait?") as talker:
        talker.args.speed = 20.0
        brain = lambda: FakeBrainClient([], verdict="# Verdict\n\nWait.\n")  # noqa: E731
        async with EngineHarness(talker, brain=brain, records=tmp_path / "rec") as h:
            hub = await h.hub()
            await hub.send_json(prepare_frame(talker="minicpm"))
            await warmed(hub)
            await hub.send_json({"type": "answer"})
            await next_json(hub, "transcript")
            await hub.send_json({"type": "hangup"})
            await next_json(hub, "ended")
            verdict = await next_json(hub, "verdict")
            # A verdict that states no confidence (a level) has none; not delegated, so not recorded as decided.
            assert verdict == {"type": "verdict", "n": None, "state": "written", "text": "# Verdict\n\nWait.\n",
                               "confidence": None, "delegated": False}
            assert (tmp_path / "rec" / "hub-call-1" / "verdict.md").exists()
            await hub.close()


async def until_done(hub, timeout=10):
    """The types of the frames the hub gets up to `done`, the last one (audio skipped)."""
    seen = []
    try:
        async with asyncio.timeout(timeout):
            while "done" not in seen:
                raw = await hub.receive()
                assert raw.type in (WSMsgType.TEXT, WSMsgType.BINARY), f"the socket closed after {seen}"
                if raw.type == WSMsgType.TEXT:
                    seen.append(raw.json()["type"])
    except TimeoutError:
        raise AssertionError(f"no done after {seen}") from None
    return seen


async def test_the_engine_says_done_once_its_verdict_is_answered(tmp_path):
    """The connection is kept for the answer, which goes into the call's record."""
    from brain_client import FakeBrainClient

    async with Server("subset", canned="Shall we wait?") as talker:
        talker.args.speed = 20.0
        brain = lambda: FakeBrainClient([], verdict="# Verdict\n\nWait.\n")  # noqa: E731
        async with EngineHarness(talker, brain=brain, records=tmp_path / "rec") as h:
            hub = await h.hub()
            await hub.send_json(prepare_frame(talker="minicpm"))
            await warmed(hub)
            await hub.send_json({"type": "answer"})
            await next_json(hub, "transcript")
            await hub.send_json({"type": "hangup"})
            await next_json(hub, "verdict")
            # Its verdict is written and its record closed; the verdict still waits.
            async with asyncio.timeout(5):
                while h.call_server.verdicts:
                    await asyncio.sleep(0.01)
            await hub.send_json({"type": "verdict_answer", "n": None, "action": "confirm"})
            assert await until_done(hub) == ["verdict_state", "done"], "done waits for the verdict's answer"
            answers = json.loads((tmp_path / "rec" / "hub-call-1" / "verdict-answers.json").read_text())
            assert [a["action"] for a in answers] == ["confirm"]
            await hub.close()


async def test_the_engine_says_done_after_a_verdict_it_could_not_write(tmp_path):
    from brain_client import FakeBrainClient

    async with Server("subset", canned="Shall we wait?") as talker:
        talker.args.speed = 20.0
        brain = lambda: FakeBrainClient([], verdict=RuntimeError("no assistant"))  # noqa: E731
        async with EngineHarness(talker, brain=brain, records=tmp_path / "rec") as h:
            hub = await h.hub()
            await hub.send_json(prepare_frame(talker="minicpm"))
            await warmed(hub)
            await hub.send_json({"type": "answer"})
            await next_json(hub, "transcript")
            await hub.send_json({"type": "hangup"})
            assert (await until_done(hub))[-3:] == ["ended", "verdict", "done"]
            await hub.close()


async def test_the_engine_says_done_after_a_call_without_a_verdict():
    async with Server("subset", canned="Hello.") as talker:
        talker.args.speed = 20.0
        async with EngineHarness(talker) as h:
            hub = await h.hub()
            await hub.send_json(prepare_frame(talker="minicpm"))
            await warmed(hub)
            await hub.send_json({"type": "answer"})
            await next_json(hub, "transcript")
            await hub.send_json({"type": "hangup"})
            assert (await until_done(hub))[-2:] == ["ended", "done"]
            await hub.close()


async def test_the_engine_says_done_when_the_hub_hangs_up_a_ring():
    async with Server("subset") as talker, EngineHarness(talker) as h:
        hub = await h.hub()
        await hub.send_json(prepare_frame(talker="minicpm"))
        await warmed(hub)
        await hub.send_json({"type": "hangup"})
        assert await until_done(hub) == ["done"]
        await hub.close()


async def test_a_call_refused_as_busy_is_closed():
    async with Server("subset") as talker, EngineHarness(talker) as h:
        hub = await h.hub()
        await hub.send_json(prepare_frame(talker="minicpm"))
        await warmed(hub)
        other = await h.hub(call_id="hub-call-2")
        await other.send_json(prepare_frame(talker="minicpm"))
        assert "busy" in (await next_json(other, "error"))["message"]
        # Refused as before, but still open: a ping would get an answer.
        await other.send_json({"type": "ping", "id": 1, "t": 0})
        after = await other.receive(timeout=5)
        assert after.type in (WSMsgType.CLOSE, WSMsgType.CLOSED), "a refused call's socket is closed"
        assert other.close_code == 1013
        assert h.call_server.ring.call_id == "hub-call-1", "the call in progress goes on"
        await hub.close()


DECIDED = ("# Verdict\n\n## Question\nShip or wait?\n\n## Decision\nWait, option B.\n\n"
           "## Confidence\nHigh: turns 2 and 4.\n")


async def test_the_verdict_carries_its_confidence_and_a_delegated_decision(tmp_path):
    """WCALL-AREQ5's review: the confidence with the turns it cites, and a decision the
    user delegated (prepare's "delegated") recorded as decided. The record keeps both."""
    from brain_client import FakeBrainClient

    async with Server("subset", canned="Shall we wait?") as talker:
        talker.args.speed = 20.0
        brain = lambda: FakeBrainClient([], verdict=DECIDED)  # noqa: E731
        async with EngineHarness(talker, brain=brain, records=tmp_path / "rec") as h:
            hub = await h.hub()
            await hub.send_json(prepare_frame(talker="minicpm", delegated=True))
            await warmed(hub)
            await hub.send_json({"type": "answer"})
            await next_json(hub, "transcript")
            await hub.send_json({"type": "hangup"})
            verdict = await next_json(hub, "verdict")
            assert verdict["state"] == "written" and verdict["text"] == DECIDED
            assert verdict["confidence"] == {"level": "high", "turns": [2, 4]}
            assert verdict["delegated"] is True
            call = tmp_path / "rec" / "hub-call-1" / "call.json"
            await wait_for(lambda: "verdict" in json.loads(call.read_text()), "call.json records the verdict")
            kept = json.loads(call.read_text())["verdict"]
            assert kept["confidence"] == {"level": "high", "turns": [2, 4]} and kept["delegated"] is True
            await hub.close()


async def test_an_inbox_items_delegation_follows_the_item_through_the_order(tmp_path):
    """Delegation is per item: the call's first item here is the frame's second, the delegated one."""
    from brain_client import FakeBrainClient

    async with Server("subset", canned="Item one.") as talker:
        talker.args.speed = 20.0
        brain = lambda: FakeBrainClient([], verdict=DECIDED)  # noqa: E731
        async with EngineHarness(talker, brain=brain, records=tmp_path / "rec") as h:
            hub = await h.hub()
            items = [{"title": f"Item {n}", "brief": f"# Call brief: Item {n}\n", "summary": f"Summary {n}.",
                      "delegated": n == 2} for n in (1, 2)]
            await hub.send_json(prepare_frame(kind="inbox", talker="minicpm", items=items, arm="long",
                                              order=[1, 0]))
            await warmed(hub)
            await hub.send_json({"type": "answer"})
            await next_json(hub, "item")
            await hub.send_json({"type": "hangup"})
            verdict = await next_json(hub, "verdict")
            assert verdict["n"] == 1 and verdict["delegated"] is True
            await hub.close()


async def test_a_record_may_keep_no_audio(tmp_path):
    async with Server("subset", canned="Noted.") as talker:
        talker.args.speed = 20.0
        async with EngineHarness(talker, stt_texts=["Hello?"], script={5: "start", 30: "end"},
                                 records=tmp_path / "rec") as h:
            hub = await h.hub()
            await hub.send_json(prepare_frame(talker="minicpm", record={"keep_audio": False}))
            await warmed(hub)
            await hub.send_json({"type": "answer"})
            await next_json(hub, "transcript")  # the opening
            await speak(hub)
            await _user_transcript(hub, 10)
            await hub.send_json({"type": "hangup"})
            await next_json(hub, "ended")
            await hub.close()
        call = tmp_path / "rec" / "hub-call-1"
        data = json.loads((call / "call.json").read_text())
        assert data["turn_audio"] == [] and not (call / "turns").exists()
        assert stat.S_IMODE(call.stat().st_mode) == 0o700


async def test_an_inbox_call_takes_its_items_from_prepare():
    async with Server("subset", canned="Item one.") as talker:
        talker.args.speed = 20.0
        async with EngineHarness(talker) as h:
            hub = await h.hub()
            items = [{"title": f"Item {n}", "brief": f"# Call brief: Item {n}\n", "summary": f"Summary {n}.",
                      "identifiers": [], "terms": []} for n in (1, 2)]
            await hub.send_json(prepare_frame(kind="inbox", talker="minicpm", items=items, arm="long",
                                              order=[1, 0]))
            await warmed(hub)
            assert talker.sessions[0].items[0] == ("text", "system", "[call brief] Summary 2.")
            await hub.send_json({"type": "answer"})
            item = await next_json(hub, "item")
            assert (item["n"], item["of"], item["title"]) == (1, 2, "Item 2")
            await hub.send_json({"type": "hangup"})
            await hub.close()


# The hub's exact prepare frame for a ring published without a talker summary
# (crates/ah-rest-server/src/voice_engine.rs, VoiceEngine::prepare), from
# call-surfaces, 2026-12-01. The summary is optional (specs/REST-Service/API.md,
# call requests); without one the talker is briefed with the whole brief.
HUB_FRAME = {"type": "prepare", "kind": "call_request", "title": "T", "situation": "S.",
             "why_now": None, "questions": ["Retry or hold?"], "summary": None, "identifiers": [],
             "record": {"keep_audio": False}, "brief": "# Call brief: T\n\nS.\n"}


async def test_the_hubs_prepare_without_a_summary_briefs_the_talker_with_the_brief():
    async with Server("subset", canned="ok") as talker:
        async with EngineHarness(talker) as h:
            hub = await h.hub()
            await hub.send_json(HUB_FRAME)
            assert (await warmed(hub))["state"] == "ready"
            assert talker.sessions[0].items[0] == ("text", "system", "[call brief] # Call brief: T\n\nS.")
            await hub.close()


async def test_an_empty_summary_also_falls_back_to_the_brief():
    async with Server("subset", canned="ok") as talker:
        async with EngineHarness(talker) as h:
            hub = await h.hub()
            await hub.send_json(prepare_frame(summary=""))
            await warmed(hub)
            assert talker.sessions[0].items[0] == ("text", "system", "[call brief] # Call brief: Engine title")
            await hub.close()


# -- what is refused, and endings -----------------------------------------------

@pytest.mark.parametrize("frame, says", [
    (prepare_frame(brief=""), "brief"),
    (prepare_frame(kind="later"), "kind"),
    (prepare_frame(talker="karaoke"), "talker must be one of"),
    (prepare_frame(kind="inbox"), "items"),
    (prepare_frame(kind="inbox", items=[{"title": "x"}]), "items"),
    (prepare_frame(kind="inbox", items=[{"title": "a", "brief": "b", "summary": "s"}], order=[3]), "order"),
    (prepare_frame(identifiers="VCP-1b"), "identifiers"),
    (prepare_frame(record={"keep_audio": "no"}), "keep_audio"),
    (prepare_frame(delegated="yes"), "delegated must be true or false"),
    (prepare_frame(kind="inbox", items=[{"title": "a", "brief": "b", "summary": "s", "delegated": 1}]),
     "items[0].delegated must be true or false"),
])
async def test_a_bad_prepare_is_refused_and_prepares_nothing(frame, says):
    async with Server("subset") as talker, EngineHarness(talker) as h:
        hub = await h.hub()
        await hub.send_json(frame)
        error = await next_json(hub, "error")
        assert says in error["message"]
        assert h.call_server.ring is None and talker.sessions == []
        await hub.close()


async def test_frames_out_of_order_are_refused():
    async with Server("subset") as talker, EngineHarness(talker) as h:
        hub = await h.hub()
        await hub.send_json({"type": "answer"})
        assert "prepare" in (await next_json(hub, "error"))["message"]
        await hub.send_str("not json")
        assert (await next_json(hub, "error"))["message"] == "not JSON"
        await hub.send_json(prepare_frame(talker="minicpm"))
        await warmed(hub)
        await hub.send_json(prepare_frame(talker="minicpm"))
        assert "already prepared" in (await next_json(hub, "error"))["message"]
        # The inbox commands (approved 2026-11-30 by ZK, call-surfaces q4) need an answered inbox call.
        await hub.send_json({"type": "next"})
        assert (await next_json(hub, "error"))["message"] == "next outside an inbox call"
        await hub.send_json({"type": "stage", "kind": "urgent"})
        assert "unknown message type" in (await next_json(hub, "error"))["message"]
        await hub.close()


async def test_one_call_at_a_time_across_the_engine_and_the_labs_page():
    async with Server("subset") as talker, EngineHarness(talker) as h:
        page = await h.page()
        hub = await h.hub()
        await hub.send_json(prepare_frame(talker="minicpm"))
        await warmed(hub)
        # The labs page saw nothing of the engine's call, and can't stage over it.
        await page.send_json({"type": "stage", "kind": "urgent", "talker": "minicpm"})
        error = await next_json(page, "error")
        assert "already" in error["message"]
        other = await h.hub(call_id="hub-call-2")
        await other.send_json(prepare_frame(talker="minicpm"))
        assert "busy" in (await next_json(other, "error"))["message"]
        await other.close()
        await hub.close()
        await page.close()


async def test_the_labs_page_sees_nothing_of_an_engine_call():
    async with Server("subset") as talker, EngineHarness(talker) as h:
        page = await h.page()
        hub = await h.hub()
        await hub.send_json(prepare_frame(talker="minicpm"))
        await warmed(hub)
        await hub.send_json({"type": "answer"})
        await next_json(hub, "state")
        await hub.send_json({"type": "hangup"})
        await next_json(hub, "ended")
        seen = []
        with pytest.raises(TimeoutError):
            async with asyncio.timeout(1.0):
                while True:
                    seen.append((await page.receive_json())["type"])
        assert not {"warming", "ring", "ring_ended", "state", "transcript", "ended"} & set(seen), seen
        await hub.close()
        await page.close()


async def test_the_hub_gone_before_the_answer_releases_the_talker():
    async with Server("subset") as talker, EngineHarness(talker) as h:
        hub = await h.hub()
        await hub.send_json(prepare_frame(talker="minicpm"))
        await warmed(hub)
        await hub.close()
        async with asyncio.timeout(5):
            while h.call_server.ring is not None or talker.sessions[0].ws.close_code is None:
                await asyncio.sleep(0.05)
        assert h.call_server.calls[0]["outcome"] == "hub_closed"


async def test_the_hub_gone_during_the_call_ends_it():
    async with Server("subset", canned="Hello.") as talker:
        talker.args.speed = 20.0
        async with EngineHarness(talker) as h:
            hub = await h.hub()
            await hub.send_json(prepare_frame(talker="minicpm"))
            await warmed(hub)
            await hub.send_json({"type": "answer"})
            await next_json(hub, "state")
            await hub.close()
            async with asyncio.timeout(5):
                while h.call_server.ring is not None:
                    await asyncio.sleep(0.05)
            assert h.call_server.calls[0]["ended"] == "client_closed"


async def test_ping_and_player_stats_pass_as_on_the_page(tmp_path):
    async with Server("subset", canned="Hello.") as talker:
        talker.args.speed = 20.0
        async with EngineHarness(talker, records=tmp_path / "rec") as h:
            hub = await h.hub()
            await hub.send_json(prepare_frame(talker="minicpm"))
            await warmed(hub)
            await hub.send_json({"type": "answer"})
            await next_json(hub, "state")
            await hub.send_json({"type": "ping", "id": 7, "t": 1.5})
            assert (await next_json(hub, "pong")) == {"type": "pong", "id": 7, "t": 1.5}
            await hub.send_json({"type": "player_stats", "player": {"underruns": 0}, "ws": {"rtt_ms": 3}})
            await hub.send_json({"type": "hangup"})
            await next_json(hub, "ended")
            await hub.close()
        data = json.loads((tmp_path / "rec" / "hub-call-1" / "call.json").read_text())
        assert data["audio"]["ws"] == {"rtt_ms": 3}  # the surface's connection, as the labs page's


async def test_a_shutdown_closes_the_hubs_socket_going_away():
    async with Server("subset") as talker:
        h = EngineHarness(talker)
        await h.__aenter__()
        try:
            hub = await h.hub()
            await hub.send_json(prepare_frame(talker="minicpm"))
            await warmed(hub)
            async with asyncio.timeout(10):
                closing = asyncio.create_task(h.server.close())
                msg = await hub.receive()
                while msg.type in (WSMsgType.TEXT, WSMsgType.BINARY):
                    msg = await hub.receive()
                await closing
            assert hub.close_code == 1001
        finally:
            await h.http.close()


@pytest.mark.parametrize("peer, path, allowed", [
    ("127.0.0.1", "/call-demo/ws", True),
    ("::1", "/call-demo/health", True),
    ("10.0.0.5", "/call-demo/ws", False),
    ("10.0.0.5", "/call-demo/ring", False),
    ("10.0.0.5", "/", False),
    ("10.0.0.5", "/engine/calls/c1", True),  # the engine has its own gate, the token
])
async def test_the_labs_endpoints_answer_on_the_loopback_only(peer, path, allowed):
    """The labs page protocol has no authentication: when the server listens wider for
    the hub, everything but /engine/ still answers only on the loopback."""
    from unittest import mock

    from aiohttp import web
    from aiohttp.test_utils import make_mocked_request

    from call_server import CallServer

    transport = mock.Mock()
    transport.get_extra_info.side_effect = lambda name, default=None: (peer, 1234) if name == "peername" else default
    request = make_mocked_request("GET", path, transport=transport)

    async def handler(_request):
        return web.Response(text="ok")

    server = CallServer(None, None, engine_token=TOKEN)
    if allowed:
        assert (await server._labs_loopback_only(request, handler)).text == "ok"
    else:
        with pytest.raises(web.HTTPForbidden):
            await server._labs_loopback_only(request, handler)
