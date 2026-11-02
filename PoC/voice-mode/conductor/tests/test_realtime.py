# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The Realtime client (both dialects) against fake_talker.py, in-process.

Doubles, and why each is justified:
- fake_talker.py stands in for the GPU talker (MiniCPM-o on gpu-server-002)
  and for OpenAI's Realtime API. What is under test is RealtimeTalker's side
  of the protocol: the events it sends, how it maps the server's events, text
  injection, cancel and the x_prefill session option. The fake speaks the same
  protocol over a real WebSocket on 127.0.0.1, so the client's framing, JSON
  and connection handling run for real; only the model behind it is canned.
  The real servers need a GPU or an API key and answer nondeterministically.
  They are covered by talker/test_client.py (run.sh test) against
  gpu-server-002 and by test_live_cloud.py when keys are present.
"""

import argparse
import asyncio
import json

import numpy as np
import pytest

import fake_talker
from talkers import RealtimeTalker, openai_talker


class Server:
    def __init__(self, dialect, canned="Let me check that for you."):
        self.args = argparse.Namespace(dialect=dialect, canned=canned, speed=50.0, first_audio_delay=0.0)
        self.sessions = []

    async def __aenter__(self):
        from websockets.asyncio.server import serve

        async def handler(ws):
            session = fake_talker.Session(ws, self.args, None)
            self.sessions.append(session)
            await session.run()

        self.server = await serve(handler, "127.0.0.1", 0, max_size=None)
        self.url = f"ws://127.0.0.1:{self.server.sockets[0].getsockname()[1]}"
        return self

    async def __aexit__(self, *exc):
        self.server.close()
        await self.server.wait_closed()


async def until(talker, kind, timeout=20):
    seen = []
    async with asyncio.timeout(timeout):
        async for ev in talker.events():
            seen.append(ev)
            if ev.kind == kind:
                return ev, seen
    raise AssertionError(f"no {kind}: {[e.kind for e in seen]}")


SPEECH = (np.sin(np.arange(16000) / 16000 * 2 * np.pi * 200) * 8000).astype(np.int16)


async def one_turn(talker):
    await talker.begin_user_audio()
    for i in range(0, len(SPEECH), 320):
        await talker.append(SPEECH[i:i + 320].tobytes())
    await talker.commit_and_respond()
    done, seen = await until(talker, "response_done")
    return done, seen


@pytest.mark.parametrize("dialect", ["subset", "ga"])
async def test_turn_reply_and_side_channel(dialect):
    async with Server(dialect) as server:
        if dialect == "ga":
            talker = openai_talker("be brief", url=server.url)
        else:
            talker = RealtimeTalker(server.url, instructions="be brief")
        await talker.connect()
        assert server.sessions[0].session["instructions"] == "be brief"
        if dialect == "ga":
            assert server.sessions[0].session["type"] == "realtime"
            assert server.sessions[0].session["audio"]["input"]["turn_detection"] is None
        else:
            assert server.sessions[0].session["turn_detection"] is None
        done, seen = await one_turn(talker)
        kinds = [e.kind for e in seen]
        assert "response_started" in kinds and "audio" in kinds and "transcript" in kinds
        rid = next(e.response_id for e in seen if e.kind == "response_started")
        assert done.response_id == rid and done.status == "completed"
        text = "".join(e.text for e in seen if e.kind == "transcript")
        assert text == "Let me check that for you."
        audio = b"".join(e.audio for e in seen if e.kind == "audio")
        assert len(audio) > 24000  # about a second of 24 kHz PCM16
        # 1 s of 16 kHz went in; the server got it at 24 kHz.
        user_audio = server.sessions[0].items[0][1]
        assert abs(len(user_audio) / 2 / 24000 - 1.0) < 0.05
        await talker.close()


async def test_note_injection_is_relayed():
    async with Server("subset") as server:
        talker = RealtimeTalker(server.url, instructions="x")
        await talker.connect()
        await talker.inject_text("[from the agent] There are five repositories.\n(Tell the user.)", role="system")
        done, seen = await until(talker, "response_done")
        text = "".join(e.text for e in seen if e.kind == "transcript")
        assert text == "Okay, I found it. There are five repositories."
        assert server.sessions[0].items[0][:2] == ("text", "system")
        await talker.close()


async def test_cancel_mid_response():
    async with Server("subset") as server:
        server.args.speed = 1.0  # real time, so there is time to cancel
        talker = RealtimeTalker(server.url, instructions="x", truncate=True)
        await talker.connect()
        await talker.inject_text("tell me a long story", role="user")
        started, _ = await until(talker, "audio")
        await talker.cancel(response_id=started.response_id, item_id=started.item_id, audio_end_ms=300)
        done, seen = await until(talker, "response_done", timeout=5)
        assert done.status == "cancelled"
        assert not any(e.kind == "error" for e in seen)
        await talker.close()


async def test_second_response_create_while_active_is_an_error():
    async with Server("subset") as server:
        server.args.speed = 1.0
        talker = RealtimeTalker(server.url, instructions="x")
        await talker.connect()
        await talker.inject_text("tell me a long story", role="user")
        await until(talker, "response_started")
        await talker.inject_text("and another", role="user")
        error, _ = await until(talker, "error")
        assert "active response" in error.text
        await talker.close()


async def test_prefill_option_and_unknown_events_pass_through():
    async with Server("subset") as server:
        talker = RealtimeTalker(server.url, instructions="x", prefill="incremental")
        await talker.connect()
        assert talker.prefill_echo == "incremental"  # the fake echoes the session it was given
        assert server.sessions[0].session.get("x_prefill") == "incremental"
        await talker.begin_user_audio()
        await talker.append(SPEECH[:3200].tobytes())
        await talker.commit_and_respond(respond=False)
        timing, seen = await until(talker, "timing")
        assert timing.data["stage"] == "commit_prefill" and timing.item_id
        kinds = [e.kind for e in seen]
        assert "committed" in kinds and "other" in kinds  # input_audio_buffer.cleared passes through
        await talker.close()
    # Only our own dialect gets x_prefill.
    ga = RealtimeTalker("ws://x", instructions="x", dialect="ga", prefill="incremental")
    assert "x_prefill" not in json.dumps(ga.session_update())
