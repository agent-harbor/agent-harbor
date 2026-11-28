# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""When a brain note may be spoken.

The brain's findings arrive at arbitrary moments. A note is handed to the
talker only at a natural pause: the user is not speaking and has no turn in
progress (nor a turn end that Smart Turn may still retract), the talker is
not answering or playing audio, and both have been quiet for a short grace
period (so the note does not land on top of the end of the talker's "let
me check", or the instant the user draws breath).
Notes that pile up meanwhile are spoken together. Nothing here interrupts
the user or the talker; pure logic, so it is unit-tested on its own.
"""

from dataclasses import dataclass, field


@dataclass
class Note:
    text: str
    arrived: float
    user_turn: int  # the last user turn the brain had heard when it wrote this
    seq: int = 0


@dataclass
class Conditions:
    user_speaking: bool  # VAD hears speech right now
    user_turn_open: bool  # speech since the last completed turn
    talker_busy: bool  # a response requested, being generated, or audio still playing
    quiet_since: float  # when the user and the talker last both went quiet
    # Smart Turn veto: the turn has ended at a VAD pause, but Smart Turn may
    # still retract that end and re-open the turn (turns.TurnDetector.provisional).
    turn_end_provisional: bool = False


@dataclass
class NoteScheduler:
    grace: float = 0.6
    pending: list = field(default_factory=list)
    _seq: int = 0

    def add(self, text, now, user_turn):
        text = (text or "").strip()
        if not text:
            return None
        self._seq += 1
        note = Note(text=text, arrived=now, user_turn=user_turn, seq=self._seq)
        self.pending.append(note)
        return note

    def blocked_by(self, now, c: Conditions):
        """Why the pending notes cannot be spoken now (None: they can)."""
        if not self.pending:
            return "nothing pending"
        if c.user_speaking or c.user_turn_open:
            return "user is speaking"
        if c.turn_end_provisional:
            # A note now could land in the middle of the user's turn: the
            # verdict may re-open it. Smart Turn normally answers in tens of
            # ms; a stalled verdict must not let a note in (the talker can go
            # idle meanwhile, its provisional reply played or cancelled).
            return "turn end is provisional"
        if c.talker_busy:
            return "talker is busy"
        if now - c.quiet_since < self.grace:
            return "grace period"
        return None

    def take_ready(self, now, c: Conditions):
        """The notes to speak now, merged into one; [] if not the moment."""
        if self.blocked_by(now, c) is not None:
            return []
        notes, self.pending = self.pending, []
        return notes

    @staticmethod
    def merge(notes):
        return " ".join(n.text for n in notes)
