# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Toolkit for the hand-authored design-direction casts.

specs/Design-System/TUI-Activity-Design-Directions.md (directions D-F) and
TUI-Native-Agent-Study.md. A direction renders the shared session
(`session.py`) to a `Canvas` at any time `t`; `CastWriter` samples those frames
on a fixed tick, diffs each against the previous one and writes only the cells
that changed (plus a region scroll when the transcript moved), as an
asciicast v2 file the stories' `CastPlayer` plays.

Colour roles come in two kinds, as a real TUI would pick them:

- *derived*: the terminal answered OSC 10/11 (and 4) and supports truecolor.
  Surfaces are mixes of its own background and foreground; marks and inks are
  its own ANSI accents, pushed toward the foreground until they meet the
  contrast floors on every surface they sit on (`solve`). So one rule set works
  on any palette, dark or light.
- *ansi*: 16 colours only (no answer, or no truecolor). Roles are ANSI indices
  chosen from what every dark or every light palette in terminal-palettes.ts
  keeps readable.

Only these sequences are written, so the contrast test can replay them:
CUP (H), SGR (m), DECSTBM (r), SU (S), SD (T), ED (2J), DECTCEM, and
synchronized output (?2026).
"""

from __future__ import annotations

import gzip
import json
import math
from dataclasses import dataclass, field, replace
from typing import Callable, Optional, Union

Color = Union[None, int, str]
DEFAULT = -1  # the terminal's default colour, stated (None means "whatever is under it")

# Mirrors webui/app/src/stories/tui/terminal-palettes.ts.
_SOLARIZED = [
    "#073642", "#dc322f", "#859900", "#b58900", "#268bd2", "#d33682", "#2aa198", "#eee8d5",
    "#002b36", "#cb4b16", "#586e75", "#657b83", "#839496", "#6c71c4", "#93a1a1", "#fdf6e3",
]
PALETTES: dict[str, dict] = {
    "catppuccin-mocha": dict(light=False, bg="#1e1e2e", fg="#cdd6f4", ansi=[
        "#45475a", "#f38ba8", "#a6e3a1", "#f9e2af", "#89b4fa", "#f5c2e7", "#94e2d5", "#bac2de",
        "#585b70", "#f38ba8", "#a6e3a1", "#f9e2af", "#89b4fa", "#f5c2e7", "#94e2d5", "#a6adc8"]),
    "catppuccin-latte": dict(light=True, bg="#eff1f5", fg="#4c4f69", ansi=[
        "#5c5f77", "#d20f39", "#40a02b", "#df8e1d", "#1e66f5", "#ea76cb", "#179299", "#acb0be",
        "#6c6f85", "#d20f39", "#40a02b", "#df8e1d", "#1e66f5", "#ea76cb", "#179299", "#bcc0cc"]),
    "solarized-dark": dict(light=False, bg="#002b36", fg="#839496", ansi=_SOLARIZED),
    "solarized-light": dict(light=True, bg="#fdf6e3", fg="#657b83", ansi=_SOLARIZED),
    "xterm": dict(light=False, bg="#000000", fg="#e5e5e5", ansi=[
        "#000000", "#cd0000", "#00cd00", "#cdcd00", "#0000ee", "#cd00cd", "#00cdcd", "#e5e5e5",
        "#7f7f7f", "#ff0000", "#00ff00", "#ffff00", "#5c5cff", "#ff00ff", "#00ffff", "#ffffff"]),
}

# --------------------------------------------------------------------------- colour maths


def rgb(h: str) -> tuple[int, int, int]:
    return int(h[1:3], 16), int(h[3:5], 16), int(h[5:7], 16)


def hexc(c: tuple[float, float, float]) -> str:
    return "#%02x%02x%02x" % tuple(max(0, min(255, round(v))) for v in c)


def mix(a: str, b: str, t: float) -> str:
    """`a` moved toward `b` by `t` (0 = a, 1 = b)."""
    ra, rb = rgb(a), rgb(b)
    return hexc(tuple(x + (y - x) * t for x, y in zip(ra, rb)))


def luminance(h: str) -> float:
    def lin(v: int) -> float:
        c = v / 255
        return c / 12.92 if c <= 0.03928 else ((c + 0.055) / 1.055) ** 2.4

    r, g, b = rgb(h)
    return 0.2126 * lin(r) + 0.7152 * lin(g) + 0.0722 * lin(b)


def contrast(a: str, b: str) -> float:
    la, lb = luminance(a), luminance(b)
    return (max(la, lb) + 0.05) / (min(la, lb) + 0.05)


def solve(color: str, surfaces: list[str], target: float, toward: str) -> str:
    """`color`, moved toward `toward` just far enough to meet `target` on every surface."""
    for step in range(0, 51):
        c = mix(color, toward, step / 50)
        if min(contrast(c, s) for s in surfaces) >= target:
            return c
    return toward


# --------------------------------------------------------------------------- roles


@dataclass
class Roles:
    """What a direction paints with. Colours are None (the terminal default), an ANSI index or #rrggbb."""

    name: str
    palette: str  # the terminal palette the cast is meant for ("ansi-dark"/"ansi-light" for 16 colours)
    ansi: bool
    light: bool
    bg: str  # the palette's background, for maths (cells still use the default)
    fg: str
    muted: Color = None  # secondary text on the page
    muted_faint: bool = False  # draw `muted` with SGR 2 (ANSI dark only)
    on_sheet: Color = None  # body text on a raised surface
    muted_sheet: Color = None  # secondary text on a raised surface
    sheet: Color = None  # raised surface (user turns, composer, dock)
    well: Color = None  # sunken surface (open details)
    select: Color = None  # the selected row
    user: Color = None  # the user's tint
    add_bg: Color = None
    del_bg: Color = None
    marks: dict = field(default_factory=dict)  # kind -> colour, >= 3:1 on the surfaces it sits on
    inks: dict = field(default_factory=dict)  # kind -> colour, >= 4.5:1 (text in that colour)
    grad: list = field(default_factory=list)  # a gradient (2+ stops) for identity effects; RGB only

    def is_dark_band_ok(self) -> bool:
        return self.sheet is not None


