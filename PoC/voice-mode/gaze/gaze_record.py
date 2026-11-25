# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The gaze record and its validation (specs/Eye-Tracking.md "The gaze record").

A gaze record is one fixation mapped by the front-end to a semantic object.
It never carries screen coordinates, gaze samples or camera frames: those stay
in the front-end process (Eye-Tracking.md "Privacy and Consent"). The spec's
rule, "Agent Harbor refuses a record that carries coordinates or an image, or
a `ref` it cannot resolve for the session or page in question", is
`validate_record` below.

The record is exactly the spec's TypeScript interface, field for field:

    interface GazeRecord {
      start_ms: number; end_ms: number; ref: string;
      kind: 'code' | 'diff_hunk' | 'spec_section' | 'report' | 'ui_element' | 'other';
      label: string; dwell_ms: number; scrolled: boolean;
      source: 'dedicated_tracker' | 'webcam' | 'os_gaze' | 'selection' | 'cursor' | 'viewport';
      quality: number;
    }

Any other field is refused. The refusal names why: a field that looks like a
coordinate or an image is refused as such, and any other unknown field as
unknown, so that a front-end that starts sending `x`/`y` is told plainly.
"""

from __future__ import annotations

import math
import re
from collections.abc import Mapping
from dataclasses import asdict, dataclass
from typing import Any, Protocol

KINDS = ("code", "diff_hunk", "spec_section", "report", "ui_element", "other")
GAZE_SOURCES = ("dedicated_tracker", "webcam", "os_gaze")
BASELINE_SOURCES = ("selection", "cursor", "viewport")
SOURCES = GAZE_SOURCES + BASELINE_SOURCES

FIELDS = ("start_ms", "end_ms", "ref", "kind", "label", "dwell_ms", "scrolled", "source", "quality")

# A label is "short, for the read-back" ("call.rs 120-134"). The spec gives no
# bound; 120 characters is this PoC's, so a label cannot smuggle a payload.
MAX_LABEL_CHARS = 120
MAX_REF_CHARS = 1024

# Field names that would carry a screen position or pixel data. Matched
# case-insensitively against the whole name, after removing separators, so
# `gazeX`, `gaze_x`, `screen-y` and `ScreenPoint` are all caught.
_COORDINATE_NAME = re.compile(
    r"^(x|y|z|dx|dy|px|py|xy|xyz|pos)$"
    r"|^(gaze|screen|view|viewport|client|page|offset|center|centre|mouse|eye|fixation|fix|"
    r"abs|rel|pos|point|raw|norm|normalized|left|right|top|bottom)(x|y|z)$"
    r"|^(x|y)(px|pos|coord|coordinate|offset|norm|normalized)$"
)
_COORDINATE_PART = re.compile(
    r"(coord|coordinate|point|position|location|bbox|boundingbox|rect|bounds|pixel|"
    r"vector|direction|transform|lookat)"
)
_IMAGE_NAME = re.compile(
    r".*(image|img|frame|frames|picture|photo|png|jpg|jpeg|webp|gif|bmp|"
    r"screenshot|snapshot|thumbnail|thumb|blob|bitmap|base64|video|camera|capture).*"
)
# Strings that are an image or an embedded blob: a data: URI (of any type: a
# record has no business embedding one), or a URL/path to an image file.
_DATA_URI = re.compile(r"^\s*data:", re.IGNORECASE)
_IMAGE_URL = re.compile(
    r"^\s*(?:[a-z][a-z0-9+.-]*:)?[^?#]*\.(png|jpe?g|webp|gif|bmp|tiff?|heic|avif|svg)(?:[?#].*)?$",
    re.IGNORECASE,
)
# Coordinates written into a string ("x=512", "y: 300", "512px").
_COORDINATE_TEXT = re.compile(r"(?:\b[xy]\s*[=:]\s*-?\d)|(?:\b\d+(?:\.\d+)?\s*px\b)", re.IGNORECASE)


class GazeRecordRefused(ValueError):
    """A record Agent Harbor refuses. `code` is one of: coordinates, image,
    unknown_field, missing_field, bad_value, unresolvable_ref, kind_mismatch."""

    def __init__(self, code: str, detail: str):
        super().__init__(f"{code}: {detail}")
        self.code = code
        self.detail = detail


@dataclass(frozen=True)
class SemanticObject:
    """What a resolver knows about a `ref` on a page: its kind, the label the
    front-end shows, and its height in lines (for the hit rate by object
    height, Eye-Tracking.md "How quality is computed"; None when the object
    has no lines, such as a button)."""

    ref: str
    kind: str
    label: str
    lines: int | None = None


@dataclass(frozen=True)
class ResolutionContext:
    """The session and page a record's `ref` is resolved against."""

    session_id: str
    page_id: str


