# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Round 4 (specs/Design-System/TUI-Activity-Design-Directions.md §23+): the
calmer indicator set and the fallback ladder.

Nothing blinks and nothing changes size. Motion is either a glyph cycling in
one cell (the swell, while something runs) or a colour easing in place (the
waiting mark, a row that just landed, a menu about to expire). Round 3's
vocabulary (`harbor.py`) keeps its kind marks; the lamp's flashing
characteristics, the knot and the tide strip are gone.

The fallback ladder (§26): every indicator has a form at each level:

    truecolor  the account's GUI theme in 24-bit colour, Unicode glyphs
    256        the same theme reduced to the xterm 256-colour cube
    16         the terminal's own palette (theme = "terminal", TCT-AREQ2)
    mono       no colour (NO_COLOR): shape and SGR attributes carry every state
    ascii      no Unicode: each glyph's ASCII form, square corners

`level` composes with motion: `ui.motion = reduced` draws each state's static
glyph.
"""

from __future__ import annotations

import unicodedata
from functools import lru_cache

from castkit import Canvas, Motion, Style, contrast, mix, rgb
import harbor
from harbor import Theme

# ----------------------------------------------------------------------------- vocabulary

# The swell: two dots riding a wave across one braille cell (left dot, right dot two steps behind).
_BITS = {(0, 0): 0x01, (0, 1): 0x02, (0, 2): 0x04, (0, 3): 0x40, (1, 0): 0x08, (1, 1): 0x10, (1, 2): 0x20, (1, 3): 0x80}
_HEIGHTS = [3, 2, 1, 0, 0, 1, 2, 3]
SWELL = "".join(chr(0x2800 + _BITS[(0, _HEIGHTS[k])] + _BITS[(1, _HEIGHTS[(k + 2) % 8])]) for k in range(8))
SWELL_ASCII = "_.-''-._"  # the left dot's height, as ASCII
SWELL_REST = "⠤"  # level water: running, with motion reduced
SWELL_MS = 110

VOCABULARY4 = [
    # glyph, name, meaning, ASCII form, fonts lacking it
    (" ".join(SWELL), "the swell", "Something runs now: two dots ride a wave across one braille cell, 8 frames x 110 ms",
     " ".join(SWELL_ASCII), "Liberation Mono"),
    (SWELL_REST, "level water", "Something runs (motion reduced: the swell at rest)", "-", "Liberation Mono"),
    ("◉", "waiting", "The session waits for you; its colour eases (2.4 s), it never blinks", "@", "Liberation Mono"),
    ("◦", "idle", "Nothing runs and nothing waits", "o", ""),
    ("✓", "done", "A turn or step finished", "v", "Liberation Mono, Noto Sans Mono"),
    ("✕", "failed", "A call failed (non-zero exit, error)", "x", "Cascadia Mono, Liberation Mono, Noto Sans Mono"),
    ("◆", "bullet", "A call, thought, monitor or question, in its kind's colour (Dock's bullet; East-Asian "
     "Ambiguous: its ASCII form under a CJK locale)", "*", "Liberation Mono"),
    ("›", "prompt, pointer", "The composer's prompt; the selection pointer", ">", ""),
    ("▸ ▾", "chevrons", "A card that opens: closed, open (the right column, as in Dock)", "> v", "Liberation Mono"),
    ("∙", "separator", "Between items of one line", ".", ""),
    ("▪ ▫", "priority pips", "Priority: lit pips of three", "* .", ""),
    ("▐", "half cell", "Half a cell of the deliverables' waterline (surfaces have square ends)", "(a full cell)", ""),
    ("−", "minus", "Lines removed", "-", ""),
    ("◧ ◨", "sidebar toggles", "The left and right sidebar's toggle (the WebUI's panel-left and panel-right buttons); "
     "on: on the hover surface", "[ ]", "Liberation Mono"),
    ("⏎", "enter", "The Enter key on the composer's send button", "(omitted)", "Liberation Mono, Noto Sans Mono"),
]

AMBIGUOUS_OK = {"◆"}  # Dock's bullet: its ASCII form under a CJK locale (§24)
for _glyphs, *_ in VOCABULARY4:
    for _ch in _glyphs.replace(" ", ""):
        assert unicodedata.east_asian_width(_ch) == "N" or _ch in AMBIGUOUS_OK, (_ch, unicodedata.east_asian_width(_ch))

# Dock's bullet for every kind (the kind is its colour and the verb), a distinct shape for a failure.
KIND_MARK = {k: "◆" for k in list(harbor.KIND_MARK) + ["monitor"]}
KIND_MARK.update(failed="✕", done="✓")
CLOSED, OPEN = "▸", "▾"

# One cell to one cell; block elements become a space painted in the glyph's own colour (square corners).
ASCII = {"◉": "@", "◦": "o", "✓": "v", "✕": "x", "◆": "*", "▸": ">", "▾": "v", "›": ">", "∙": ".", "▪": "*",
         "▫": ".", "−": "-", "⏎": " ", "◧": "[", "◨": "]", SWELL_REST: "-"}
ASCII.update({g: a for g, a in zip(SWELL, SWELL_ASCII)})
BLOCKS = set("▐▗▖▝▘▌▀▄")

LEVELS = ["truecolor", "256", "16", "mono", "ascii"]


# ----------------------------------------------------------------------------- themes per level

def mono_theme() -> Theme:
    """No colour at all (NO_COLOR): every role is the terminal's default; states are shapes and attributes."""
    th = harbor.ansi_theme(True)
    th.id, th.name = "mono", "No colour"
    th.state = {k: None for k in th.state}
    th.kind = {k: None for k in th.kind}
    th.add_ink = th.del_ink = th.ok_ink = th.fail_ink = th.edit_ink = th.link = None
    return th


