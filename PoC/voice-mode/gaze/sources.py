# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Gaze source detection and selection (Eye-Tracking.md "Source detection and
selection", "Source classes", "Configuration").

Each adapter a front-end carries answers a probe with: whether its source is
available, its class, whether it needs calibration and whether that is
current, the permission it needs, and its expected quality (measured, or the
class default until measured). Detection lists the answers and uses the
available source with the highest expected quality, unless the
`[eye_tracking]` configuration pins a source or turns gaze off. With no
usable source, the front-end uses the baseline (selection, cursor, viewport).

Choices this PoC makes where the spec is silent (README.md "Spec gaps"):

- `enabled = false` and `source = "off"` both select the baseline: the
  baseline is not gaze, and the spec's consumers fall back to it "where there
  is none".
- A pinned source class that is not available selects the baseline, not the
  best other source: the user asked for that source, and silently
  substituting another camera or tracker would surprise them. The reason
  says so.
- Ties in expected quality go to the class order dedicated_tracker, os_gaze,
  webcam (the order of the class defaults), then to the adapter name, so the
  choice is deterministic.
- `min_anchor_quality` does not exclude a source (a webcam at 0.4 still beats
  the baseline); it is reported per candidate as whether its anchors would be
  applied or offered as a choice (Consumers, item 3).
"""

from __future__ import annotations

import math
import tomllib
from collections.abc import Iterable, Mapping
from dataclasses import dataclass, field
from typing import Any, Protocol

from gaze_record import GAZE_SOURCES
from quality import expected_quality

SOURCE_SETTINGS = ("auto",) + GAZE_SOURCES + ("off",)
_CLASS_ORDER = {"dedicated_tracker": 0, "os_gaze": 1, "webcam": 2}


@dataclass(frozen=True)
class EyeTrackingConfig:
    """The `[eye_tracking]` table, with the spec's defaults."""

    enabled: bool = False
    source: str = "auto"
    min_anchor_quality: float = 0.5
    lead_ms: int = 800

    def __post_init__(self) -> None:
        if not isinstance(self.enabled, bool):
            raise ValueError("eye_tracking.enabled must be a boolean")
        if self.source not in SOURCE_SETTINGS:
            raise ValueError(f"eye_tracking.source must be one of {SOURCE_SETTINGS}, not {self.source!r}")
        q = self.min_anchor_quality
        if isinstance(q, bool) or not isinstance(q, (int, float)) or not math.isfinite(q) or not 0 <= q <= 1:
            raise ValueError("eye_tracking.min_anchor_quality must be a number in [0, 1]")
        if isinstance(self.lead_ms, bool) or not isinstance(self.lead_ms, int) or self.lead_ms < 0:
            raise ValueError("eye_tracking.lead_ms must be a non-negative integer")

    @classmethod
    def from_mapping(cls, table: Mapping[str, Any]) -> EyeTrackingConfig:
        unknown = set(table) - {"enabled", "source", "min_anchor_quality", "lead_ms"}
        if unknown:
            raise ValueError(f"unknown [eye_tracking] keys: {sorted(unknown)}")
        return cls(**dict(table))

    @classmethod
    def from_toml(cls, text: str) -> EyeTrackingConfig:
        """Parse a TOML document's `[eye_tracking]` table (absent: the defaults)."""
        return cls.from_mapping(tomllib.loads(text).get("eye_tracking", {}))

    def gaze_wanted(self) -> bool:
        return self.enabled and self.source != "off"


@dataclass(frozen=True)
class SourceStatus:
    """An adapter's answer to a probe (Source detection and selection)."""

    name: str
    source_class: str
    available: bool
    needs_calibration: bool
    calibration_current: bool
    permission: str | None
    expected_quality: float


class GazeAdapter(Protocol):
    def probe(self) -> SourceStatus: ...