ACCENTS = {"red": 1, "green": 2, "yellow": 3, "blue": 4, "magenta": 5, "cyan": 6}


def derived_roles(palette: str, user_hue: str = "magenta", sheet_mix: float = 0.075) -> Roles:
    p = PALETTES[palette]
    bg, fg, light = p["bg"], p["fg"], p["light"]
    extreme = "#000000" if light else "#ffffff"
    dark_bg = luminance(bg) < 0.004
    sheet = mix(bg, fg, sheet_mix + (0.03 if light else 0))
    well = mix(bg, fg, 0.05) if (light or dark_bg) else mix(bg, "#000000", 0.32)
    acc = {k: p["ansi"][i] for k, i in ACCENTS.items()}
    select = mix(bg, acc["blue"], 0.14 if light else 0.2)
    user = mix(bg, acc[user_hue], 0.10 if light else 0.13)
    add_bg = mix(bg, acc["green"], 0.14 if light else 0.17)
    del_bg = mix(bg, acc["red"], 0.12 if light else 0.17)
    surfaces = [bg, sheet, well, select, user, add_bg, del_bg]
    baseline = contrast(fg, bg)
    text_floor = min(4.5, baseline)
    # Body text on raised surfaces: the default fg, made stronger only where a surface would drop it.
    on_sheet = solve(fg, [sheet, user, select, well, add_bg, del_bg], text_floor, extreme)
    # Secondary text: as far toward the background as the floor allows on every surface.
    muted = fg
    for step in range(50, -1, -1):
        c = mix(fg, bg, step / 100)
        if min(contrast(c, s) for s in surfaces) >= text_floor:
            muted = c
            break
    raised = [sheet, user, select, well, add_bg, del_bg]
    muted_sheet = solve(muted, raised, text_floor, extreme)
    marks, inks = {}, {}
    for k, c in acc.items():
        marks[k] = solve(c, surfaces, 3.0, extreme)
        inks[k] = solve(c, surfaces, text_floor, extreme)
    return Roles(
        name=palette, palette=palette, ansi=False, light=light, bg=bg, fg=fg,
        muted=muted, on_sheet=on_sheet, muted_sheet=muted_sheet, sheet=sheet, well=well,
        select=select, user=user, add_bg=add_bg, del_bg=del_bg, marks=marks, inks=inks,
        grad=[marks["magenta"], marks["blue"], marks["cyan"]],
    )


