# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""A talker prepared ahead and then not used is closed, whatever stage its preparation
reached: specs/Voice-Channel.md § Persistent Voice Call Contract ("The prepared opening",
and § Moving between items). A prepared talker holds a talker session (for a
speech-to-speech talker, a GPU executor's model session) until it is closed.

- The reset arm prepares the next item's talker while an item is discussed. When the
  user goes back instead, that preparation is not used: its talker is closed, both when
  it was ready and when it was still warming.
- A ring that ends unanswered while its talker is still warming closes that talker.
- When the call ends, every talker it made is closed.
- When the next item's talker cannot start, the hub is told and the call ends as
  transport_lost (the call cannot go on without a talker); nothing stays open.

Doubles, and why (as in test_engine_reset_opening.py, whose harness this extends): the
cascade on test_cascade's local stubs (STT, chat and TTS servers) for the talkers, so a
preparation really connects and warms; ScriptedDetector and FakeSTT for turn detection
and recognition, which are not under test. The harness records each talker it makes and
whether it was closed; one talker's warm-up can be held, to stop a preparation in the
middle. Nothing is played and no microphone is opened.
"""

import asyncio

from test_call_server import next_json
from test_engine_endpoint import CascadeEngineHarness, prepare_frame, warmed
from test_engine_item_brief import items


class Recording(CascadeEngineHarness):
    """The cascade harness, recording each talker and its close; `hold` names the
    factory call (1-based) whose talker's warm-up waits until cancelled, and `fail` the
    one that fails (a talker that cannot connect)."""

    def __init__(self, stubs, hold=None, fail=None, **kw):
        super().__init__(stubs, **kw)
        self.made, self.closed, self.hold, self.holding = [], set(), hold, asyncio.Event()
        self.fail, self.asked = fail, 0

    async def parts(self, kind, brief, talker_choice):
        self.asked += 1
        if self.asked == self.fail:
            raise ConnectionError("the talker did not answer")
        parts = await super().parts(kind, brief, talker_choice)
        talker, n = parts.talker, len(self.made) + 1
        self.made.append(talker)
        close = talker.close

        async def recorded_close():
            self.closed.add(n)
            await close()

        talker.close = recorded_close
        if n == self.hold:
            async def held_warm():
                self.holding.set()
                await asyncio.Event().wait()  # until the preparation is cancelled

            talker.warm = held_warm
        return parts

    def open_talkers(self):
        return [n for n in range(1, len(self.made) + 1) if n not in self.closed]


async def until(cond, timeout=10, what=lambda: ""):
    try:
        async with asyncio.timeout(timeout):
            while not cond():
                await asyncio.sleep(0.05)
    except TimeoutError:
        raise AssertionError(f"timed out waiting; {what()}") from None


async def all_closed(h):
    await until(lambda: h.open_talkers() == [], what=lambda: f"open talkers {h.open_talkers()} of {len(h.made)}")


def reset_inbox(n=3):
    return prepare_frame(kind="inbox", talker=None, items=items(n), arm="reset", order=list(range(n)))


async def item(hub):
    return (await next_json(hub, "item"))["n"]


async def test_going_back_closes_the_next_items_talker_prepared_ahead():
    from test_cascade import Stubs

    async with Stubs(sample=b"\x00\x40") as stubs, Recording(stubs) as h:
        hub = await h.hub()
        await hub.send_json(reset_inbox())
        await warmed(hub)
        await hub.send_json({"type": "answer"})
        assert await item(hub) == 1
        ring = h.call_server.ring
        await until(lambda: len(h.made) == 2 and ring.next_prepared is not None and ring.next_prepared.done())
        await hub.send_json({"type": "next"})
        assert await item(hub) == 2
        await until(lambda: len(h.made) == 3 and ring.next_prepared is not None and ring.next_prepared.done())
        await hub.send_json({"type": "back"})
        assert await item(hub) == 1
        # Item 3's talker, ready and unused, is closed; so are items 1 and 2's.
        await until(lambda: {1, 2, 3} <= h.closed)
        await hub.send_json({"type": "hangup"})
        await all_closed(h)
        await hub.close()


async def test_going_back_closes_a_talker_still_warming_for_the_next_item():
    from test_cascade import Stubs

    async with Stubs(sample=b"\x00\x40") as stubs, Recording(stubs, hold=3) as h:
        hub = await h.hub()
        await hub.send_json(reset_inbox())
        await warmed(hub)
        await hub.send_json({"type": "answer"})
        assert await item(hub) == 1
        ring = h.call_server.ring
        await until(lambda: len(h.made) == 2 and ring.next_prepared is not None and ring.next_prepared.done())
        await hub.send_json({"type": "next"})
        assert await item(hub) == 2
        await asyncio.wait_for(h.holding.wait(), 10)  # item 3's talker is connected and warming
        await hub.send_json({"type": "back"})
        assert await item(hub) == 1
        await until(lambda: 3 in h.closed, what=lambda: f"closed {sorted(h.closed)} of {len(h.made)}")
        await hub.send_json({"type": "hangup"})
        await all_closed(h)
        await hub.close()


async def test_a_ring_that_ends_while_its_talker_warms_closes_it():
    from test_cascade import Stubs

    async with Stubs(sample=b"\x00\x40") as stubs, Recording(stubs, hold=1) as h:
        hub = await h.hub()
        await hub.send_json(reset_inbox())
        await asyncio.wait_for(h.holding.wait(), 10)
        await hub.send_json({"type": "hangup"})
        await all_closed(h)
        await hub.close()


async def test_when_the_next_items_talker_cannot_start_the_call_ends_as_transport_lost():
    from test_cascade import Stubs

    async with Stubs(sample=b"\x00\x40") as stubs, Recording(stubs, fail=2) as h:
        hub = await h.hub()
        await hub.send_json(reset_inbox())
        await warmed(hub)
        await hub.send_json({"type": "answer"})
        assert await item(hub) == 1
        ring = h.call_server.ring
        await until(lambda: h.asked == 2 and ring.next_prepared is not None and ring.next_prepared.done())
        await hub.send_json({"type": "next"})
        error = await next_json(hub, "error")
        assert error["message"].startswith("the next item could not start") and "did not answer" in error["message"]
        assert (await next_json(hub, "ended"))["reason"] == "transport_lost"
        await all_closed(h)
        await hub.close()