class RefResolver(Protocol):
    """Resolves a `ref` for one session and page; None when it cannot."""

    def resolve(self, ref: str, context: ResolutionContext) -> SemanticObject | None: ...


@dataclass(frozen=True)
class GazeRecord:
    start_ms: int
    end_ms: int
    ref: str
    kind: str
    label: str
    dwell_ms: int
    scrolled: bool
    source: str
    quality: float

    def to_json(self) -> dict[str, Any]:
        """The record as the JSON object the spec's interface describes."""
        return asdict(self)


def _normalised(name: str) -> str:
    return re.sub(r"[^a-z0-9]", "", name.lower())


def classify_field_name(name: str) -> str:
    """'coordinates', 'image' or 'unknown' for a field outside the record."""
    n = _normalised(name)
    if _IMAGE_NAME.match(n):
        return "image"
    if _COORDINATE_NAME.match(n) or _COORDINATE_PART.search(n):
        return "coordinates"
    return "unknown"


def _check_string(field: str, value: Any, max_chars: int) -> str:
    if not isinstance(value, str):
        if isinstance(value, (bytes, bytearray, memoryview)):
            raise GazeRecordRefused("image", f"{field} carries binary data")
        raise GazeRecordRefused("bad_value", f"{field} must be a string")
    if _DATA_URI.match(value):
        raise GazeRecordRefused("image", f"{field} is a data: URI (an embedded blob)")
    if _IMAGE_URL.match(value):
        raise GazeRecordRefused("image", f"{field} names an image ({value!r})")
    if _COORDINATE_TEXT.search(value):
        raise GazeRecordRefused("coordinates", f"{field} spells out a coordinate ({value!r})")
    if not value.strip():
        raise GazeRecordRefused("bad_value", f"{field} is empty")
    if len(value) > max_chars:
        raise GazeRecordRefused("bad_value", f"{field} is longer than {max_chars} characters")
    return value


def _check_number(field: str, value: Any, *, integral: bool) -> float:
    # bool is an int subclass in Python; a boolean is not a time or a quality.
    if isinstance(value, bool) or not isinstance(value, (int, float)):
        if isinstance(value, (list, tuple, dict)):
            raise GazeRecordRefused("coordinates", f"{field} is a {type(value).__name__}, not a number")
        raise GazeRecordRefused("bad_value", f"{field} must be a number")
    if not math.isfinite(value):
        raise GazeRecordRefused("bad_value", f"{field} must be finite")
    if integral and value != int(value):
        raise GazeRecordRefused("bad_value", f"{field} must be whole milliseconds")
    return value