def theme4(variant: str, level: str = "truecolor") -> Theme:
    """The theme for `variant` at a fallback level. `ascii` is drawn with the 16-colour dark palette."""
    if level == "mono":
        th = mono_theme()
    elif level == "ascii":
        th = harbor.ansi_theme(False)
    elif level == "16":
        th = harbor.ansi_theme(variant == "ansi-light" or (variant != "ansi-dark" and harbor.gui_theme(variant).light))
    else:
        th = harbor.theme_for(variant)
    th.level = level
    th.mono = level == "mono"
    th.ascii = level == "ascii"
    return th


def meta_ink(th: Theme, surfaces, base=None):
    """The right column's ink: a step below the secondary text on an RGB theme (80 % of its contrast on the first
    surface, never under 4.6:1 on any of `surfaces`); ANSI 7 dim on a 16-colour dark page; else the secondary text."""
    base = th.muted if base is None else base
    surfaces = surfaces if isinstance(surfaces, list) else [surfaces]
    if getattr(th, "mono", False):
        return base, False
    if th.ansi:
        return (7, True) if (not th.light and surfaces[0] is None) else (base, False)
    surfaces = [x for x in surfaces if isinstance(x, str)]
    if not isinstance(base, str) or not surfaces:
        return base, False
    target = max(4.6, contrast(base, surfaces[0]) * 0.8)
    best = base
    for step in range(1, 41):
        c = mix(base, surfaces[0], step / 80)
        if contrast(c, surfaces[0]) < target or min(contrast(c, x) for x in surfaces) < 4.6:
            break
        best = c
    return best, False


def meta_style(th: Theme, surface, **kw) -> Style:
    fg, faint = meta_ink(th, surface)
    return Style(fg=fg, faint=faint, **kw)


def sym(th: Theme, uni: str, asc: str) -> str:
    """A glyph with a multi-cell or empty ASCII form, chosen while drawing."""
    return asc if getattr(th, "ascii", False) else uni


# ----------------------------------------------------------------------------- indicators

def swell(t: float, m: Motion, t0: float = 0.0) -> str:
    """Something runs: one cell; reduced motion: level water."""
    if not m.full:
        return SWELL_REST
    return SWELL[m.frame(t, SWELL_MS, 8, t0)]


def ease(th: Theme, colour, surface, t: float, m: Motion, period_ms: float = 2400, floor: float = 3.2) -> object:
    """A colour easing toward `surface` and back (8 steps), never below 3:1 on it; steady unless motion is full."""
    if not m.full or getattr(th, "level", "truecolor") != "truecolor" or not isinstance(colour, str) \
            or not isinstance(surface, str):
        return colour
    deepest = 0.0
    for step in range(1, 11):
        if contrast(mix(colour, surface, step / 20), surface) < floor:
            break
        deepest = step / 20
    period = m.interval(period_ms)
    phase = int(((t % period) / period) * 8)
    depth = [0, 1, 2, 3, 4, 3, 2, 1][phase] / 4
    return mix(colour, surface, deepest * depth)


