# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The reset arm's next item opens with an opening made ahead (VUC-D1.10):
specs/Voice-Channel.md § Persistent Voice Call Contract, "The prepared opening"
(approved 2026-11-28 by ZK): "For an inbox voice mode call, a later item's opening is
made while the item before it is discussed", and "A changed brief ... is made again."

- While item 1 is discussed, item 2's talker (prepared ahead) makes its opening's
  words and speech, unheard; the switch plays it without asking the model again, and
  its timing says prepared. The "so far" stitch still reaches item 2's conversation.
- A new brief for item 2 while item 1 is discussed makes its opening again, from the
  new brief.
- The long arm keeps one conversation, so its next item's opening is made when it
  comes, as before.

Doubles, and why (as in test_engine_item_brief.py, whose harnesses this reuses): the
cascade on test_cascade's local stubs (STT, chat and TTS servers) for the talker, since
the opening must really be made by a talker that can prepare one; ScriptedDetector and
FakeSTT for turn detection and recognition, which are not under test. Nothing is played
and no microphone is opened.
"""

import asyncio

from test_call_server import next_json
from test_engine_endpoint import CascadeEngineHarness, speak, warmed
from test_engine_item_brief import NEW2, inbox, script


def asks_for(bodies, marker):
    """The chat requests whose last message (the note the reply answers) carries `marker`."""
    return [b for b in bodies if marker in str(b["messages"][-1]["content"])]


async def until(cond, timeout=10):
    async with asyncio.timeout(timeout):
        while not cond():
            await asyncio.sleep(0.05)


async def opening_timing(hub):
    while True:
        t = await next_json(hub, "timing")
        if t["what"] == "opening":
            return t


async def test_the_next_items_opening_is_made_while_the_item_before_it_is_discussed():
    from test_cascade import Stubs

    async with Stubs(sample=b"\x00\x40") as stubs, \
            CascadeEngineHarness(stubs, stt_texts=["next", "Tell me more."], script=script(2)) as h:
        hub = await h.hub()
        await hub.send_json(inbox(arm="reset", talker=None))
        await warmed(hub)
        await hub.send_json({"type": "answer"})
        assert (await next_json(hub, "item"))["n"] == 1
        assert (await opening_timing(hub))["prepared"] is True  # item 1's, made while it rang
        ring = h.call_server.ring
        # Before the user moves on, item 2's opening is asked for, from item 2's brief, and made.
        await until(lambda: asks_for(stubs.chat_bodies, "[next item]"))
        made = asks_for(stubs.chat_bodies, "[next item]")
        assert len(made) == 1 and "Old summary 2." in str(made[0]["messages"])
        assert "item 2 of 2" in made[0]["messages"][-1]["content"]
        await until(lambda: ring.next_prepared is not None and ring.next_prepared.done()
                    and ring.next_prepared.result().talker.prepared_done())
        asked = len(stubs.chat_bodies)
        await speak(hub)  # "next"
        assert (await next_json(hub, "item"))["n"] == 2
        timing = await opening_timing(hub)
        assert timing["prepared"] is True and timing["secs"] < 1.0
        # The opening was not asked for again at the switch.
        assert asks_for(stubs.chat_bodies[asked:], "[next item]") == []
        assert ring.item_info[-1]["warm"]["opening"] == "ready"
        # The stitch reached item 2's conversation: the next reply's request carries it,
        # after the opening the user heard.
        await speak(hub)  # the user's next turn (the cascade's own STT stub hears stubs.heard)
        await until(lambda: any(stubs.heard in str(b["messages"]) and "[so far]" in str(b["messages"])
                                for b in stubs.chat_bodies[asked:]))
        reply = next(b for b in stubs.chat_bodies[asked:] if "[so far]" in str(b["messages"]))
        contents = [str(m["content"]) for m in reply["messages"]]
        at = {k: next(i for i, c in enumerate(contents) if k in c) for k in ("[next item]", "[so far]")}
        assert at["[next item]"] < at["[so far]"]
        assert "Old summary 1." not in " ".join(contents)  # a fresh talker: item 1 stays out
        await hub.send_json({"type": "hangup"})
        await hub.close()


async def test_a_new_brief_for_the_next_item_makes_its_opening_again():
    from test_cascade import Stubs

    async with Stubs(sample=b"\x00\x40") as stubs, \
            CascadeEngineHarness(stubs, stt_texts=["next"], script=script(1)) as h:
        hub = await h.hub()
        await hub.send_json(inbox(arm="reset", talker=None))
        await warmed(hub)
        await hub.send_json({"type": "answer"})
        await next_json(hub, "item")
        await until(lambda: asks_for(stubs.chat_bodies, "[next item]"))
        await hub.send_json(NEW2)
        assert (await next_json(hub, "item_brief"))["applied"] is True
        await until(lambda: len(asks_for(stubs.chat_bodies, "[next item]")) == 2)
        again = asks_for(stubs.chat_bodies, "[next item]")[1]
        assert "New summary 2." in str(again["messages"]) and "Old summary 2." not in str(again["messages"])
        ring = h.call_server.ring
        await until(lambda: ring.next_prepared is not None and ring.next_prepared.done()
                    and ring.next_prepared.result().talker.prepared_done())
        await speak(hub)
        assert (await next_json(hub, "item"))["n"] == 2
        # Item 1's opening timing went by while the frames above were awaited.
        assert (await opening_timing(hub))["prepared"] is True  # item 2's: the one made again
        assert len(asks_for(stubs.chat_bodies, "[next item]")) == 2  # not asked for a third time
        await hub.send_json({"type": "hangup"})
        await hub.close()


async def test_the_long_arms_next_opening_is_made_when_it_comes():
    from test_cascade import Stubs

    async with Stubs(sample=b"\x00\x40") as stubs, \
            CascadeEngineHarness(stubs, stt_texts=["next"], script=script(1)) as h:
        hub = await h.hub()
        await hub.send_json(inbox(arm="long", talker=None))
        await warmed(hub)
        await hub.send_json({"type": "answer"})
        await next_json(hub, "item")
        assert (await opening_timing(hub))["prepared"] is True
        await asyncio.sleep(1.0)
        assert asks_for(stubs.chat_bodies, "[next item]") == []  # one conversation: nothing made ahead
        await speak(hub)
        assert (await next_json(hub, "item"))["n"] == 2
        await until(lambda: asks_for(stubs.chat_bodies, "[next item]"))
        await hub.send_json({"type": "hangup"})
        await hub.close()
