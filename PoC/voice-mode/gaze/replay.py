# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Replay a recorded or synthetic gaze trace into gaze records, deterministically.

    python3 replay.py tests/fixtures/trace-review.json --pages tests/fixtures/page-review.json
    python3 replay.py TRACE --pages PAGES --words tests/fixtures/words-review.json   # also pair an utterance

A trace holds **semantic samples only**: each sample names the `ref` of the
object the front-end's hit test found under the gaze point (or null when the
gaze was on nothing), never the point itself. That is the boundary
Eye-Tracking.md draws: coordinates and frames never leave the front-end, so
the fixture models the front-end's hit testing by already holding its
answer. A trace event with any other field is refused, and a field that
looks like a coordinate or an image is refused as such.

Trace format (`ah.gaze.trace.v1`, JSON):

    {"schema": "ah.gaze.trace.v1", "session_id": "...", "page_id": "...",
     "start_ms": 0, "end_ms": 4000,
     "config": {...},              # optional [eye_tracking] table (else the caller's)
     "sources": [{"name": "tracker-a", "class": "dedicated_tracker",
                  "needs_calibration": true, "calibration_current": true,
                  "permission": "vendor runtime", "available": true,
                  "measured_curve": {"1": 0.6, "10": 0.9}}],   # optional
     "events": [
       {"type": "sample",  "t_ms": 1000, "source": "tracker-a", "ref": "a.rs:1-9",
        "confidence": 0.9, "scrolled": false},                  # confidence, scrolled optional
       {"type": "samples", "source": "tracker-a", "ref": "a.rs:1-9",
        "from_ms": 1000, "to_ms": 1600, "every_ms": 50},        # a run of samples, expanded
       {"type": "source_lost",  "t_ms": 2000, "source": "tracker-a"},
       {"type": "source_found", "t_ms": 3000, "source": "tracker-a"},
       {"type": "calibration",  "t_ms": 2500, "source": "tracker-a", "current": false},
       {"type": "baseline", "t_ms": 0, "signal": "selection", "ref": "a.rs:1-9"}]}

What the replay does, as the front-end adapter would (Architecture):