def state_mark(t: float, state: str, th: Theme, m: Motion, surface, t0: float = 0.0, animate: bool = True):
    """(glyph, style) of a state: working = the swell, waiting = ◉ easing, done ✓, failed ✕, idle ◦."""
    colour = th.state.get(state)
    if state == "working":
        g = swell(t, m, t0) if animate else SWELL_REST
    elif state == "waiting":
        g = "◉"
        if animate:
            colour = ease(th, colour, surface, t, m)
    else:
        g = {"done": "✓", "failed": "✕", "idle": "◦"}[state]
    return g, Style(fg=colour, bold=state in ("waiting", "failed", "done"))


def fade(th: Theme, colour, toward, p: float):
    """`colour` mixed toward `toward` by `p` (RGB themes only; others keep the colour)."""
    if th.ansi or not isinstance(colour, str) or not isinstance(toward, str):
        return colour
    return mix(colour, toward, max(0.0, min(1.0, p)))


# ----------------------------------------------------------------------------- the ladder's last pass

def _cube() -> list:
    levels = [0, 95, 135, 175, 215, 255]
    out = []
    for i in range(216):
        out.append((16 + i, (levels[i // 36], levels[(i // 6) % 6], levels[i % 6])))
    for i in range(24):
        v = 8 + 10 * i
        out.append((232 + i, (v, v, v)))
    return out


CUBE = _cube()
CUBE_HEX = {n: "#%02x%02x%02x" % c for n, c in CUBE}


@lru_cache(maxsize=None)
def nearest256(h: str) -> list:
    r, g, b = rgb(h)
    return [n for _, n in sorted((((r - c[0]) ** 2 * 3 + (g - c[1]) ** 2 * 4 + (b - c[2]) ** 2 * 2), n) for n, c in CUBE)[:12]]


@lru_cache(maxsize=None)
def quantize_pair(fg, bg, floor: float):
    """The 256-colour pair for (fg, bg): the nearest cube colours, the foreground moved just enough to keep
    min(its contrast, floor) on the quantized background."""
    qbg = nearest256(bg)[0] if isinstance(bg, str) else bg
    if not isinstance(fg, str):
        return fg, qbg
    cands = nearest256(fg)
    if not isinstance(qbg, int) or qbg < 16:
        return cands[0], qbg
    want = min(floor, contrast(fg, bg)) if isinstance(bg, str) else floor
    for n in cands:
        if contrast(CUBE_HEX[n], CUBE_HEX[qbg]) >= want - 0.05:
            return n, qbg
    return max(cands, key=lambda n: contrast(CUBE_HEX[n], CUBE_HEX[qbg])), qbg


def degrade(c: Canvas, th: Theme) -> Canvas:
    """The frame's last pass for the theme's level: 256-colour cube, no colour, or ASCII only."""
    level = getattr(th, "level", "truecolor")
    if level in ("truecolor", "16"):
        return c
    for row in c.cells:
        for i, (ch, st) in enumerate(row):
            if level == "256":
                if ch in BLOCKS:  # a shape between two surfaces: both quantized as surfaces
                    fg = nearest256(st.fg)[0] if isinstance(st.fg, str) else st.fg
                    bg = nearest256(st.bg)[0] if isinstance(st.bg, str) else st.bg
                else:
                    fg, bg = quantize_pair(st.fg, st.bg, 4.5 if ch.isalnum() else 3.0)
                if (fg, bg) != (st.fg, st.bg):
                    row[i] = (ch, st(fg=fg, bg=bg))
            elif level == "mono":
                if st.fg is not None or st.bg is not None:
                    row[i] = (ch, st(fg=None, bg=None))
            elif level == "ascii":
                if ch in BLOCKS:
                    row[i] = (" ", Style(bg=st.fg if st.fg is not None else st.bg))
                elif ord(ch) > 126:
                    a = ASCII.get(ch, "?")
                    # A mark whose ASCII form is a letter (o v x) is read as text: the text colour, bold.
                    # (ANSI 7 on an ANSI 0 band, where the default foreground is too faint.)
                    row[i] = (a, st(fg=7 if st.bg == 0 else None, bold=True, faint=False) if a.isalnum() else st)
    return c
