# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""How a gaze record's quality is computed (Eye-Tracking.md "How quality is computed").

    quality = clamp(hit_rate(source, object height) x f_dwell x f_confidence x f_calibration, 0, 1)

The hit rate is the source's measured share of fixations on a known target
that land on the right object, by object height in lines; until a source is
measured, its class default applies (the spec's guesses, CLASS_DEFAULT_HIT_RATE).

The three evidence factors are this PoC's **initial guess**, to be replaced
by what VUC-E2 to VUC-E4 measure. Each is in [0, 1], so evidence can only
lower the hit rate, never raise it above what the source achieves:

- f_dwell = 0.5 + 0.5 x min(1, dwell_ms / 500). A fixation of half a second
  or more counts in full; a very short one keeps half. 500 ms is about two
  ordinary reading fixations; a guess.
- f_confidence = the mean of the source's own sample confidences over the
  record, clamped to [0, 1], or 1 when the source gives none.
- f_calibration = 1 when calibration is current or the source needs none,
  0.5 when it needs calibration and it is stale.

`scrolled` is not an evidence factor: the spec lists only dwell, sample
confidence and calibration, and whether pursuit of a scrolling object is
less accurate is for the measurements to say.
"""

from __future__ import annotations

import math
from collections.abc import Iterable, Mapping

# Eye-Tracking.md "How quality is computed": the class defaults (guesses).
CLASS_DEFAULT_HIT_RATE: dict[str, float] = {
    "dedicated_tracker": 0.8,
    "webcam": 0.4,
    "os_gaze": 0.6,
    "selection": 0.7,
    "cursor": 0.5,
    "viewport": 0.2,
}

FULL_DWELL_MS = 500
MIN_DWELL_FACTOR = 0.5
STALE_CALIBRATION_FACTOR = 0.5

# The object height the expected quality of a source is quoted at, when it has
# a measured curve (detection ranks sources by one number). Ten lines is about
# a diff hunk, the commonest review object; this PoC's choice.
REFERENCE_LINES = 10


def clamp01(x: float) -> float:
    if math.isnan(x):
        return 0.0
    return min(1.0, max(0.0, x))


def measured_rate(curve: Mapping[int, float], lines: int | None) -> float:
    """The hit rate for an object of `lines` lines from a measured curve
    {height_in_lines: rate} (the Measurements section measures 1, 3, 10 and
    30 lines): the rate of the tallest measured height not above the object,
    or of the shortest height when the object is shorter than all of them.
    An object without lines (a button) uses the shortest height, the
    hardest case. A step function, not an interpolation: four points are too
    few to trust a curve between them."""
    if not curve:
        raise ValueError("an empty measured curve")
    heights = sorted(curve)
    if lines is None:
        return clamp01(curve[heights[0]])
    chosen = heights[0]
    for h in heights:
        if h <= lines:
            chosen = h
    return clamp01(curve[chosen])


def hit_rate(source: str, lines: int | None, measured: Mapping[str, Mapping[int, float]] | None = None) -> float:
    """The source's measured hit rate for the object height, else its class default."""
    if measured and measured.get(source):
        return measured_rate(measured[source], lines)
    try:
        return CLASS_DEFAULT_HIT_RATE[source]
    except KeyError:
        raise ValueError(f"unknown source class {source!r}") from None


def dwell_factor(dwell_ms: float) -> float:
    return MIN_DWELL_FACTOR + (1.0 - MIN_DWELL_FACTOR) * clamp01(max(0.0, dwell_ms) / FULL_DWELL_MS)


def confidence_factor(confidences: Iterable[float]) -> float:
    values = [c for c in confidences if c is not None]
    if not values:
        return 1.0
    return clamp01(sum(values) / len(values))


def calibration_factor(needs_calibration: bool, calibration_current: bool) -> float:
    if needs_calibration and not calibration_current:
        return STALE_CALIBRATION_FACTOR
    return 1.0


def record_quality(
    source: str,
    *,
    lines: int | None,
    dwell_ms: float,
    confidences: Iterable[float] = (),
    needs_calibration: bool = False,
    calibration_current: bool = True,
    measured: Mapping[str, Mapping[int, float]] | None = None,
) -> float:
    """A record's quality, clamped to [0, 1] and rounded to 4 places so that
    replayed records compare exactly across runs and hosts."""
    q = (
        hit_rate(source, lines, measured)
        * dwell_factor(dwell_ms)
        * confidence_factor(confidences)
        * calibration_factor(needs_calibration, calibration_current)
    )
    return round(clamp01(q), 4)


def expected_quality(
    source_class: str,
    *,
    needs_calibration: bool,
    calibration_current: bool,
    measured_curve: Mapping[int, float] | None = None,
) -> float:
    """A source's expected quality for detection: its measured hit rate at
    REFERENCE_LINES, else the class default, scaled by calibration currency.

    The spec's expected quality is "from the source's measured accuracy, or
    the class default until measured"; it does not say whether a stale
    calibration counts. This PoC counts it, so a tracker whose calibration is
    stale does not outrank a calibrated source on its nominal accuracy alone
    (README.md "Spec gaps")."""
    if measured_curve:
        base = measured_rate(measured_curve, REFERENCE_LINES)
    else:
        base = hit_rate(source_class, None)
    return round(clamp01(base * calibration_factor(needs_calibration, calibration_current)), 4)