1. Detection runs at the start and again whenever a source appears or
   disappears (Source detection and selection); only the chosen source's
   samples are used. A calibration event changes the source's calibration
   currency (and so its records' quality) but does not re-run detection:
   the spec's triggers are start-up, a device change and opening the
   settings.
2. The chosen source's samples become fixations (FixationParams): a run of
   samples on one ref with no gap above `max_gap_ms`; a run shorter than
   `min_fixation_ms` is not a fixation; a short excursion to another object
   (or off every object, or a blink) that returns to the same object within
   `max_excursion_ms` does not end the fixation, and its time is not dwell.
   The three thresholds are initial guesses (see the class).
3. Each fixation becomes a GazeRecord with its quality (quality.py) and is
   validated (gaze_record.validate_record) against the page fixture.
4. While no gaze source is in use (none available, gaze off or not enabled,
   or the pinned source missing) the baseline signals give the records:
   each span a selection, cursor or viewport signal holds on an object.
"""

from __future__ import annotations

import argparse
import json
import sys
from collections.abc import Mapping
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any

from gaze_record import (
    BASELINE_SOURCES,
    FixtureResolver,
    GazeRecord,
    GazeRecordRefused,
    RefResolver,
    ResolutionContext,
    classify_field_name,
    validate_record,
)
from quality import record_quality
from sources import Detection, EyeTrackingConfig, FixtureAdapter, detect

SCHEMA = "ah.gaze.trace.v1"

_EVENT_KEYS: dict[str, tuple[set[str], set[str]]] = {
    # type: (required keys, optional keys), besides "type"
    "sample": ({"t_ms", "source", "ref"}, {"confidence", "scrolled"}),
    "samples": ({"source", "ref", "from_ms", "to_ms", "every_ms"}, {"confidence", "scrolled"}),
    "source_lost": ({"t_ms", "source"}, set()),
    "source_found": ({"t_ms", "source"}, set()),
    "calibration": ({"t_ms", "source", "current"}, set()),
    "baseline": ({"t_ms", "signal", "ref"}, set()),
}
_SOURCE_KEYS = ({"name", "class"}, {"needs_calibration", "calibration_current", "permission", "available", "measured_curve"})
_TOP_KEYS = ({"schema", "session_id", "page_id", "start_ms", "end_ms", "sources", "events"}, {"config", "description"})
# At one instant, device changes apply before baseline signals, and those
# before samples: a sample taken at the instant its source is lost is not used.
_PRIORITY = {"source_lost": 0, "source_found": 0, "calibration": 0, "baseline": 1, "sample": 2}


class TraceError(ValueError):
    """A trace that is malformed, or carries something a trace may not."""


@dataclass(frozen=True)
class FixationParams:
    """Initial guesses, to be measured with real gaze (VUC-E2 to VUC-E4):
    100 ms is the usual lower bound of a reading fixation; a gap of up to
    100 ms is a dropped sample or a blink's start; an excursion of up to
    150 ms that comes back is a saccade overshoot or a blink, not a new look."""

    min_fixation_ms: int = 100
    max_gap_ms: int = 100
    max_excursion_ms: int = 150


@dataclass(frozen=True)
class Sample:
    t_ms: int
    source: str
    ref: str | None
    confidence: float | None
    scrolled: bool
    calibration_current: bool


@dataclass
class _Run:
    ref: str | None
    start_ms: int
    end_ms: int
    dwell_ms: int = 0
    samples: list[Sample] = field(default_factory=list)


@dataclass(frozen=True)
class Segment:
    """A span in which one source (or the baseline) is in use."""

    start_ms: int
    end_ms: int
    source: str | None  # adapter name; None for the baseline
    source_class: str  # its class, or "baseline"
    reason: str

    def to_json(self) -> dict[str, Any]:
        return {
            "start_ms": self.start_ms,
            "end_ms": self.end_ms,
            "source": self.source or "baseline",
            "class": self.source_class,
            "reason": self.reason,
        }


@dataclass(frozen=True)
class ReplayResult:
    records: tuple[GazeRecord, ...]
    segments: tuple[Segment, ...]

    def to_json(self) -> dict[str, Any]:
        return {"segments": [s.to_json() for s in self.segments], "records": [r.to_json() for r in self.records]}


def _require_keys(where: str, obj: Any, keys: tuple[set[str], set[str]]) -> None:
    if not isinstance(obj, Mapping):
        raise TraceError(f"{where}: not a JSON object")
    required, optional = keys
    extra = set(obj) - required - optional - {"type"}
    if extra:
        worst = sorted(extra, key=lambda k: ({"coordinates": 0, "image": 1}.get(classify_field_name(k), 2), k))[0]
        cls = classify_field_name(worst)
        what = {"coordinates": "a coordinate", "image": "an image"}.get(cls, "an unknown field")
        raise TraceError(f"{where}: field {worst!r} is {what}; a trace holds semantic samples only")
    missing = required - set(obj)
    if missing:
        raise TraceError(f"{where}: missing {sorted(missing)}")


def _int(where: str, v: Any) -> int:
    if isinstance(v, bool) or not isinstance(v, int):
        raise TraceError(f"{where}: must be an integer number of milliseconds")
    return v


def _expand(events: list[Any], known_sources: set[str], start_ms: int, end_ms: int) -> list[tuple[int, int, int, dict]]:
    """Validate and expand the events into (t_ms, priority, index, event)."""
    out: list[tuple[int, int, int, dict]] = []
    for i, ev in enumerate(events):
        where = f"events[{i}]"
        if not isinstance(ev, Mapping) or ev.get("type") not in _EVENT_KEYS:
            raise TraceError(f"{where}: unknown event type {ev.get('type') if isinstance(ev, Mapping) else ev!r}")
        kind = ev["type"]
        _require_keys(where, ev, _EVENT_KEYS[kind])
        if "source" in ev and ev["source"] not in known_sources:
            raise TraceError(f"{where}: unknown source {ev['source']!r}")
        if kind == "baseline" and ev["signal"] not in BASELINE_SOURCES:
            raise TraceError(f"{where}: signal must be one of {BASELINE_SOURCES}")
        if "ref" in ev and ev["ref"] is not None and not isinstance(ev["ref"], str):
            raise TraceError(f"{where}: ref must be a string or null")
        if "confidence" in ev:
            c = ev["confidence"]
            if isinstance(c, bool) or not isinstance(c, (int, float)) or not 0 <= c <= 1:
                raise TraceError(f"{where}: confidence must be in [0, 1]")
        if "scrolled" in ev and not isinstance(ev["scrolled"], bool):
            raise TraceError(f"{where}: scrolled must be a boolean")
        if kind == "calibration" and not isinstance(ev["current"], bool):
            raise TraceError(f"{where}: current must be a boolean")
        if kind == "samples":
            a, b, step = _int(where, ev["from_ms"]), _int(where, ev["to_ms"]), _int(where, ev["every_ms"])
            if step <= 0 or b < a:
                raise TraceError(f"{where}: need every_ms > 0 and to_ms >= from_ms")
            base = {k: v for k, v in ev.items() if k not in ("from_ms", "to_ms", "every_ms")}
            for t in range(a, b + 1, step):
                out.append((t, _PRIORITY["sample"], i, dict(base, type="sample", t_ms=t)))
        else:
            t = _int(where, ev["t_ms"])
            out.append((t, _PRIORITY[kind], i, dict(ev)))
    for t, _, i, _ev in out:
        if not start_ms <= t <= end_ms:
            raise TraceError(f"events[{i}]: t_ms {t} is outside the trace [{start_ms}, {end_ms}]")
    out.sort(key=lambda e: (e[0], e[1], e[2]))
    return out


def load_trace(path: str | Path) -> dict[str, Any]:
    with open(path, encoding="utf-8") as f:
        return json.load(f)


def _fixations(samples: list[Sample], p: FixationParams) -> list[_Run]:
    runs: list[_Run] = []
    for s in samples:
        cur = runs[-1] if runs else None
        if cur is not None and cur.ref == s.ref and s.t_ms - cur.end_ms <= p.max_gap_ms:
            cur.dwell_ms += s.t_ms - cur.end_ms
            cur.end_ms = s.t_ms
            cur.samples.append(s)
        else:
            runs.append(_Run(s.ref, s.t_ms, s.t_ms, 0, [s]))
    kept: list[_Run] = []
    for r in runs:
        if r.ref is None:
            continue
        last = kept[-1] if kept else None
        if last is not None and last.ref == r.ref and r.start_ms - last.end_ms <= p.max_excursion_ms:
            # Back on the same object after a short excursion: one fixation;
            # the excursion's time is not dwell.
            last.end_ms = r.end_ms
            last.dwell_ms += r.dwell_ms
            last.samples.extend(r.samples)
        elif r.dwell_ms >= p.min_fixation_ms:
            kept.append(r)
    return kept


def _gaze_records(
    samples: list[Sample],
    adapter: FixtureAdapter,
    resolver: RefResolver,
    ctx: ResolutionContext,
    params: FixationParams,
) -> list[dict[str, Any]]:
    out = []
    for r in _fixations(samples, params):
        assert r.ref is not None
        obj = resolver.resolve(r.ref, ctx)
        if obj is None:
            raise TraceError(f"sample ref {r.ref!r} is not on page {ctx.page_id!r}; the fixture's hit test must name shown objects")
        measured = {adapter.source_class: adapter.measured_curve} if adapter.measured_curve else None
        out.append(
            {
                "start_ms": r.start_ms,
                "end_ms": r.end_ms,
                "ref": r.ref,
                "kind": obj.kind,
                "label": obj.label,
                "dwell_ms": r.dwell_ms,
                "scrolled": any(s.scrolled for s in r.samples),
                "source": adapter.source_class,
                "quality": record_quality(
                    adapter.source_class,
                    lines=obj.lines,
                    dwell_ms=r.dwell_ms,
                    confidences=[s.confidence for s in r.samples if s.confidence is not None],
                    needs_calibration=adapter.needs_calibration,
                    # Conservative: a fixation with any sample taken under a stale
                    # calibration counts as stale.
                    calibration_current=all(s.calibration_current for s in r.samples),
                ),
            }
        )
    return out


def _baseline_records(
    changes: dict[str, list[tuple[int, str | None]]],
    seg: Segment,
    trace_end: int,
    resolver: RefResolver,
    ctx: ResolutionContext,
) -> list[dict[str, Any]]:
    out = []
    for signal in BASELINE_SOURCES:
        timeline = changes.get(signal, [])
        for i, (t, ref) in enumerate(timeline):
            nxt = timeline[i + 1][0] if i + 1 < len(timeline) else trace_end
            a, b = max(t, seg.start_ms), min(nxt, seg.end_ms)
            if ref is None or b <= a:
                continue
            obj = resolver.resolve(ref, ctx)
            if obj is None:
                raise TraceError(f"baseline {signal} ref {ref!r} is not on page {ctx.page_id!r}")
            out.append(
                {
                    "start_ms": a,
                    "end_ms": b,
                    "ref": ref,
                    "kind": obj.kind,
                    "label": obj.label,
                    "dwell_ms": b - a,
                    "scrolled": False,
                    "source": signal,
                    "quality": record_quality(signal, lines=obj.lines, dwell_ms=b - a),
                }
            )
    return out


def replay(
    trace: Mapping[str, Any],
    resolver: RefResolver,
    config: EyeTrackingConfig | None = None,
    params: FixationParams = FixationParams(),
) -> ReplayResult:
    """Replay `trace` into validated gaze records and the source timeline.

    `config` overrides the trace's own `config`; with neither, gaze is
    enabled with the spec's other defaults (a trace exists to be replayed)."""
    _require_keys("trace", trace, _TOP_KEYS)
    if trace["schema"] != SCHEMA:
        raise TraceError(f"trace schema {trace['schema']!r} is not {SCHEMA!r}")
    start_ms, end_ms = _int("start_ms", trace["start_ms"]), _int("end_ms", trace["end_ms"])
    if end_ms < start_ms:
        raise TraceError("end_ms is before start_ms")
    if config is None:
        config = EyeTrackingConfig.from_mapping({"enabled": True, **trace.get("config", {})})
    ctx = ResolutionContext(trace["session_id"], trace["page_id"])

    adapters: dict[str, FixtureAdapter] = {}
    for i, s in enumerate(trace["sources"]):
        _require_keys(f"sources[{i}]", s, _SOURCE_KEYS)
        if s["name"] in adapters:
            raise TraceError(f"sources[{i}]: duplicate name {s['name']!r}")
        curve = s.get("measured_curve")
        adapters[s["name"]] = FixtureAdapter(
            name=s["name"],
            source_class=s["class"],
            available=s.get("available", True),
            needs_calibration=s.get("needs_calibration", False),
            calibration_current=s.get("calibration_current", True),
            permission=s.get("permission"),
            measured_curve={int(k): float(v) for k, v in curve.items()} if curve else None,
        )
    events = _expand(list(trace["events"]), set(adapters), start_ms, end_ms)

    def choose() -> Detection:
        return detect(adapters.values(), config)

    det = choose()
    segments: list[Segment] = []
    seg_start, seg_det = start_ms, det
    samples: dict[int, list[Sample]] = {0: []}  # per segment index
    baseline_changes: dict[str, list[tuple[int, str | None]]] = {}

    def close(t: int) -> None:
        nonlocal seg_start
        ch = seg_det.chosen
        segments.append(Segment(seg_start, t, ch.name if ch else None, ch.source_class if ch else "baseline", seg_det.reason))
        seg_start = t

    for t, _, _, ev in events:
        kind = ev["type"]
        if kind in ("source_lost", "source_found"):
            adapters[ev["source"]].available = kind == "source_found"
            new = choose()
            old_name = seg_det.chosen.name if seg_det.chosen else None
            new_name = new.chosen.name if new.chosen else None
            if new_name != old_name:
                if t > seg_start:
                    close(t)
                samples[len(segments)] = samples.get(len(segments), [])
                seg_det = new
        elif kind == "calibration":
            adapters[ev["source"]].calibration_current = ev["current"]
        elif kind == "baseline":
            baseline_changes.setdefault(ev["signal"], []).append((t, ev["ref"]))
        else:  # sample
            ch = seg_det.chosen
            if ch is None or ev["source"] != ch.name or not adapters[ch.name].available:
                continue  # the front-end reads only the chosen source
            if ev["ref"] is not None and resolver.resolve(ev["ref"], ctx) is None:
                raise TraceError(f"sample at {t} ms names {ev['ref']!r}, which is not on page {ctx.page_id!r}")
            samples.setdefault(len(segments), []).append(
                Sample(t, ev["source"], ev["ref"], ev.get("confidence"), ev.get("scrolled", False), adapters[ch.name].calibration_current)
            )
    close(end_ms)

    raw: list[dict[str, Any]] = []
    for i, seg in enumerate(segments):
        if seg.source is None:
            raw.extend(_baseline_records(baseline_changes, seg, end_ms, resolver, ctx))
        else:
            raw.extend(_gaze_records(samples.get(i, []), adapters[seg.source], resolver, ctx, params))

    records = []
    for r in raw:
        try:
            records.append(validate_record(r, resolver, ctx))
        except GazeRecordRefused as e:  # a replay defect, not a fixture one
            raise AssertionError(f"the replay produced a record it refuses: {e}") from e
    records.sort(key=lambda r: (r.start_ms, r.end_ms, r.source, r.ref))
    return ReplayResult(tuple(records), tuple(segments))


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("trace")
    ap.add_argument("--pages", required=True, help="page fixture (the ref resolver)")
    ap.add_argument("--words", help="an utterance with word timestamps, to pair with the records")
    ap.add_argument("--lead-ms", type=int, help="override the trace's (or the default) lead_ms")
    args = ap.parse_args(argv)
    try:
        resolver = FixtureResolver.from_json(load_trace(args.pages))
        trace = load_trace(args.trace)
        config = EyeTrackingConfig.from_mapping({"enabled": True, **trace.get("config", {})})
        result = replay(trace, resolver, config)
        out = result.to_json()
        if args.words:
            from pairing import pair_utterance

            lead = args.lead_ms if args.lead_ms is not None else config.lead_ms
            out["pairing"] = pair_utterance(result.records, load_trace(args.words), lead, config)
    except (TraceError, ValueError, OSError) as e:
        print(f"replay: {e}", file=sys.stderr)
        return 2
    json.dump(out, sys.stdout, indent=2)
    print()
    return 0


if __name__ == "__main__":
    sys.exit(main())