def ansi_roles(light: bool) -> Roles:
    """16 colours. Dark: band ANSI 0 with ANSI 7 text, secondary ANSI 7 + faint on the page only,
    marks from 1/2/3/5/6 (blue fails on xterm). Light: no band carries text, so no bands;
    secondary is the default fg; marks from 0/1/4/8 (green, cyan, yellow fail 3:1)."""
    if not light:
        marks = dict(red=1, green=2, yellow=3, blue=6, magenta=5, cyan=6)
        inks = dict(red=7, green=2, yellow=3, blue=6, magenta=7, cyan=6)
        return Roles(
            name="ansi-dark", palette="ansi-dark", ansi=True, light=False, bg="#000000", fg="#ffffff",
            muted=7, muted_faint=True, on_sheet=7, muted_sheet=7, sheet=0, well=None, select=0,
            user=0, add_bg=None, del_bg=None, marks=marks, inks=inks, grad=[],
        )
    marks = dict(red=1, green=4, yellow=8, blue=4, magenta=4, cyan=4)
    inks = dict(red=None, green=None, yellow=None, blue=None, magenta=None, cyan=None)
    return Roles(
        name="ansi-light", palette="ansi-light", ansi=True, light=True, bg="#ffffff", fg="#000000",
        muted=None, on_sheet=None, muted_sheet=None, sheet=None, well=None, select=None, user=None,
        add_bg=None, del_bg=None, marks=marks, inks=inks, grad=[],
    )


VARIANTS = ["catppuccin-mocha", "catppuccin-latte", "solarized-dark", "solarized-light", "xterm",
            "ansi-dark", "ansi-light"]


def roles_for(variant: str, **kw) -> Roles:
    if variant == "ansi-dark":
        return ansi_roles(False)
    if variant == "ansi-light":
        return ansi_roles(True)
    return derived_roles(variant, **kw)


# --------------------------------------------------------------------------- canvas


@dataclass(frozen=True)
class Style:
    fg: Color = None
    bg: Color = None
    bold: bool = False
    italic: bool = False
    faint: bool = False
    reverse: bool = False
    underline: bool = False

    def __call__(self, **kw) -> "Style":
        return replace(self, **kw)


PLAIN = Style()
_BG_CACHE: dict = {}


def _with_bg(style: Style, bg: Color) -> Style:
    if bg is None:
        return style
    key = (style, bg)
    st = _BG_CACHE.get(key)
    if st is None:
        st = _BG_CACHE[key] = replace(style, bg=bg)
    return st
Span = tuple[str, Style]


class Canvas:
    def __init__(self, cols: int, rows: int):
        self.cols, self.rows = cols, rows
        self.cells = [[(" ", PLAIN) for _ in range(cols)] for _ in range(rows)]

    def put(self, row: int, col: int, text: str, style: Style = PLAIN) -> int:
        if not 0 <= row < self.rows:
            return col
        line = self.cells[row]
        for ch in text:
            if 0 <= col < self.cols:
                # Keep a band's background under text drawn without one.
                st = style if style.bg is not None else _with_bg(style, line[col][1].bg)
                line[col] = (ch, st)
            col += 1
        return col

    def spans(self, row: int, col: int, spans: list[Span]) -> int:
        for text, st in spans:
            col = self.put(row, col, text, st)
        return col

    def fill(self, row: int, c0: int, c1: int, bg: Color, ch: str = " ", fg: Color = None) -> None:
        if not 0 <= row < self.rows:
            return
        cell = (ch, Style(fg=fg, bg=bg))
        line = self.cells[row]
        for c in range(max(0, c0), min(self.cols, c1)):
            line[c] = cell

    def right(self, row: int, end: int, spans: list[Span]) -> None:
        width = sum(len(t) for t, _ in spans)
        self.spans(row, end - width, spans)


def span_len(spans: list[Span]) -> int:
    return sum(len(t) for t, _ in spans)


# --------------------------------------------------------------------------- writer


