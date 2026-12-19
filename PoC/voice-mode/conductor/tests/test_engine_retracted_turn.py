# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""A turn end that Smart Turn withdraws puts the call's state back to the user speaking:
specs/Voice-Channel.md § Persistent Voice Call Contract (the call's state for the page:
user-speaking, thinking, assistant-speaking, interrupted). A provisional end of turn shows
"thinking"; when the user goes on and the end is withdrawn, the page shows "user-speaking"
again, and "thinking" only at the turn's real end.

Doubles, and why (as in test_engine_endpoint.py, whose harness this uses):
test_realtime's local Realtime-subset server for the talker, and ScriptedDetector for turn
detection, so the provisional end and its withdrawal come at known frames (Smart Turn
itself is not under test); FakeSTT for recognition. Nothing is played and no microphone
is opened.
"""

import asyncio

from test_call_server import next_json
from test_engine_endpoint import EngineHarness, prepare_frame, speak, warmed
from test_realtime import Server

# One turn: speech starts, a provisional end, the user goes on (withdrawn), the real end.
WITHDRAWN = {5: "start", 25: "provisional", 35: "retract", 60: "end"}


async def states_until(hub, final, count, timeout=10):
    """The state frames until `final` has been seen `count` times."""
    seen = []
    async with asyncio.timeout(timeout):
        while seen.count(final) < count:
            seen.append((await next_json(hub, "state"))["state"])
    return seen


async def test_a_withdrawn_turn_end_shows_the_user_speaking_again():
    async with Server("subset", canned="Noted.") as talker:
        talker.args.speed = 20.0
        async with EngineHarness(talker, stt_texts=["So the plan is, well, option B."], script=WITHDRAWN) as h:
            hub = await h.hub()
            await hub.send_json(prepare_frame(talker="minicpm"))
            await warmed(hub)
            await hub.send_json({"type": "answer"})
            await speak(hub, frames=70)
            seen = await states_until(hub, "thinking", 2)
            first = seen.index("thinking")
            assert "user-speaking" in seen[first + 1:], seen  # the withdrawn end: the user again
            again = seen.index("user-speaking", first + 1)
            assert "thinking" in seen[again + 1:], seen  # then the turn's real end
            await hub.send_json({"type": "hangup"})
            await hub.close()
