# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Two ways an inbox call ends that no test reached: the spoken "end" command, and a
talker that goes away during the call.

- specs/Voice-Channel.md § Moving between items: "end" ("end", "stop the inbox",
  "that's all") is a command like the inbox voice mode toggle and Hang up. Spoken as the
  whole utterance, it ends the call as the user's request, and no further item opens.
  "End." and "Stop the inbox." are not the conversation's end phrases, so only the
  command ends the call with them. Words around it make it part of the conversation.
- § Persistent Voice Call Contract (`transport_lost`): a talker whose connection drops
  after the answer ends the call as transport_lost, and the hub is told.

Doubles, and why (as in test_engine_review.py, whose Call this reuses): test_realtime's
local Realtime-subset server for the talker, a scripted brain for the verdicts, and
ScriptedDetector and FakeSTT for turn detection and recognition, none of which is under
test here. Nothing is played and no microphone is opened.
"""

import asyncio
import json

import aiohttp
import pytest

from test_engine_review import Call


async def frames_until_ended(hub, timeout=10):
    """The frame types the hub gets until the call ends (audio skipped), and the end frame."""
    seen = []
    async with asyncio.timeout(timeout):
        while True:
            raw = await hub.receive()
            if raw.type != aiohttp.WSMsgType.TEXT:
                continue
            msg = json.loads(raw.data)
            seen.append(msg["type"])
            if msg["type"] == "ended":
                return seen, msg


@pytest.mark.parametrize("said", ["End.", "Stop the inbox.", "End the inbox, please."])
async def test_the_spoken_end_command_ends_the_inbox_call(said):
    async with Call([said]) as c:
        await c.say()
        seen, ended = await frames_until_ended(c.hub)
        assert ended["reason"] == "user_requested"
        assert "item" not in seen  # item 2 never opened


async def transcripts(hub, roles=("user", "assistant"), timeout=10):
    """The first transcript of each role, in whatever order they come; the call must not end."""
    got = {}
    async with asyncio.timeout(timeout):
        while set(roles) - set(got):
            raw = await hub.receive()
            if raw.type == aiohttp.WSMsgType.TEXT:
                msg = json.loads(raw.data)
                assert msg["type"] != "ended", msg
                if msg["type"] == "transcript":
                    got.setdefault(msg.get("role"), msg)
    return got


async def test_end_inside_a_sentence_is_part_of_the_conversation():
    async with Call(["End the meeting notes with option B."]) as c:
        await c.say()
        got = await transcripts(c.hub)  # the user's words, and the talker's answer to them
        assert got["user"]["text"] == "End the meeting notes with option B."
        conductor = c.h.call_server.ring.conductor
        assert conductor.end_turn is None and not conductor.closing and not conductor.ended
        await c.hub.send_json({"type": "hangup"})


async def test_a_talker_that_goes_away_mid_call_ends_it_as_transport_lost():
    async with Call([]) as c:
        c.talker.server.close()  # the talker's connections drop, as when its host goes away
        seen, ended = await frames_until_ended(c.hub)
        assert ended["reason"] == "transport_lost"