def _sgr_color(c: Color, fg: bool) -> list[str]:
    if c is None:
        return []
    if c == DEFAULT:
        return ["39" if fg else "49"]
    if isinstance(c, int) and c >= 16:
        return [f"{38 if fg else 48};5;{c}"]  # the 256-colour cube and grey ramp
    if isinstance(c, int):
        base = (30 if fg else 40) if c < 8 else (90 if fg else 100)
        return [str(base + c % 8)]
    r, g, b = rgb(c)
    return [f"{38 if fg else 48};2;{r};{g};{b}"]


def sgr(st: Style) -> str:
    ps = ["0"]
    if st.bold:
        ps.append("1")
    if st.faint:
        ps.append("2")
    if st.italic:
        ps.append("3")
    if st.underline:
        ps.append("4")
    if st.reverse:
        ps.append("7")
    ps += _sgr_color(st.fg, True) + _sgr_color(st.bg, False)
    return "\x1b[" + ";".join(ps) + "m"


class CastWriter:
    """Diffs frames into an asciicast v2 stream; `region` lets a moved transcript scroll instead of redraw."""

    def __init__(self, cols: int, rows: int, title: str, theme: Optional[dict] = None):
        self.cols, self.rows, self.title = cols, rows, title
        self.theme = theme  # asciicast v2 "theme" ({fg, bg}): the colours a cell without one is drawn in
        self.prev: Optional[list] = None
        self.events: list = []

    def mark(self, t: float, label: str) -> None:
        self.events.append([round(t, 3), "m", label])

    def _scroll(self, new: list, region: tuple[int, int]) -> str:
        top, bottom = region
        prev = self.prev
        height = bottom - top + 1
        same = sum(prev[r] == new[r] for r in range(top, bottom + 1))
        best_k, best = 0, same
        for k in list(range(1, height - 2)) + [-k for k in range(1, height - 2)]:
            if k > 0:
                m = sum(prev[top + k + i] == new[top + i] for i in range(height - k))
            else:
                m = sum(prev[top + i] == new[top - k + i] for i in range(height + k))
            if m > best + 2:
                best_k, best = k, m
        if best_k == 0:
            return ""
        blank = [(" ", PLAIN)] * self.cols
        rows = prev[top : bottom + 1]
        if best_k > 0:
            rows = rows[best_k:] + [list(blank) for _ in range(best_k)]
            seq = f"\x1b[0m\x1b[{top + 1};{bottom + 1}r\x1b[{best_k}S\x1b[r"
        else:
            k = -best_k
            rows = [list(blank) for _ in range(k)] + rows[: height - k]
            seq = f"\x1b[0m\x1b[{top + 1};{bottom + 1}r\x1b[{k}T\x1b[r"
        self.prev = prev[:top] + rows + prev[bottom + 1 :]
        return seq

    def frame(self, t: float, canvas: Canvas, region: Optional[tuple[int, int]] = None) -> None:
        new = canvas.cells
        out = []
        if self.prev is None:
            out.append("\x1b[?25l\x1b[0m\x1b[2J")
            self.prev = [[(" ", PLAIN)] * self.cols for _ in range(self.rows)]
        elif region:
            out.append(self._scroll(new, region))
        cur: Optional[Style] = None
        for r in range(self.rows):
            a, b = self.prev[r], new[r]
            if a == b:
                continue
            c = 0
            while c < self.cols:
                if a[c] == b[c]:
                    c += 1
                    continue
                # A run of changes; bridge gaps of up to 3 unchanged cells.
                end = c
                gap = 0
                k = c
                while k < self.cols and gap <= 3:
                    if a[k] != b[k]:
                        end, gap = k, 0
                    else:
                        gap += 1
                    k += 1
                out.append(f"\x1b[{r + 1};{c + 1}H")
                for i in range(c, end + 1):
                    ch, st = b[i]
                    if st != cur:
                        out.append(sgr(st))
                        cur = st
                    out.append(ch)
                c = end + 1
        self.prev = [list(row) for row in new]
        data = "".join(out)
        if data:
            self.events.append([round(t, 3), "o", "\x1b[?2026h" + data + "\x1b[0m\x1b[?2026l"])

    def text(self) -> str:
        events = sorted(self.events, key=lambda e: (e[0], e[1] != "o"))
        head = {"version": 2, "width": self.cols, "height": self.rows, "title": self.title}
        if self.theme:
            head["theme"] = self.theme
        return json.dumps(head) + "\n" + "".join(json.dumps(e, ensure_ascii=False) + "\n" for e in events)

    def dump(self, path: str) -> tuple[int, int]:
        """Writes the cast gzipped (deterministically: no name, mtime 0); returns (raw, written) bytes."""
        raw = self.text().encode()
        data = gzip.compress(raw, compresslevel=9, mtime=0)
        with open(path, "wb") as f:
            f.write(data)
        return len(raw), len(data)


