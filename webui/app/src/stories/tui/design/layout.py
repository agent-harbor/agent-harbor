# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Pieces the design directions share: transcript lines, the viewport (stuck to
the bottom while the agent works, anchored while the operator navigates, so
opening a card moves nothing above it), surfaces under the selection, fades and
spinners."""

from __future__ import annotations

from dataclasses import dataclass, field, replace
from typing import Optional

import session as S
from castkit import Canvas, Color, Motion, Roles, Span, Style, mix

BRAILLE = "⠋⠙⠹⠸⠼⠴⠦⠧⠇⠏"  # 10 frames, 80 ms (grok, opencode, gemini, qwen use the same set)
STAR = "✻✶✳✢·✢✳✶"  # the card_running theme spinner, 120 ms


@dataclass
class Line:
    segs: list = field(default_factory=list)  # (col, spans); a negative col right-aligns at -col
    bg: Color = None
    x0: int = 2
    x1: int = 118
    edge: Optional[str] = None  # "▄" / "▀": a half-row edge of a surface whose colour is `edge_fg`
    edge_fg: Color = None
    item: Optional[str] = None
    band: bool = False  # body text sits on a surface (recolour it with `on_band`)
    tint: Optional[tuple] = None  # (x0, x1, colour): a second surface over part of the row

    def paint(self, c: Canvas, row: int) -> None:
        if self.edge:
            c.fill(row, self.x0, self.x1, None, ch=self.edge, fg=self.edge_fg)
        elif self.bg is not None:
            c.fill(row, self.x0, self.x1, self.bg)
        if self.tint and self.tint[2] is not None:
            c.fill(row, self.tint[0], self.tint[1], self.tint[2])
        for col, spans in self.segs:
            if col < 0:
                c.right(row, -col, spans)
            else:
                c.spans(row, col, spans)


def blank(item: Optional[str] = None) -> Line:
    return Line(item=item)


def on_band(st: Style, r: Roles) -> Style:
    """A span drawn on a surface: default text and secondary text take the surface's inks."""
    fg = st.fg
    if fg is None:
        fg = r.on_sheet
    elif fg == r.muted:
        fg = r.muted_sheet
    elif r.ansi and fg == 5:
        fg = 7  # ANSI magenta is under 3:1 on ANSI 0
    return replace(st, fg=fg, faint=False if r.ansi else st.faint)


def recolour(line: Line, fn) -> Line:
    return replace(line, segs=[(col, [(t, fn(st)) for t, st in spans]) for col, spans in line.segs])


def banded(lines: list[Line], bg: Color, r: Roles, x0: int = 2, x1: int = 118) -> list[Line]:
    out = []
    for ln in lines:
        if ln.edge:
            out.append(ln)
            continue
        ln = recolour(ln, lambda st: on_band(st, r))
        out.append(replace(ln, bg=bg if ln.bg is None else ln.bg, x0=x0, x1=x1, band=True))
    return out


def fade(lines: list[Line], p: float, r: Roles) -> list[Line]:
    """New rows rising out of the background: every colour mixed from the background (RGB only)."""
    if p >= 1 or r.ansi:
        return lines

    def f(st: Style) -> Style:
        fg = st.fg
        base = r.fg if fg is None else fg
        if isinstance(base, str):
            under = st.bg if isinstance(st.bg, str) else r.bg
            return replace(st, fg=mix(under, base, 0.25 + 0.75 * p))
        return st

    return [recolour(ln, f) for ln in lines]


def viewport(lines: list[Line], height: int, t: float, motion: Motion, rest_len: int) -> int:
    """The first doc line shown. Bottom-stuck; during navigation anchored on the selection."""
    bottom = max(0, len(lines) - height)
    sel = S.selected(t)
    if S.NAV_START <= t < S.NAV_END and sel:
        first = next((i for i, ln in enumerate(lines) if ln.item == sel), 0)
        rest_bottom = max(0, rest_len - height)
        return max(0, min(rest_bottom, first - 4))
    if S.NAV_END <= t < S.NAV_END + 1.5:
        # Back to the bottom: a smooth scroll, 2 rows per 40 ms (at once without full motion).
        first = next((i for i, ln in enumerate(lines) if ln.item == S.NAV_PATH[-1]), 0)
        start = max(0, min(max(0, rest_len - height), first - 4))
        if not motion.full:
            return bottom
        steps = int((t - S.NAV_END) / motion.interval(40))
        return min(bottom, start + 2 * steps)
    return bottom


def paint_doc(c: Canvas, lines: list[Line], top: int, height: int, offset: int) -> None:
    for i, ln in enumerate(lines[offset : offset + height]):
        ln.paint(c, top + i)


def cursor_cell(t: float, motion: Motion) -> bool:
    """The composer's painted cursor: blinks at 530 ms (steady unless motion is full)."""
    if not motion.full:
        return True
    return int(t / motion.interval(530)) % 2 == 0


def spinner(t: float, motion: Motion, frames: str = BRAILLE, ms: int = 80, t0: float = 0.0) -> str:
    if motion.level == "off":
        return frames[0]
    return frames[motion.frame(t, ms, len(frames), t0)]


def item_lines_count(lines: list[Line], item: str) -> int:
    return sum(1 for ln in lines if ln.item == item)


def kind_mark(tag: str, r: Roles) -> Color:
    return {
        "read": r.marks["cyan"], "search": r.marks["cyan"], "list": r.marks["cyan"],
        "write": r.marks["green"], "update": r.marks["green"], "bash": r.marks["yellow"],
        "agent": r.marks["magenta"], "msg": r.muted, "thought": r.marks["magenta"],
    }.get(tag, r.muted)


def muted(r: Roles, **kw) -> Style:
    return Style(fg=r.muted, faint=r.muted_faint, **kw)


def trunc(text: str, width: int) -> str:
    return text if len(text) <= width else text[: max(0, width - 1)] + "…"


def spans_len(spans: list[Span]) -> int:
    return sum(len(t) for t, _ in spans)
