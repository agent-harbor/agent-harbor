# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""VCP-M1j's vcp_m1j_verdict_answers: the answers to a verdict read back, spoken.

specs/Voice-Read-Back.md § What Is Read Back ("A call's verdict") and § Answering a
Read-Back. Each utterance of fixtures/verdict-answers/expected.json was written to a WAV
by macOS `say -o` in two voices (nothing was played) and transcribed by the cascade's
speech service, the STT a product call uses (faster-whisper large-v3 turbo); the
transcripts are fixtures/verdict-answers/transcripts.json, with no audio kept. Here each
transcript goes through the parser, and the engine's read-back takes the real
transcripts for undo within and after the spec's 10 s and for "next" while it waits.

Doubles, and why: the engine tests' harness (test_engine_review.Call): the fake talker
over a real WebSocket, ScriptedDetector, and a FakeSTT that returns the recorded
transcripts, so recognition is real but replayed and the test needs no GPU.
"""

import asyncio
import json
from pathlib import Path

import pytest

from test_call_server import next_json
from test_engine_review import Call
from verdict_review import UNDO_SECS, parse_inbox_command, parse_verdict_answer

HERE = Path(__file__).parent / "fixtures" / "verdict-answers"
EXPECTED = json.loads((HERE / "expected.json").read_text())
KINDS = {"confirm", "change", "discard", "later", "undo", "doubt", "next"}


def transcripts():
    """{(id, voice): transcript}; the file is the recording window's output."""
    data = json.loads((HERE / "transcripts.json").read_text())
    return {(t["id"], t["voice"]): t["transcript"] for t in data["transcripts"]}


def rows():
    return [(u, v) for u in EXPECTED["utterances"] for v in EXPECTED["voices"]]


def test_every_answer_kind_is_spoken_in_each_voice():
    """Anti-vacuity: the table covers every answer, and every row has its transcript."""
    assert {u["expect"] for u in EXPECTED["utterances"]} == KINDS
    assert len(EXPECTED["voices"]) == 2
    heard = transcripts()
    assert sorted(heard) == sorted((u["id"], v) for u, v in rows())
    assert all(t.strip() for t in heard.values())


@pytest.mark.parametrize("utterance, voice", rows(), ids=[f"{u['id']}-{v}" for u, v in rows()])
def test_each_spoken_answer_is_parsed_as_the_spec_says(utterance, voice):
    heard = transcripts()[(utterance["id"], voice)]
    answer, command = parse_verdict_answer(heard), parse_inbox_command(heard)
    if utterance["expect"] == "next":
        # "next" while a read-back waits is asked about (the engine): never an answer.
        assert command == "next" and answer.action not in ("confirm", "discard"), heard
        return
    assert answer.action == utterance["expect"], heard
    if answer.action == "change":
        assert utterance["must_contain"] in answer.text.lower(), heard


def _heard(id_, voice="Samantha"):
    return transcripts()[(id_, voice)]


async def test_a_spoken_undo_within_the_spec_s_ten_seconds_reverses_the_confirm():
    async with Call(["next", _heard("confirm-yes"), _heard("undo")], undo_secs=UNDO_SECS) as c:
        await c.say()  # "next": item 1 ends, its verdict is read back
        await next_json(c.hub, "readback")
        await c.say()  # "Yes."
        assert (await next_json(c.hub, "verdict_state"))["state"] == "confirmed"
        await next_json(c.hub, "readback")  # "Done. Say undo to take it back."
        await c.say()  # "Undo.", well within 10 s
        assert (await next_json(c.hub, "verdict_state"))["state"] == "undone"


async def test_a_spoken_undo_after_the_spec_s_ten_seconds_changes_nothing():
    async with Call(["next", _heard("confirm-yes"), _heard("undo")], undo_secs=UNDO_SECS) as c:
        await c.say()
        await next_json(c.hub, "readback")
        await c.say()  # "Yes."
        assert (await next_json(c.hub, "verdict_state"))["state"] == "confirmed"
        assert (await next_json(c.hub, "item", timeout=UNDO_SECS + 5))["n"] == 2  # the window passed
        await c.say()  # "Undo.", after 10 s: a turn of item 2, not an answer
        await asyncio.sleep(1.0)
        assert c.h.call_server.ring.ledger.state(1) == "confirmed"


async def test_a_spoken_next_while_the_read_back_waits_is_asked_about():
    async with Call(["next", _heard("next")]) as c:
        await c.say()
        await next_json(c.hub, "readback")
        await c.say()  # "Next." while the verdict waits for its answer
        assert (await next_json(c.hub, "readback"))["text"] == "Confirm, change or discard this one first?"
        assert c.h.call_server.ring.ledger.state(1) == "to_confirm"
