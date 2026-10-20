# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The live event timeline, in the Pipecat prototype's format.

Each line: wall clock, seconds since the current user turn's speech began,
seconds since its end of speech (blank before it), and what happened:

      12:03:04.17   +1.92  +0.33  turn complete -> talker + STT
"""

import sys
import time


class Timeline:
    def __init__(self, quiet=False, out=None):
        self.quiet = quiet
        self.out = out or sys.stdout
        self.speech_start = None  # current user turn: VAD speech start
        self.eos = None  # current user turn: end of speech (VAD stop minus its silence window)
        self.lines = []  # every printed line
        self.events = []  # (time, what) of every line, for tests

    def new_turn(self, speech_start):
        self.speech_start = speech_start
        self.eos = None
        if not self.quiet:
            print("", file=self.out, flush=True)

    def event(self, what, now=None):
        now = time.time() if now is None else now
        start = self.speech_start if self.speech_start is not None else now
        after = f"{now - self.eos:+6.2f}" if self.eos is not None and now >= self.eos else "      "
        clock = time.strftime("%H:%M:%S", time.localtime(now)) + f".{int(now * 100) % 100:02d}"
        line = f"  {clock}  {now - start:+6.2f}s {after}  {what}"
        self.lines.append(line)
        self.events.append((now, what))
        if not self.quiet:
            print(line, file=self.out, flush=True)
        return line

    def note(self, what):
        """A line outside the timeline (startup, summary)."""
        if not self.quiet:
            print(what, file=self.out, flush=True)


def short(text, limit=160):
    text = " ".join((text or "").split())
    return text if len(text) <= limit else text[: limit - 1] + "…"
