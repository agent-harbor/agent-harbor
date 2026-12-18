# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""VCP-M1j's vcp_m1j_advance_modes: each `advance` mode over a scripted inbox of three
items (specs/Voice-Channel.md § Moving between items). auto opens the next item after
the advance time unless held ("wait"); command waits for the user's command; both does
either, and a command never waits for the advance time.

Doubles, and why: those of test_engine_review.py, whose call harness this reuses (the
fake talker over a real WebSocket, ScriptedDetector and FakeSTT, a scripted brain). An
item's decision is given to the conductor directly, as the existing auto-advance test
does: how a decision is reached is not under test here. The spec's 3 s is shortened
through the server's settings. Nothing is played and no microphone is opened.
"""

import asyncio
import time

from test_call_server import next_json
from test_engine_endpoint import prepare_frame
from test_engine_review import Call

ITEMS = [{"title": f"Item {n}", "brief": f"# Call brief: Item {n}\n", "summary": f"Summary {n}."} for n in (1, 2, 3)]


def three_items(advance):
    review = {"verdict_review": "at_end", "read_back": False, "advance": advance}
    return prepare_frame(kind="inbox", talker="minicpm", items=[dict(i) for i in ITEMS], arm="long",
                         order=[0, 1, 2], review=review)


def decide(c, turn):
    c.h.call_server.ring.conductor._decision({"decision": f"Option {turn}.", "turn": turn, "t": 0.0})


async def test_auto_opens_each_next_item_after_the_advance_time_and_ends_after_the_last():
    async with Call([], frame=three_items("auto")) as c:
        for n in (1, 2):
            decide(c, n)
            assert (await next_json(c.hub, "readback"))["text"] == f"Next, item {n + 1} of 3: Item {n + 1}."
            started = time.monotonic()
            assert (await next_json(c.hub, "item"))["n"] == n + 1
            assert time.monotonic() - started >= c.advance_secs * 0.8  # after the advance time, not at once
        decide(c, 3)
        assert await next_json(c.hub, "ended") == {"type": "ended", "reason": "agent_completed"}


async def test_auto_is_held_by_wait_within_the_advance_time():
    async with Call(["wait"], frame=three_items("auto")) as c:
        decide(c, 1)
        await next_json(c.hub, "readback")
        await c.say()  # "wait"
        await asyncio.sleep(c.advance_secs * 3)
        assert c.h.call_server.ring.item_idx == 0
        await c.hub.send_json({"type": "next"})  # the item then changes on a command
        assert (await next_json(c.hub, "item"))["n"] == 2


async def test_command_keeps_the_item_after_its_decision_until_the_user_moves_on():
    async with Call([], frame=three_items("command")) as c:
        decide(c, 1)
        done = await next_json(c.hub, "item_done", timeout=15)  # anti-vacuity: the decision ended the item
        assert done["reason"] == "decided"
        await asyncio.sleep(c.advance_secs * 3)
        assert c.h.call_server.ring.item_idx == 0
        assert not [t for t in c.h.call_server.ring.conductor.requests if t.get("kind") == "readback"]
        for n in (2, 3):
            started = time.monotonic()
            await c.hub.send_json({"type": "next"})
            assert (await next_json(c.hub, "item"))["n"] == n
            assert time.monotonic() - started < c.advance_secs  # a command opens it at once


async def test_both_opens_after_the_advance_time_or_at_once_on_a_command():
    async with Call([], frame=three_items("both"), advance_secs=3.0) as c:
        decide(c, 1)
        await next_json(c.hub, "readback")  # "Next, item 2 of 3: Item 2."
        started = time.monotonic()
        await c.hub.send_json({"type": "next"})  # within the 3 s: never waits for them
        assert (await next_json(c.hub, "item"))["n"] == 2
        assert time.monotonic() - started < 1.5
        decide(c, 2)
        assert (await next_json(c.hub, "readback"))["text"] == "Next, item 3 of 3: Item 3."
        started = time.monotonic()
        assert (await next_json(c.hub, "item", timeout=10))["n"] == 3  # no command: after the 3 s
        assert time.monotonic() - started >= 2.5  # the announcement's 3 s, less its own delivery
