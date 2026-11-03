# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Trim the leading silence of a talker reply without clipping its first sound.

MiniCPM-o 4.5 starts every reply with about 0.3 s of silence. Its token2wav
vocoder pads the first chunk with 160 ms of digital zeros
(stepaudio2/token2wav.py, `Token2wav.stream`: "silence_padding" of
`mel_cache_len` × 480 samples), `streaming_generate` puts three silence
tokens (4218, 40 ms each) in front of the speech tokens, and the speech
itself starts a few tens of milliseconds later. The talker sends the reply
in 1 s chunks, so a player starting at the first chunk spends that time
playing silence.

`LeadingSilenceTrimmer` is an energy onset detector: a `window` (10 ms)
moves over the reply's audio in steps of a quarter window, and the first
window whose RMS reaches `rms` marks the onset of sound. Everything from
`lookback` before it on is sent, so the soft start of a sound (an "h", a
fricative) that is still below the threshold survives; everything before
it is dropped. At the end of a chunk the windows shrink (down to a quarter
window) and are judged on the samples the chunk has, so sound in the last
milliseconds of a chunk is found in that chunk: the trimmer never holds
back the chunk with the first sound. Silent audio is held only as the last `lookback` seconds
needed for the padding. After `max_trim` seconds without an onset (a reply
spoken too quietly to trigger it) trimming stops and the audio is sent as
is, so a quiet reply loses at most `max_trim`.

The default parameters (talker/README.md, "Leading silence") come from 30
MiniCPM-o replies measured on gpu-server-002 (2026-11-02): in the silence
tokens' stretch (0.16-0.26 s into each reply) the RMS of 10 ms windows
peaked at 84 at most (median peak 55; int16 full scale 32767), and speech
reached 100 at 0.26-0.31 s into each reply; the soft "s" of "Sure" stays
between 100 and 300 for about 0.1 s, which the conductor's audible
threshold (300) counts as silence. `rms` 100 (-50 dBFS) is above that
noise floor and below every onset seen. Soft onsets of macOS `say` speech
("hello", "fine", "thanks") take 10-40 ms from their first sample to reach
100; 60 ms of lookback keeps that ramp with room to spare.
"""

from __future__ import annotations

from dataclasses import asdict, dataclass

import numpy as np

FULL_SCALE = 32767.0  # RMS values are in int16 units, as the conductor's --audible-rms


@dataclass(frozen=True)
class TrimSettings:
    """Onset detector parameters; `rms` <= 0 disables trimming."""

    rms: float = 100.0  # int16 RMS of a window that counts as sound (-50 dBFS)
    window: float = 0.01  # window length, seconds (it moves in quarter-window steps)
    lookback: float = 0.06  # seconds kept before the first window with sound
    max_trim: float = 2.0  # never drop more than this many seconds

    def __post_init__(self):
        if self.window <= 0 or self.lookback < 0 or self.max_trim < 0:
            raise ValueError(f"invalid trim settings {self}")

    @property
    def enabled(self) -> bool:
        return self.rms > 0

    def as_dict(self) -> dict:
        return asdict(self)


class LeadingSilenceTrimmer:
    """Drops a reply's leading silence; one instance per reply.

    feed() takes each float32 audio chunk (-1..1) in order and returns what
    may be sent now: empty while the reply is still silent, then the audio
    from `lookback` before the onset, then every later chunk unchanged.
    finish() returns what is still held when the reply ends (nothing when
    the whole reply was silent: there is nothing to hear)."""

    def __init__(self, settings: TrimSettings, rate: int):
        self.settings = settings
        self.rate = rate
        self.window = max(1, int(round(settings.window * rate)))
        self.hop = max(1, self.window // 4)
        self.lookback = int(round(settings.lookback * rate))
        self.max_trim = int(round(settings.max_trim * rate))
        self.started = not settings.enabled  # disabled: pass everything through
        self.held = np.zeros(0, np.float32)  # the silent tail kept for the lookback
        self.dropped = 0  # samples of leading silence dropped
        self.onset_at: int | None = None  # sample index (in the reply) of the first window with sound

    @property
    def trimmed_secs(self) -> float:
        return self.dropped / self.rate

    def _onset(self, audio: np.ndarray) -> int | None:
        """Start index of the first window of `audio` (the held tail plus the
        new chunk) whose RMS reaches the threshold. Windows start every
        `hop` samples; near the end they are cut at the end of `audio`, down
        to `hop` samples, and judged on what they hold."""
        n = len(audio)
        if n < self.hop:
            return None
        energy = np.concatenate([[0.0], np.cumsum(audio.astype(np.float64) ** 2)])
        starts = np.arange(0, n - self.hop + 1, self.hop)
        ends = np.minimum(starts + self.window, n)
        rms = np.sqrt((energy[ends] - energy[starts]) / (ends - starts)) * FULL_SCALE
        loud = np.nonzero(rms >= self.settings.rms)[0]
        return int(starts[loud[0]]) if len(loud) else None

    def feed(self, chunk: np.ndarray) -> np.ndarray:
        chunk = np.asarray(chunk, np.float32).reshape(-1)
        if self.started:
            return chunk
        audio = np.concatenate([self.held, chunk]) if len(self.held) else chunk
        base = self.dropped  # reply sample index of audio[0]
        at = self._onset(audio)
        if at is not None:
            start = max(0, at - self.lookback)
            self.onset_at = base + at
            return self._start(audio, start)
        # Silent so far: keep only the lookback tail, unless the trim budget is spent.
        keep = min(len(audio), self.lookback)
        if self.dropped + len(audio) - keep >= self.max_trim:
            start = max(0, self.max_trim - self.dropped)
            return self._start(audio, start)
        self.dropped += len(audio) - keep
        self.held = audio[len(audio) - keep:].copy()
        return np.zeros(0, np.float32)

    def _start(self, audio: np.ndarray, start: int) -> np.ndarray:
        self.started = True
        self.dropped += start
        self.held = np.zeros(0, np.float32)
        return audio[start:]

    def finish(self) -> np.ndarray:
        """The end of the reply. A reply that never made a sound sends
        nothing (its held tail is silence too)."""
        if not self.started:
            self.dropped += len(self.held)
            self.held = np.zeros(0, np.float32)
        return np.zeros(0, np.float32)