@dataclass
class FixtureAdapter:
    """A fake gaze source with a declared class, calibration and quality.

    It stands in for a real adapter (a tracker SDK's native helper, a webcam
    landmark model, an OS gaze API): this track has no tracker, camera or
    real gaze (VUC plan, Introduction), so detection is exercised against
    declared answers. The answer is computed by the same `expected_quality`
    a real adapter would use, so only the hardware is faked.
    """

    name: str
    source_class: str
    available: bool = True
    needs_calibration: bool = False
    calibration_current: bool = True
    permission: str | None = None
    measured_curve: Mapping[int, float] | None = None

    def __post_init__(self) -> None:
        if self.source_class not in GAZE_SOURCES:
            raise ValueError(f"{self.name}: class {self.source_class!r} is not a gaze source class {GAZE_SOURCES}")

    def probe(self) -> SourceStatus:
        return SourceStatus(
            name=self.name,
            source_class=self.source_class,
            available=self.available,
            needs_calibration=self.needs_calibration,
            calibration_current=self.calibration_current or not self.needs_calibration,
            permission=self.permission,
            expected_quality=expected_quality(
                self.source_class,
                needs_calibration=self.needs_calibration,
                calibration_current=self.calibration_current,
                measured_curve=self.measured_curve,
            ),
        )


@dataclass(frozen=True)
class Candidate:
    status: SourceStatus
    anchors: str  # "applied" or "offered as a choice" (min_anchor_quality)


@dataclass(frozen=True)
class Detection:
    """What detection found and chose. `chosen` is None for the baseline."""

    candidates: tuple[Candidate, ...]  # every probed source, best first
    chosen: SourceStatus | None
    reason: str
    config: EyeTrackingConfig = field(default_factory=EyeTrackingConfig)

    @property
    def uses_baseline(self) -> bool:
        return self.chosen is None

    def summary(self) -> dict[str, Any]:
        """The choice and why, as the gaze settings would show it."""
        return {
            "chosen": self.chosen.name if self.chosen else "baseline",
            "class": self.chosen.source_class if self.chosen else "baseline",
            "reason": self.reason,
            "candidates": [
                {
                    "name": c.status.name,
                    "class": c.status.source_class,
                    "available": c.status.available,
                    "expected_quality": c.status.expected_quality,
                    "calibration": (
                        "not needed" if not c.status.needs_calibration else "current" if c.status.calibration_current else "stale"
                    ),
                    "permission": c.status.permission,
                    "anchors": c.anchors,
                }
                for c in self.candidates
            ],
        }


def _rank_key(s: SourceStatus) -> tuple:
    return (-s.expected_quality, _CLASS_ORDER[s.source_class], s.name)


def detect(adapters: Iterable[GazeAdapter], config: EyeTrackingConfig) -> Detection:
    """Probe every adapter and choose a source (or the baseline)."""
    statuses = [a.probe() for a in adapters]
    names = [s.name for s in statuses]
    if len(set(names)) != len(names):
        raise ValueError(f"two adapters share a name: {names}")
    ranked = sorted(statuses, key=lambda s: (not s.available,) + _rank_key(s))
    candidates = tuple(
        Candidate(s, "applied" if s.expected_quality >= config.min_anchor_quality else "offered as a choice") for s in ranked
    )
    available = [s for s in ranked if s.available]

    if not config.enabled:
        return Detection(candidates, None, "eye tracking is not enabled; using the baseline", config)
    if config.source == "off":
        return Detection(candidates, None, "gaze is turned off; using the baseline", config)
    if config.source == "auto":
        if not available:
            return Detection(candidates, None, "no gaze source is available; using the baseline", config)
        best = available[0]
        return Detection(
            candidates, best, f"{best.name} ({best.source_class}) has the highest expected quality, {best.expected_quality}", config
        )
    pinned = [s for s in available if s.source_class == config.source]
    if not pinned:
        return Detection(candidates, None, f"the pinned source {config.source} is not available; using the baseline", config)
    best = pinned[0]
    return Detection(candidates, best, f"{best.name} is the pinned source class {config.source}", config)


def anchor_decision(quality: float, config: EyeTrackingConfig) -> str:
    """Consumers, item 3: an anchor below min_anchor_quality is offered as a
    choice instead of applied."""
    return "apply" if quality >= config.min_anchor_quality else "offer_choice"
