# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The brain side of the protocol: prompts and note parsing (../brain/brain.py).

Doubles, and why each is justified:
- FakeAgent replaces the ACP agent session (Claude Code through
  claude-code-acp). What is under test is Brain.think(): the prompt it builds
  from conversation events (priming once, describing spoken, dropped and
  interrupted notes) and how it parses the agent's reply into a note. A real
  session needs the user's subscription login, takes seconds per turn and
  replies in its own words, so it could not show which prompt was sent or
  give a fixed reply to parse. FakeAgent records every prompt and returns a
  scripted reply. The real session is exercised by running brain/run.sh with
  the conductor (conductor/README.md).
- make_brain() builds a Brain without __init__, which would start the agent
  process; it sets only the fields think() reads. The full stack (a real
  AcpAgent over stdio to a scripted ACP agent, the HTTP protocol and the
  conductor) is exercised in test_brain_amend.py.
"""

import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "brain"))

import brain  # noqa: E402


def test_parse_note():
    assert brain.parse_note("NOTHING") is None
    assert brain.parse_note("NOTHING.") is None
    assert brain.parse_note("Nothing") is None
    assert brain.parse_note("") is None
    assert brain.parse_note("NOTE: There are five repositories.") == "There are five repositories."
    assert brain.parse_note("I looked.\nNOTE: Five.") == "Five."
    assert brain.parse_note("The talker covered it, so NOTHING") is None
    assert brain.parse_note("x" * 500) is None
    assert brain.parse_note("Five repositories.") == "Five repositories."


class FakeAgent:
    """Answers every prompt at once with `reply` (a finished brain.Turn)."""

    def __init__(self, reply):
        self.reply = reply
        self.prompts = []

    def open_turn(self, text, listeners=()):
        self.prompts.append(text)
        turn = brain.Turn(text)
        turn.listeners.extend(listeners)
        turn.note("prompt_sent")
        turn.chunks.put(self.reply)
        turn.chunks.put(None)
        turn.note("prompt_result", stop_reason="end_turn")
        turn.ended.set()
        return turn

    def cancel_turn(self, turn):
        return False


def make_brain(reply):
    b = brain.Brain.__new__(brain.Brain)
    import threading

    b.agent, b.responder, b.lock, b.thinker_primed = FakeAgent(reply), None, threading.Lock(), False
    b.req_lock, b.requests, b.facts, b.telemetry, b.cwd = threading.Lock(), {}, False, None, "."
    b.brief = None  # no prepared call (Brain.__init__ default)
    # No inbox call (Brain.__init__'s defaults for item()).
    b.item_n, b.item_sessions, b.spare_session, b.pending_item, b.history = None, {}, None, None, None
    return b


def test_think_primes_once_and_describes_events():
    b = make_brain("NOTE: Five.")
    note, raw = b.think([{"type": "conversation_start"}, {"type": "user", "text": "which repos?"},
                         {"type": "talker", "text": "Let me check."}], "Harbor")
    assert note == "Five." and raw == "NOTE: Five."
    first = b.agent.prompts[0]
    assert "silent thinking partner" in first and "named Harbor" in first
    assert "new voice conversation" in first
    assert 'User: "which repos?"' in first and 'Talker: "Let me check."' in first
    b.think([{"type": "note", "text": "Five.", "status": "spoken"},
             {"type": "talker", "text": "Once upon", "interrupted": True}], "Harbor")
    second = b.agent.prompts[1]
    assert "silent thinking partner" not in second
    assert 'Your note "Five." was spoken' in second
    assert "interrupted" in second
