#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""VA-P3: the trigger pipeline on fixtures (Voice-Apps.md § The Trigger Pipeline).

Endpoint side, per endpoint: microphone frames → VAD → a 30 s ring buffer in
locked memory → the spotter → an excerpt. Hub side: arbitration across
endpoints → the verifier → a session start, or a counter row. Audio lives
only in process memory: the ring is mlock(2)ed so it is never paged to swap
(https://man7.org/linux/man-pages/man2/mlock.2.html), an excerpt is dropped
as soon as its verdict is made, and the only thing written anywhere is the
counter row, which holds no audio.

The spotter is pluggable. No VA-P1 candidate is viable, so the interim one
is C2 (Silero VAD segments + Parakeet TDT, a hit when the transcript holds
the stem), the best endpoint-side candidate there. The verifier is
p2_bench.verdict, in the mode the caller picks.

Streams are fixtures, fed in lockstep on a shared clock: the same utterance
can reach two endpoints a little apart, as in a home where rooms share air.
"""

from __future__ import annotations

import ctypes
import json
import sys
from dataclasses import dataclass, field
from pathlib import Path
from typing import Callable

import numpy as np

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))
import p1_bench as b  # noqa: E402

SR = b.SR
RING_S = 30.0
EXCERPT_BEFORE_S = 10.0      # the excerpt reaches back at most this far before the hit
ARBITRATION_S = 1.5          # candidates this close in time are one utterance


class LockedRing:
    """A fixed ring of float32 samples whose pages are locked in RAM."""

    def __init__(self, seconds: float = RING_S):
        self.buf = np.zeros(int(seconds * SR), dtype=np.float32)
        self.written = 0                     # total samples ever written
        # The running process already maps libc; ctypes.util.find_library would
        # run the compiler and linker with temporary files, a write to disk.
        libc = ctypes.CDLL(None, use_errno=True)
        addr = self.buf.ctypes.data
        if libc.mlock(ctypes.c_void_p(addr), ctypes.c_size_t(self.buf.nbytes)) != 0:
            raise OSError(ctypes.get_errno(), "mlock failed: the ring could be paged to disk")
        self._libc, self._addr = libc, addr

    def write(self, x: np.ndarray) -> None:
        n, size = len(x), len(self.buf)
        pos = self.written % size
        first = min(n, size - pos)
        self.buf[pos:pos + first] = x[:first]
        self.buf[:n - first] = x[first:]
        self.written += n

    def slice(self, t0: float, t1: float) -> np.ndarray:
        """A copy of [t0, t1) in stream seconds, clipped to what the ring still holds."""
        size = len(self.buf)
        a = max(int(t0 * SR), self.written - size, 0)
        z = min(int(t1 * SR), self.written)
        idx = np.arange(a, z) % size
        return self.buf[idx].copy()

    def wipe(self) -> None:
        """Zero the samples and unlock the pages; safe to call twice."""
        if self._addr is None:
            return
        self.buf[:] = 0
        self._libc.munlock(ctypes.c_void_p(self._addr), ctypes.c_size_t(self.buf.nbytes))
        self._addr = None

    def __del__(self):
        self.wipe()


@dataclass
class Candidate:
    endpoint: str
    hit_s: float
    text: str
    excerpt: np.ndarray = field(repr=False)
    received_s: float = 0.0     # when the hub got it: a segment closes only after its trailing silence
    score: float = 1.0          # the spotter's score; C2 has none, so every hit is 1.0

    @property
    def level(self) -> float:
        return float(np.sqrt(np.mean(np.square(self.excerpt)))) if len(self.excerpt) else 0.0


class Endpoint:
    """VAD → ring → spotter → excerpt, fed in frames on the shared clock."""

    def __init__(self, name: str, transcribe: Callable[[np.ndarray], str]):
        self.name, self.transcribe = name, transcribe
        self.ring = LockedRing()
        self.vad = b.vad()
        self.window = self.vad.config.silero_vad.window_size
        self.pending = np.zeros(0, dtype=np.float32)
        self.t = 0.0                                   # stream seconds fed so far

    def feed(self, frame: np.ndarray) -> list[Candidate]:
        self.ring.write(frame)
        self.t += len(frame) / SR
        self.pending = np.concatenate([self.pending, frame])
        out = []
        while len(self.pending) >= self.window:
            self.vad.accept_waveform(self.pending[:self.window])
            self.pending = self.pending[self.window:]
            while not self.vad.empty():
                seg = np.array(self.vad.front.samples, dtype=np.float32)
                start = self.vad.front.start / SR
                self.vad.pop()
                end = start + len(seg) / SR
                text = self.transcribe(seg)
                if b.stem_hit(text):
                    out.append(Candidate(self.name, round(end, 3), text,
                                         self.ring.slice(max(start, end - EXCERPT_BEFORE_S), end)))
        return out


@dataclass
class Hub:
    """Arbitration across endpoints, then the verifier; counters only, never audio."""
    verify: Callable[[str], dict]
    sessions: list[dict] = field(default_factory=list)
    counters: list[dict] = field(default_factory=list)
    _open: list[Candidate] = field(default_factory=list)

    def submit(self, cands: list[Candidate], now_s: float) -> None:
        for c in cands:
            c.received_s = now_s
        self._open.extend(cands)
        self.settle(now_s)

    def settle(self, now_s: float, final: bool = False) -> None:
        """Decide every group whose arbitration window has closed.

        The window opens when the first candidate of a group reaches the hub,
        not at its hit time: another endpoint reports the same utterance only
        once its own VAD has closed the segment, which can be up to the
        arbitration window later."""
        self._open.sort(key=lambda c: c.hit_s)
        while self._open and (final or now_s - self._open[0].received_s >= ARBITRATION_S):
            first = self._open[0]
            group = [c for c in self._open if c.hit_s - first.hit_s < ARBITRATION_S]
            self._open = [c for c in self._open if c not in group]
            # Voice-Apps.md § Arbitration: the highest spotter score, signal level as the tie-break.
            chosen = max(group, key=lambda c: (c.score, c.level))
            v = self.verify(chosen.text)
            row = {"hit_s": chosen.hit_s, "endpoint": chosen.endpoint, "heard_by": sorted({c.endpoint for c in group}),
                   "verdict": v["verdict"], "by": v.get("by")}
            (self.sessions if v["verdict"] == "real" else self.counters).append(row)
            for c in group:                                      # the excerpts go now, decided or not
                c.excerpt[:] = 0
                c.excerpt = np.zeros(0, dtype=np.float32)


def run(streams: dict[str, np.ndarray], transcribe: Callable[[np.ndarray], str],
        verify: Callable[[str], dict], frame_s: float = 0.1) -> Hub:
    """Feed every stream frame by frame on one clock; return the hub's decisions."""
    eps: dict[str, Endpoint] = {}
    try:
        for name in streams:
            eps[name] = Endpoint(name, transcribe)
        hub = Hub(verify)
        step = int(frame_s * SR)
        n = max(len(x) for x in streams.values()) + int(2 * SR)     # a tail so the last segment closes
        for i in range(0, n, step):
            now = (i + step) / SR
            for name, x in streams.items():
                frame = x[i:i + step]
                if len(frame) < step:
                    frame = np.concatenate([frame, np.zeros(step - len(frame), dtype=np.float32)])
                hub.submit(eps[name].feed(frame), now)
        hub.settle(n / SR, final=True)
        return hub
    finally:
        for e in eps.values():
            e.ring.wipe()


def c2_transcriber() -> Callable[[np.ndarray], str]:
    rec = b.c2_recogniser()
    return lambda seg: b.c2_text(rec, seg)


def main(argv: list[str] | None = None) -> int:
    """`pipeline.py COUNTERS.json WAV [WAV ...]`: one endpoint per WAV, rules verifier."""
    import p2_bench
    args = argv if argv is not None else sys.argv[1:]
    out, wavs = Path(args[0]), [Path(p) for p in args[1:]]
    streams = {w.stem: b.read_wav(w) for w in wavs}
    hub = run(streams, c2_transcriber(), lambda text: p2_bench.verdict("rules", text))
    out.write_text(json.dumps({"sessions": hub.sessions, "counters": hub.counters}, ensure_ascii=False))
    print(json.dumps({"sessions": len(hub.sessions), "counters": len(hub.counters)}))
    return 0


if __name__ == "__main__":
    sys.exit(main())
