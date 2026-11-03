# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""When brain notes may be spoken."""

from scheduler import Conditions, NoteScheduler


def idle(quiet_since=0.0):
    return Conditions(user_speaking=False, user_turn_open=False, talker_busy=False, quiet_since=quiet_since)


def test_nothing_pending():
    s = NoteScheduler(grace=0.5)
    assert s.take_ready(10, idle()) == []
    assert s.blocked_by(10, idle()) == "nothing pending"


def test_empty_note_is_ignored():
    s = NoteScheduler()
    assert s.add("   ", 0, 1) is None
    assert s.pending == []


def test_spoken_when_everyone_is_quiet_after_grace():
    s = NoteScheduler(grace=0.5)
    s.add("Five repositories.", 1.0, 1)
    assert s.take_ready(1.2, idle(quiet_since=1.0)) == []  # still in the grace period
    assert s.blocked_by(1.2, idle(quiet_since=1.0)) == "grace period"
    notes = s.take_ready(1.6, idle(quiet_since=1.0))
    assert [n.text for n in notes] == ["Five repositories."]
    assert s.pending == []


def test_never_interrupts_the_user():
    s = NoteScheduler(grace=0.0)
    s.add("note", 0, 1)
    speaking = Conditions(user_speaking=True, user_turn_open=True, talker_busy=False, quiet_since=0)
    pausing = Conditions(user_speaking=False, user_turn_open=True, talker_busy=False, quiet_since=0)
    assert s.take_ready(5, speaking) == []
    assert s.take_ready(5, pausing) == []  # a pause inside a turn is not the user's turn ending
    assert s.blocked_by(5, pausing) == "user is speaking"
    assert len(s.take_ready(5, idle())) == 1


def test_waits_while_a_turn_end_is_provisional():
    """Smart Turn veto: the turn ended at a VAD pause but may be re-opened;
    a note then could land inside the user's turn."""
    s = NoteScheduler(grace=0.0)
    s.add("note", 0, 1)
    provisional = Conditions(user_speaking=False, user_turn_open=False, talker_busy=False, quiet_since=0,
                             turn_end_provisional=True)
    assert s.take_ready(5, provisional) == []
    assert s.blocked_by(5, provisional) == "turn end is provisional"
    assert len(s.take_ready(5, idle())) == 1


def test_never_interrupts_the_talker():
    s = NoteScheduler(grace=0.0)
    s.add("note", 0, 1)
    busy = Conditions(user_speaking=False, user_turn_open=False, talker_busy=True, quiet_since=0)
    assert s.take_ready(5, busy) == []
    assert s.blocked_by(5, busy) == "talker is busy"


def test_notes_that_pile_up_are_spoken_together_in_order():
    s = NoteScheduler(grace=0.0)
    s.add("First.", 0, 1)
    s.add("Second.", 1, 2)
    notes = s.take_ready(2, idle())
    assert NoteScheduler.merge(notes) == "First. Second."
    assert [n.seq for n in notes] == [1, 2]
