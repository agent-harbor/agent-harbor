# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The hub's `item_brief` frame: a later brief for an inbox call's item
(specs/Voice-Channel.md § The Inbox Voice Mode → Briefs, approved 2026-12-17 by ZK,
recorded by call-surfaces; the approval is in voice-mgr's transcript,
m4:/Users/zahary/.claude/projects/-Users-zahary-ah-voice-campaign/b0fa0530-ffcd-4c80-9aad-f22e64105a39.jsonl;
call-surfaces' ask relayed by voice-mgr, 2026-12-17).

"The hub passes each brief to the call engine as it is written, so an item opens
with its brief whenever the brief is written before the item becomes current; an
item already opened from its summary stays on it."

    hub -> engine  {"type": "item_brief", "n", "brief", "summary", "identifiers"?, "terms"?}
    engine -> hub  {"type": "item_brief", "n", "applied": bool}

`n` is the item's 1-based place in the call's order (the `item` frames' n; the hub
sends its items in its own order, so it is also the hub's). An item that has not
opened takes the new brief: its talker summary, its assistant brief, its STT prompt
and the `item` frame. Anything already prepared from the old brief (the call's first
item while it rings, the reset arm's next item prepared ahead) is prepared again.
Once the item has opened the frame changes nothing.

Doubles, and why (as in test_engine_endpoint.py, whose harnesses this reuses): the
fake talker over a real WebSocket and the cascade on test_cascade's local stubs for
the talker; ScriptedDetector and FakeSTT for turn detection and recognition, which
are not under test. Nothing is played and no microphone is opened.
"""

import asyncio

from test_call_server import next_json
from test_engine_endpoint import CascadeEngineHarness, EngineHarness, prepare_frame, speak, warmed
from test_realtime import Server


def script(turns):
    """One user turn per `speak` (60 frames each)."""
    s = {}
    for i in range(turns):
        s[60 * i + 5], s[60 * i + 30] = "start", "end"
    return s


def items(n=2):
    return [{"title": f"Item {i}", "brief": f"# Call brief: Item {i}\n", "summary": f"Old summary {i}."}
            for i in range(1, n + 1)]


def inbox(arm="long", talker="minicpm", **over):
    return prepare_frame(kind="inbox", talker=talker, items=items(), arm=arm, order=[0, 1], **over)


NEW2 = {"type": "item_brief", "n": 2, "brief": "# Call brief: Item 2, rewritten\n", "summary": "New summary 2.",
        "identifiers": ["VCP-NEW"], "terms": ["Call Brief"]}


def talker_text(talker):
    return " ".join(str(x) for s in talker.sessions for x in s.items)


async def test_a_brief_for_an_item_not_yet_open_replaces_it():
    """The long arm: item 2 opens with the brief the hub sent while item 1 was discussed."""
    async with Server("subset", canned="Noted.") as talker:
        talker.args.speed = 20.0
        async with EngineHarness(talker, stt_texts=["next"], script=script(1)) as h:
            hub = await h.hub()
            await hub.send_json(inbox())
            await warmed(hub)
            await hub.send_json({"type": "answer"})
            assert (await next_json(hub, "item"))["n"] == 1
            await hub.send_json(NEW2)
            assert await next_json(hub, "item_brief") == {"type": "item_brief", "n": 2, "applied": True}
            await speak(hub)  # "next"
            item = await next_json(hub, "item")
            assert (item["n"], item["title"], item["brief"]) == (2, "Item 2", "# Call brief: Item 2, rewritten\n")
            await asyncio.sleep(0.3)
            text = talker_text(talker)
            assert "[call brief] New summary 2." in text and "Old summary 2." not in text
            await hub.send_json({"type": "hangup"})
            await hub.close()


async def test_a_brief_for_an_item_already_open_is_ignored():
    """An item already opened from its summary stays on it."""
    async with Server("subset", canned="Noted.") as talker:
        talker.args.speed = 20.0
        async with EngineHarness(talker) as h:
            hub = await h.hub()
            await hub.send_json(inbox())
            await warmed(hub)
            await hub.send_json({"type": "answer"})
            assert (await next_json(hub, "item"))["n"] == 1
            await hub.send_json(dict(NEW2, n=1, summary="New summary 1."))
            assert await next_json(hub, "item_brief") == {"type": "item_brief", "n": 1, "applied": False}
            await asyncio.sleep(0.3)
            assert "New summary 1." not in talker_text(talker)
            assert h.call_server.ring.items[0].summary == "Old summary 1."
            await hub.send_json({"type": "hangup"})
            await hub.close()


async def test_the_first_items_brief_while_it_rings_prepares_the_call_again():
    """Item 1 opens at the answer: a brief for it while it rings replaces what was prepared."""
    async with Server("subset", canned="Noted.") as talker:
        talker.args.speed = 20.0
        async with EngineHarness(talker) as h:
            hub = await h.hub()
            await hub.send_json(inbox())
            await warmed(hub)
            await hub.send_json(dict(NEW2, n=1, summary="New summary 1.", brief="# Call brief: Item 1, rewritten\n"))
            assert (await next_json(hub, "item_brief"))["applied"] is True
            await warmed(hub)  # prepared again, with the new brief
            await hub.send_json({"type": "answer"})
            item = await next_json(hub, "item")
            assert (item["n"], item["brief"]) == (1, "# Call brief: Item 1, rewritten\n")
            await asyncio.sleep(0.3)
            primed = [str(x) for x in talker.sessions[-1].items]
            assert any("[call brief] New summary 1." in x for x in primed)
            assert not any("Old summary 1." in x for x in primed)
            await hub.send_json({"type": "hangup"})
            await hub.close()


async def test_the_reset_arms_next_item_takes_the_new_brief():
    """The reset arm gives item 2 a fresh talker: it is primed with the new brief."""
    async with Server("subset", canned="Noted.") as talker:
        talker.args.speed = 20.0
        async with EngineHarness(talker, stt_texts=["next"], script=script(1)) as h:
            hub = await h.hub()
            await hub.send_json(inbox(arm="reset"))
            await warmed(hub)
            await hub.send_json({"type": "answer"})
            await next_json(hub, "item")
            await hub.send_json(NEW2)
            assert (await next_json(hub, "item_brief"))["applied"] is True
            await speak(hub)
            item = await next_json(hub, "item")
            assert (item["n"], item["brief"]) == (2, "# Call brief: Item 2, rewritten\n")
            await asyncio.sleep(0.3)
            primed = " ".join(str(x) for x in talker.sessions[-1].items)
            assert "[call brief] New summary 2." in primed and "Old summary 2." not in primed
            await hub.send_json({"type": "hangup"})
            await hub.close()


async def test_a_next_item_prepared_ahead_from_the_old_brief_is_prepared_again():
    """The cascade prepares the reset arm's next item while the current one is discussed;
    a new brief for it replaces that preparation, so item 2's model sees only the new brief."""
    from test_cascade import Stubs

    async with Stubs(sample=b"\x00\x40") as stubs, \
            CascadeEngineHarness(stubs, stt_texts=["next"], script=script(1)) as h:
        hub = await h.hub()
        await hub.send_json(inbox(arm="reset", talker=None))
        await warmed(hub)
        await hub.send_json({"type": "answer"})
        await next_json(hub, "item")
        ring = h.call_server.ring
        async with asyncio.timeout(10):
            while ring.next_prepared is None:
                await asyncio.sleep(0.05)
        old = ring.next_prepared
        await hub.send_json(NEW2)
        assert (await next_json(hub, "item_brief"))["applied"] is True
        assert ring.next_prepared is not old and old.done()
        asked = len(stubs.chat_bodies)
        await speak(hub)
        assert (await next_json(hub, "item"))["n"] == 2
        async with asyncio.timeout(10):
            while len(stubs.chat_bodies) == asked:
                await asyncio.sleep(0.05)
        later = " ".join(str(b) for b in stubs.chat_bodies[asked:])
        assert "New summary 2." in later and "Old summary 2." not in later
        await hub.send_json({"type": "hangup"})
        await hub.close()


async def test_a_bad_item_brief_is_refused():
    async with Server("subset", canned="Noted.") as talker:
        talker.args.speed = 20.0
        async with EngineHarness(talker) as h:
            hub = await h.hub()
            await hub.send_json(NEW2)
            assert (await next_json(hub, "error"))["message"] == "item_brief before prepare"
            await hub.send_json(prepare_frame(talker="minicpm"))
            await warmed(hub)
            await hub.send_json(NEW2)
            assert (await next_json(hub, "error"))["message"] == "item_brief outside an inbox call"
            await hub.close()
        async with EngineHarness(talker) as h:
            hub = await h.hub()
            await hub.send_json(inbox())
            await warmed(hub)
            for frame, says in ((dict(NEW2, n=3), "item_brief.n must be an item of the call: 1 to 2"),
                                (dict(NEW2, n="2"), "item_brief.n must be an item of the call: 1 to 2"),
                                (dict(NEW2, brief=""), "item_brief.brief must be a non-empty string"),
                                (dict(NEW2, terms="x"), "item_brief.terms must be a list of strings")):
                await hub.send_json(frame)
                assert (await next_json(hub, "error"))["message"] == says
            await hub.close()


async def test_a_brief_while_the_reset_arm_switches_to_the_item_is_not_applied():
    """fleet-review-2 (item_brief review, medium): the reset arm reads item 2's brief, then
    closes item 1's talker and prepares item 2's before item 2 counts as opened. A brief
    arriving in that gap is too late for the talker, so it is answered applied: false."""
    async with Server("subset", canned="Noted.") as talker:
        talker.args.speed = 20.0
        async with EngineHarness(talker, stt_texts=["next"], script=script(1)) as h:
            hub = await h.hub()
            await hub.send_json(inbox(arm="reset"))
            await warmed(hub)
            await hub.send_json({"type": "answer"})
            await next_json(hub, "item")
            conductor = h.call_server.ring.conductor
            close = conductor.close

            async def slow_close():  # widens the gap, so the brief surely lands in it
                await asyncio.sleep(1.0)
                await close()

            conductor.close = slow_close
            await speak(hub)  # "next"
            assert (await next_json(hub, "item_done"))["reason"] == "user_next"
            await asyncio.sleep(0.3)  # item 1's talker is closing; item 2 has not opened
            await hub.send_json(NEW2)
            assert await next_json(hub, "item_brief") == {"type": "item_brief", "n": 2, "applied": False}
            item = await next_json(hub, "item")
            assert (item["n"], item["brief"]) == (2, "# Call brief: Item 2\n")
            await hub.send_json({"type": "hangup"})
            await hub.close()
