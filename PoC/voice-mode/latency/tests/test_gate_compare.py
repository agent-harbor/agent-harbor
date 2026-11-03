# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The audio the Smart Turn gate judges, before and after VMP-M4 (gate_compare.py).

Pins the judged segments of the inline gate VMP-M2 measured
(gate_compare.InlineGate: Pipecat's LocalSmartTurnAnalyzerV3 buffer, as
conductor/turns.py at fadea0ad5 drove it) and of the current
turns.TurnDetector gate, on the same VAD script, so that a change to either
is deliberate. conductor/README.md "Turn end: gate or veto" and VMP-M4's
Implementation Details state the difference these tests pin.

Doubles, and why each is justified:
- Scripted VAD states (gate_compare.ScriptedStates): the segments are
  defined relative to the frame where the VAD reported speech and the frame
  of its pause, so those must fall on known frames.
- A fixed `predict` in place of the Smart Turn ONNX model: the tests are
  about which audio each gate hands the model, not the model's answer, and
  the frames carry their own number as their samples so the judged audio
  names its frames. The real model on real audio is gate_compare.py's run.
"""

import numpy as np
from pipecat.audio.vad.vad_analyzer import VADState

import gate_compare as gc

FRAME = gc.FRAME


def scripted(speech, frames):
    """VAD states for frames 1..frames: SPEAKING inside the [first, last) intervals."""
    return [VADState.SPEAKING if any(a <= n < b for a, b in speech) else VADState.QUIET
            for n in range(1, frames + 1)]


def tagged(frames):
    return [np.full(FRAME, n, dtype=np.int16).tobytes() for n in range(1, frames + 1)]


def judged(segments):
    """The frame numbers in each judged segment (each frame's samples are its number)."""
    return [sorted(set(np.round(s * 32768).astype(int).tolist())) for s in segments]


class Fixed:
    def __init__(self, p):
        self.p = p
        self.segments = []

    def __call__(self, segment):
        self.segments.append(segment)
        return self.p


async def test_the_judged_segments_before_and_after():
    """Speech in frames 40-59 and 80-99, VAD pauses at frames 60 and 100, each
    judged complete.

    First turn: the inline gate judged frames 6-59: 34 frames (0.68 s) before
    the frame where the VAD reported speech, since Pipecat's wall-clock window
    of 0.7 s excludes the 35th frame back when frames arrive in real time, and
    up to the frame before the pause, which it appended only after the
    verdict. The current gate judges 5-60: 35 frames before, and the pause
    frame. Second turn (after a Smart Turn end): the inline gate's buffer
    restarted with the pause frame (60, appended after the clear), the
    current gate's starts after it (61)."""
    speech, n = [(40, 60), (80, 100)], 140
    states, frames = scripted(speech, n), tagged(n)
    old, new = Fixed(0.9), Fixed(0.9)
    inline = await gc.run_inline(frames, states, old, gc.new_analyzer())
    current, _ = await gc.run_current(frames, states, new)
    assert judged(old.segments) == [list(range(6, 60)), list(range(60, 100))]
    assert [(j["first"], j["last"]) for j in inline.judgements] == [(6, 59), (60, 99)]
    # After the run, run_current asks the model again for each judgement, without the pause frame.
    assert judged(new.segments[:2]) == [list(range(5, 61)), list(range(61, 101))]
    assert judged(new.segments[2:]) == [list(range(5, 60)), list(range(61, 100))]
    assert [(j["first"], j["last"]) for j in current] == [(5, 60), (61, 100)]
    # The decisions themselves are the same: two pauses, two Smart Turn ends.
    assert [(f, k) for f, k, _ in inline.events] == [(40, "speech_started"), (60, "pause"), (60, "turn_complete"),
                                                       (80, "speech_started"), (100, "pause"),
                                                       (100, "turn_complete")]


async def test_an_incomplete_pause_keeps_the_whole_turn_in_both():
    """Judged incomplete, then speech again: the second judgement covers the
    whole turn in both gates, with the same ends as their first judgement."""
    speech, n = [(40, 60), (80, 100)], 140
    states, frames = scripted(speech, n), tagged(n)
    old, new = Fixed(0.2), Fixed(0.2)
    await gc.run_inline(frames, states, old, gc.new_analyzer())
    await gc.run_current(frames, states, new)
    assert judged(old.segments) == [list(range(6, 60)), list(range(6, 100))]
    assert judged(new.segments[:2]) == [list(range(5, 61)), list(range(5, 101))]