def validate_record(obj: Mapping[str, Any], resolver: RefResolver, context: ResolutionContext) -> GazeRecord:
    """Return the record, or raise GazeRecordRefused.

    Checked in this order, so that the most important reason is the one
    reported: fields outside the interface (coordinates and images first),
    missing fields, each field's type and range, then the `ref` against the
    resolver for `context` (and its kind against the resolved object's).
    """
    if not isinstance(obj, Mapping):
        raise GazeRecordRefused("bad_value", "a gaze record is a JSON object")
    extra = [k for k in obj if k not in FIELDS]
    if extra:
        # Report coordinates and images ahead of merely unknown fields.
        ranked = sorted(extra, key=lambda k: ({"coordinates": 0, "image": 1}.get(classify_field_name(str(k)), 2), str(k)))
        worst = ranked[0]
        cls = classify_field_name(str(worst))
        code = cls if cls != "unknown" else "unknown_field"
        raise GazeRecordRefused(code, f"field {worst!r} is not part of the gaze record (extra: {sorted(map(str, extra))})")
    missing = [k for k in FIELDS if k not in obj]
    if missing:
        raise GazeRecordRefused("missing_field", f"missing {missing}")

    start = _check_number("start_ms", obj["start_ms"], integral=True)
    end = _check_number("end_ms", obj["end_ms"], integral=True)
    dwell = _check_number("dwell_ms", obj["dwell_ms"], integral=True)
    quality = _check_number("quality", obj["quality"], integral=False)
    if start < 0:
        raise GazeRecordRefused("bad_value", "start_ms is negative")
    if end < start:
        raise GazeRecordRefused("bad_value", "end_ms is before start_ms")
    if dwell < 0 or dwell > end - start:
        raise GazeRecordRefused("bad_value", f"dwell_ms {dwell} is outside [0, end_ms - start_ms = {end - start}]")
    if not 0.0 <= quality <= 1.0:
        raise GazeRecordRefused("bad_value", f"quality {quality} is outside [0, 1]")
    if not isinstance(obj["scrolled"], bool):
        raise GazeRecordRefused("bad_value", "scrolled must be a boolean")
    kind = obj["kind"]
    if kind not in KINDS:
        raise GazeRecordRefused("bad_value", f"kind {kind!r} is not one of {KINDS}")
    source = obj["source"]
    if source not in SOURCES:
        raise GazeRecordRefused("bad_value", f"source {source!r} is not one of {SOURCES}")
    label = _check_string("label", obj["label"], MAX_LABEL_CHARS)
    ref = _check_string("ref", obj["ref"], MAX_REF_CHARS)

    resolved = resolver.resolve(ref, context)
    if resolved is None:
        raise GazeRecordRefused(
            "unresolvable_ref", f"ref {ref!r} does not resolve for session {context.session_id!r}, page {context.page_id!r}"
        )
    if resolved.kind != kind:
        raise GazeRecordRefused("kind_mismatch", f"ref {ref!r} is a {resolved.kind}, the record says {kind}")

    return GazeRecord(
        start_ms=int(start),
        end_ms=int(end),
        ref=ref,
        kind=kind,
        label=label,
        dwell_ms=int(dwell),
        scrolled=obj["scrolled"],
        source=source,
        quality=float(quality),
    )


def validate_context(records: list[Mapping[str, Any]], resolver: RefResolver, context: ResolutionContext) -> list[GazeRecord]:
    """Validate an utterance's gaze context: every record, and that no two
    records of the same gaze source overlap in time.

    The overlap rule is this PoC's, not the spec's: one source's gaze is at
    one place at a time, so two overlapping records from one tracker, webcam
    or OS gaze API mean a broken adapter. Baseline signals (selection, cursor,
    viewport) are not gaze and may overlap each other and themselves (a
    selection can stay while the cursor moves). Proposed for the spec in
    README.md "Spec gaps".
    """
    out = [validate_record(r, resolver, context) for r in records]
    by_source: dict[str, list[GazeRecord]] = {}
    for r in out:
        if r.source in GAZE_SOURCES:
            by_source.setdefault(r.source, []).append(r)
    for source, recs in by_source.items():
        recs = sorted(recs, key=lambda r: (r.start_ms, r.end_ms))
        for a, b in zip(recs, recs[1:]):
            if b.start_ms < a.end_ms:
                raise GazeRecordRefused(
                    "bad_value",
                    f"two {source} records overlap: {a.ref} [{a.start_ms}, {a.end_ms}] and {b.ref} [{b.start_ms}, {b.end_ms}]",
                )
    return sorted(out, key=lambda r: (r.start_ms, r.end_ms, r.source, r.ref))


class FixtureResolver:
    """A resolver over fixture pages: {session_id: {page_id: {ref: object}}}.

    The fixture stands in for what the front-end shows (the WebUI's
    `data-ah-ref` elements, the editor's visible lines); the real resolver is
    FES-M16's (README.md "What FES-M16 would carry").
    """

    def __init__(self, pages: Mapping[str, Mapping[str, Mapping[str, SemanticObject]]]):
        self._pages = pages

    @classmethod
    def from_json(cls, data: Mapping[str, Any]) -> FixtureResolver:
        pages: dict[str, dict[str, dict[str, SemanticObject]]] = {}
        for session_id, session in data["sessions"].items():
            for page_id, page in session["pages"].items():
                objs = {}
                for o in page["objects"]:
                    if o["kind"] not in KINDS:
                        raise ValueError(f"fixture object {o['ref']!r} has kind {o['kind']!r}")
                    objs[o["ref"]] = SemanticObject(o["ref"], o["kind"], o["label"], o.get("lines"))
                pages.setdefault(session_id, {})[page_id] = objs
        return cls(pages)

    def resolve(self, ref: str, context: ResolutionContext) -> SemanticObject | None:
        return self._pages.get(context.session_id, {}).get(context.page_id, {}).get(ref)
