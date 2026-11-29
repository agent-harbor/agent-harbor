# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Band-limited resampling of mono PCM16, numpy only.

The service answers in Kokoro-FastAPI's format, 24 kHz mono PCM16, and Piper
bg_BG-dimitar speaks at 22.05 kHz, so its audio is resampled here. This is
windowed-sinc interpolation (Smith, "Digital Audio Resampling",
https://ccrma.stanford.edu/~jos/resample/): each output sample is a sum of
the input samples around its position, weighted by a sinc low-pass at the
lower of the two Nyquist frequencies and a Kaiser window
(https://numpy.org/doc/stable/reference/generated/numpy.kaiser.html). It is
written out here rather than taken from scipy or soxr to keep the service's
container small and its dependencies the ones it already needs.

Whole utterances are resampled at once (a sentence is a few seconds), so
there is no state to carry between calls.
"""

from __future__ import annotations

from functools import lru_cache
from math import gcd

import numpy as np

HALF_TAPS = 24  # input samples on each side of an output sample
KAISER_BETA = 8.6  # about 80 dB of stop-band attenuation
CUTOFF = 0.95  # of the lower Nyquist frequency, leaving room for the transition band
BLOCK = 8192  # output samples computed per step, to bound the temporary matrix
MAX_PHASES = 4096  # the largest polyphase table kept (22.05 -> 24 kHz needs 160)


def _kernel(t: np.ndarray, fc: float, half: int) -> np.ndarray:
    """The windowed-sinc weights at distances `t` (input samples): a sinc low-pass at `fc`
    (cycles per input sample) times a Kaiser window, I0(beta * sqrt(1 - (t / half)^2)) / I0(beta)."""
    w = np.i0(KAISER_BETA * np.sqrt(np.clip(1.0 - (t / half) ** 2, 0.0, None))) / np.i0(KAISER_BETA)
    return 2 * fc * np.sinc(2 * fc * t) * w


@lru_cache(maxsize=16)
def _phase_table(src_rate: int, dst_rate: int):
    """For a rational ratio dst/src = up/down (in lowest terms), output sample n sits at input
    position n * down / up: its integer part advances by whole samples and its fraction
    repeats every `up` outputs, so the weights are computed once per phase (polyphase).
    None when `up` is too large for a table (then each output's weights are computed)."""
    g = gcd(src_rate, dst_rate)
    up, down = dst_rate // g, src_rate // g
    if up > MAX_PHASES:
        return None
    ratio = src_rate / dst_rate
    fc = CUTOFF * 0.5 * min(1.0, 1.0 / ratio)
    half = int(np.ceil(HALF_TAPS * max(1.0, ratio)))
    offsets = np.arange(-half + 1, half + 1)
    frac = (np.arange(up) * down % up) / up  # the fractional input position of each phase
    table = _kernel(frac[:, None] - offsets[None, :], fc, half)
    return up, down, half, offsets, table


def resample_float(x: np.ndarray, src_rate: int, dst_rate: int) -> np.ndarray:
    """`x` (float, mono) from `src_rate` to `dst_rate` Hz; same rate returns a copy."""
    if src_rate <= 0 or dst_rate <= 0:
        raise ValueError(f"sample rates must be positive, got {src_rate} and {dst_rate}")
    x = np.asarray(x, dtype=np.float64)
    if x.ndim != 1:
        raise ValueError(f"mono audio expected, got shape {x.shape}")
    if src_rate == dst_rate or x.size == 0:
        return x.copy()
    n_out = int(round(x.size * dst_rate / src_rate))
    ratio = src_rate / dst_rate  # input samples per output sample
    # The low-pass, in cycles per input sample: below both Nyquist frequencies.
    fc = CUTOFF * 0.5 * min(1.0, 1.0 / ratio)
    # Widen the kernel when downsampling so it still spans HALF_TAPS zero crossings.
    half = int(np.ceil(HALF_TAPS * max(1.0, ratio)))
    padded = np.concatenate([np.zeros(half), x, np.zeros(half + 1)])
    out = np.empty(n_out)
    offsets = np.arange(-half + 1, half + 1)
    poly = _phase_table(src_rate, dst_rate)
    for start in range(0, n_out, BLOCK):
        n = np.arange(start, min(start + BLOCK, n_out))
        if poly is not None:
            up, down, _half, _offsets, table = poly
            base = n * down // up  # exact integer positions
            weights = table[n % up]
        else:
            pos = n * ratio  # positions in input samples
            base = np.floor(pos).astype(np.int64)
            weights = _kernel(pos[:, None] - (base[:, None] + offsets[None, :]), fc, half)
        idx = base[:, None] + offsets[None, :]  # the input samples each output sample uses
        out[start:start + len(n)] = (padded[idx + half] * weights).sum(axis=1)
    return out


def resample_pcm16(pcm: bytes, src_rate: int, dst_rate: int) -> bytes:
    """Little-endian mono PCM16 from `src_rate` to `dst_rate` Hz, clipped to 16 bits."""
    if len(pcm) % 2:
        raise ValueError("PCM16 must have an even number of bytes")
    x = np.frombuffer(pcm, dtype="<i2").astype(np.float64)
    y = resample_float(x, src_rate, dst_rate)
    return np.clip(np.round(y), -32768, 32767).astype("<i2").tobytes()


def float_to_pcm16(x: np.ndarray) -> bytes:
    """Float audio in [-1, 1] as little-endian PCM16 (clipped)."""
    return np.clip(np.round(np.asarray(x, dtype=np.float64) * 32767.0), -32768, 32767).astype("<i2").tobytes()