# --------------------------------------------------------------------------- motion


@dataclass
class Motion:
    """ui.motion (full | reduced | off) and ui.motionSpeed (slow | normal | fast)."""

    level: str = "full"
    speed: str = "normal"
    tick: float = 0.02  # the sampling grid, 50 Hz

    @property
    def factor(self) -> float:
        return {"slow": 1.5, "normal": 1.0, "fast": 0.6}[self.speed]

    @property
    def full(self) -> bool:
        return self.level == "full"

    def interval(self, base_ms: float) -> float:
        """An effect's frame interval in seconds, scaled by the speed and snapped to the tick."""
        s = base_ms / 1000 * self.factor
        return max(self.tick, round(s / self.tick) * self.tick)

    def frame(self, t: float, base_ms: float, n: int, t0: float = 0.0) -> int:
        return int(max(0.0, t - t0) / self.interval(base_ms)) % n

    def progress(self, t: float, t0: float, base_ms: float) -> float:
        """0..1 over an effect of `base_ms` that started at t0; 1 at once when motion is not full."""
        if not self.full:
            return 1.0 if t >= t0 else 0.0
        d = base_ms / 1000 * self.factor
        return max(0.0, min(1.0, (t - t0) / d))


# --------------------------------------------------------------------------- text


def wrap(text: str, width: int) -> list[str]:
    out: list[str] = []
    for para in text.split("\n"):
        line = ""
        for word in para.split(" "):
            if line and len(line) + 1 + len(word) > width:
                out.append(line)
                line = word
            else:
                line = word if not line else line + " " + word
        out.append(line)
    return out


def reveal(lines: list[str], n: int) -> list[str]:
    """The first `n` characters of the wrapped `lines` (wrap positions stay where the full text puts them)."""
    out = []
    for line in lines:
        if n <= 0:
            break
        out.append(line[:n])
        n -= len(line) + 1
    return out


RUST_KW = {"use", "pub", "fn", "let", "mod", "impl", "struct", "for", "if", "else", "return", "match", "where"}


def rust_spans(line: str, r: Roles, base: Style) -> list[Span]:
    """Minimal Rust colouring: comments, strings, keywords, macros. Colours are marks/inks of the roles."""
    st = line.lstrip()
    if st.startswith("//"):
        return [(line, base(fg=r.muted if not r.ansi or not r.light else None, italic=True,
                            faint=r.muted_faint and base.bg is None))]
    spans: list[Span] = []
    word = ""
    in_str = False
    buf = ""

    def flush_word():
        nonlocal word
        if not word:
            return
        if word in RUST_KW:
            spans.append((word, base(fg=r.inks["magenta"])))
        elif word.endswith("!"):
            spans.append((word, base(fg=r.inks["blue"])))
        else:
            spans.append((word, base))
        word = ""

    for ch in line:
        if in_str:
            buf += ch
            if ch == '"':
                spans.append((buf, base(fg=r.inks["green"])))
                buf, in_str = "", False
            continue
        if ch == '"':
            flush_word()
            in_str, buf = True, ch
        elif ch.isalnum() or ch in "_!":
            word += ch
        else:
            flush_word()
            spans.append((ch, base))
    flush_word()
    if buf:
        spans.append((buf, base(fg=r.inks["green"])))
    return spans


# --------------------------------------------------------------------------- driver


def run(render: Callable[[float], tuple[Canvas, Optional[tuple[int, int]]]], duration: float,
        marks: list[tuple[float, str]], path: str, title: str, motion: Motion,
        cols: int = 120, rows: int = 40, theme: Optional[dict] = None) -> int:
    w = CastWriter(cols, rows, title, theme)
    n = int(math.ceil(duration / motion.tick))
    for i in range(n + 1):
        t = round(i * motion.tick, 3)
        canvas, region = render(t)
        w.frame(t, canvas, region)
    for t, label in marks:
        w.mark(t, label)
    return w.dump(path)
