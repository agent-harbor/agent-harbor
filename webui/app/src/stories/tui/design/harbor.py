# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Round 3 (specs/Design-System/TUI-Activity-Design-Directions.md §16+): Agent
Harbor's own indicator vocabulary, the colour roles from the GUI themes, and
the widgets both TUI versions (nested, native multiplexer) draw with.

Every glyph is East-Asian-width Neutral (never ambiguous, so it is one cell
in every terminal and locale) and is in JetBrains Mono, DejaVu Sans Mono
(and so Menlo, which derives from it), Cascadia Mono and Iosevka unless the
table says otherwise; `VOCABULARY` lists each with its meaning and an ASCII
fallback, and `generate3.py` writes it to `vocabulary.json` for the stories.

Indicators, all informative:
- the lamp ◉/◦ shows a session's or a turn's state by a light characteristic
  (as lighthouses identify themselves): Fl(2) working, Q waiting for you, F
  done, Oc failed; the shape alone (lit ◉, eclipsed ◦) carries it without colour;
- the knot: one quadrant pixel tracing a figure-eight over two cells
  (8 frames, 90 ms) while a call runs;
- kind marks: small triangles whose direction is the data's direction
  (◂ in, ▸ out, ▹ changed out, ◃ removed, ▿ sounding/search, ▴ launched/run),
  ▻ a sub-agent, ◌ thinking;
- the waterline: a bar of background cells with a half-cell step (▐) for
  bounded progress (context, a sub-agent's steps, the plan);
- the tide strip: the turn over time, each event its kind mark at its time,
  the head the lamp;
- hulls: surfaces with half-cell rounded corners (▗ ▖ ▝ ▘ and ▐), no lines.
"""

from __future__ import annotations

from dataclasses import dataclass, field

from castkit import Color, Motion, Style, contrast, mix, solve
import gui_themes

# ----------------------------------------------------------------------------- vocabulary

VOCABULARY = [
    # glyph, name, meaning, ascii fallback, fonts lacking it
    ("◉", "lamp, lit", "A session or turn is live; flashes its state's characteristic", "@", "Liberation Mono"),
    ("◦", "lamp, eclipsed", "The dark phase of a characteristic; at rest: idle", "o", ""),
    ("▘ ▝ ▗ ▖", "the knot", "A call is running: one quadrant traces a figure-eight over two cells, 8 frames x 90 ms",
     "- \\ | /", "Liberation Mono"),
    ("◂", "read", "Data flows in: a file read", "<", "Liberation Mono"),
    ("▸", "write", "Data flows out: a file written", ">", "Liberation Mono"),
    ("▹", "edit", "Changes flow out: a file edited (outline: partial)", ">", "Liberation Mono"),
    ("◃", "delete", "A file removed (outline, inward)", "<", "Liberation Mono"),
    ("▿", "search", "Sounding: grep, find, a search", "v", "Liberation Mono"),
    ("▴", "run", "A command launched", "^", "Liberation Mono"),
    ("▻", "sub-agent", "A sub-agent (a pilot boat) dispatched", ">>", "Liberation Mono"),
    ("◌", "thought", "Thinking (fog: not yet words)", "~", ""),
    ("✓", "done", "A turn or step finished", "v", "Liberation Mono, Noto Sans Mono"),
    ("✕", "failed", "A call failed (non-zero exit, error)", "x", "Cascadia Mono, Liberation Mono, Noto Sans Mono"),
    ("›", "prompt / closed", "The composer's prompt; a closed card's disclosure", ">", ""),
    ("⌄", "open", "An open card's disclosure", "v", "Cascadia Mono, Liberation Mono, Noto Sans Mono"),
    ("∙", "separator", "Between items of one line", ".", ""),
    ("▪ ▫", "priority pips", "Priority: lit pips (▪) of three", "* .", ""),
    ("▐", "waterline step", "Half a cell of a progress bar; a hull's left edge", "|", ""),
    ("▗ ▖ ▝ ▘", "hull corners", "Half-cell rounded corners of a surface", "(none: square corners)", "Liberation Mono"),
    ("−", "minus", "Lines removed", "-", ""),
    ("⏎", "enter", "The Enter key in hints (send, open)", "Enter", "Liberation Mono, Noto Sans Mono"),
]


def _check_neutral() -> None:
    """Every vocabulary glyph is one cell everywhere: East Asian Width Neutral, never Ambiguous."""
    import unicodedata

    for glyphs, *_ in VOCABULARY:
        for ch in glyphs.replace(" ", ""):
            assert unicodedata.east_asian_width(ch) == "N", (ch, unicodedata.east_asian_width(ch))


_check_neutral()

KIND_MARK = {"read": "◂", "write": "▸", "edit": "▹", "delete": "◃", "search": "▿", "run": "▴", "agent": "▻",
             "thought": "◌", "failed": "✕", "done": "✓"}

# The knot: a figure-eight over 4x2 quadrant pixels (two cells).
KNOT_PATH = [(0, 1), (0, 0), (1, 0), (2, 1), (3, 1), (3, 0), (2, 0), (1, 1)]
QUAD = {(0, 0): "▘", (1, 0): "▝", (0, 1): "▖", (1, 1): "▗"}

# Light characteristics: (period s, [(on_from, on_to), ...]).
CHARACTERISTIC = {
    "working": (2.4, [(0.0, 0.2), (0.4, 0.6)]),  # Fl(2) 2.4 s
    "waiting": (1.0, [(0.0, 0.5)]),  # Q: quick, 60 a minute
    "done": (1.0, [(0.0, 1.0)]),  # F: fixed
    "failed": (3.0, [(0.0, 2.4)]),  # Oc: occulting
    "idle": (1.0, []),  # dark
}


# ----------------------------------------------------------------------------- roles

@dataclass
class Theme:
    id: str
    name: str
    light: bool
    ansi: bool
    page: Color
    card: Color
    raised: Color
    inset: Color
    input: Color
    hover: Color
    chrome: Color
    text: Color
    secondary: Color
    muted: Color
    heading: Color
    link: Color
    state: dict = field(default_factory=dict)  # working/waiting/done/failed/idle -> lamp colour
    kind: dict = field(default_factory=dict)  # kind -> mark colour
    user: Color = None  # the user's bubble
    add_bg: Color = None
    del_bg: Color = None
    add_ink: Color = None
    del_ink: Color = None
    ok_ink: Color = None  # a command's name when it succeeded (text: 4.5:1)
    fail_ink: Color = None  # ... when it failed; "exit 1"
    edit_ink: Color = None  # the M marker
    waiting_bg: Color = None
    # hex values of every surface, for the contrast solver
    surfaces: list = field(default_factory=list)


def gui_theme(theme_id: str) -> Theme:
    tok = gui_themes.resolve(theme_id)
    name, base = gui_themes.THEMES[theme_id]
    light = base == "light"
    page, card = tok["surface-page"], tok["surface-card"]
    raised, inset = tok["surface-elevated"], tok["surface-inset"]
    hover = tok["surface-hover"]
    inp = tok.get("surface-input", card)
    chrome = tok.get("surface-section", card)
    if inp == page:
        inp = mix(page, tok["text-primary"], 0.06)
    if chrome == page:
        chrome = mix(page, tok["text-primary"], 0.04)
    brand = tok["brand-primary"]
    user = mix(card, brand, 0.12 if not light else 0.08)
    waiting_bg = mix(card, tok["status-waiting"], 0.16 if not light else 0.12)
    add_bg = mix(inset, tok["status-success"], 0.18 if not light else 0.14)
    del_bg = mix(inset, tok["status-error"], 0.18 if not light else 0.12)
    surfaces = [page, card, raised, inset, inp, hover, chrome, user, waiting_bg, add_bg, del_bg]
    extreme = "#000000" if light else "#ffffff"
    t = tok["text-primary"]

    def ink(c, target=4.5):
        return solve(c, surfaces, target, extreme)

    def mark(c):
        return solve(c, surfaces, 3.0, extreme)

    th = Theme(
        id=theme_id, name=name, light=light, ansi=False,
        page=page, card=card, raised=raised, inset=inset, input=inp, hover=hover, chrome=chrome,
        text=ink(t), secondary=ink(tok["text-secondary"]), muted=ink(tok["text-muted"]),
        heading=ink(tok.get("text-heading", t)), link=ink(brand),
        user=user, add_bg=add_bg, del_bg=del_bg, waiting_bg=waiting_bg, surfaces=surfaces,
    )
    th.state = {"working": mark(tok["status-active"]), "waiting": mark(tok["status-waiting"]),
                "done": mark(tok["status-success"]), "failed": mark(tok["status-error"]), "idle": mark(tok["text-muted"])}
    th.kind = {"read": mark(tok["status-active"]), "search": mark(tok["status-active"]),
               "write": mark(tok["status-success"]), "edit": mark(tok["status-success"]),
               "delete": mark(tok["status-warning"]), "run": mark(tok["status-waiting"]),
               "agent": mark(tok["status-queued"]), "thought": mark(tok["status-queued"]),
               "failed": mark(tok["status-error"]), "done": mark(tok["status-success"])}
    th.add_ink = ink(tok["status-success"])
    th.del_ink = ink(tok["status-error"])
    th.ok_ink, th.fail_ink = th.add_ink, th.del_ink
    th.edit_ink = ink(tok["status-warning"])
    return th


def ansi_theme(light: bool = False) -> Theme:
    """The terminal-palette fallback (16 colours; TCT-AREQ2): see §9 of the spec for why these indices."""
    if light:
        th = Theme(id="ansi-light", name="Terminal (light)", light=True, ansi=True,
                   page=None, card=None, raised=None, inset=None, input=None, hover=None, chrome=None,
                   text=None, secondary=None, muted=None, heading=None, link=4)
        th.state = {"working": 4, "waiting": 1, "done": 4, "failed": 1, "idle": 8}
        th.kind = {k: 4 for k in KIND_MARK}
        th.kind.update(failed=1, delete=1)
        # Blue and green fail 4.5:1 as text on Latte: letters stay in the default colour.
        th.add_ink, th.del_ink = None, 1
        th.ok_ink, th.fail_ink, th.edit_ink = None, 1, None
        th.link = None
        return th
    th = Theme(id="ansi-dark", name="Terminal (dark)", light=False, ansi=True,
               page=None, card=None, raised=0, inset=None, input=0, hover=None, chrome=0,
               text=None, secondary=7, muted=7, heading=None, link=6, user=0, waiting_bg=0)
    th.state = {"working": 6, "waiting": 3, "done": 2, "failed": 1, "idle": 7}
    th.kind = {"read": 6, "search": 6, "write": 2, "edit": 2, "delete": 3, "run": 3, "agent": 5,
               "thought": 5, "failed": 1, "done": 2}
    th.add_ink, th.del_ink = 2, None
    # Text in a status colour sits on ANSI 0 bands too, where only ANSI 7 is readable.
    th.ok_ink, th.fail_ink, th.edit_ink = None, None, 3
    return th


THEMES3 = ["graphite", "nocturne", "light", "solar-light", "dark", "fjord", "onyx", "charcoal", "dusk",
           "solar-dark", "daylight"]


def theme_for(variant: str) -> Theme:
    if variant == "ansi-dark":
        return ansi_theme(False)
    if variant == "ansi-light":
        return ansi_theme(True)
    return gui_theme(variant)


def on(th: Theme, surface: Color, fg: Color) -> Color:
    """Text colour on a surface: ANSI 0 bands take ANSI 7 for default text (dark fallback)."""
    if th.ansi and not th.light and surface == 0 and fg is None:
        return 7
    return fg


# ----------------------------------------------------------------------------- indicators

def lamp(t: float, state: str, m: Motion, t0: float = 0.0) -> str:
    """The lamp's glyph at `t` for a light characteristic; lit and steady unless motion is full."""
    if not m.full:
        return "◦" if state == "idle" else "◉"
    period, phases = CHARACTERISTIC[state]
    period *= m.factor
    x = (t - t0) % period
    return "◉" if any(a * m.factor <= x < b * m.factor for a, b in phases) else "◦"


def knot(t: float, m: Motion, t0: float = 0.0) -> str:
    """Two cells: one quadrant pixel on a figure-eight, 8 frames, one per 90 ms. Reduced: ▚ (both diagonals: running)."""
    if not m.full:
        return "▚ "
    k = m.frame(t, 90, 8, t0)
    x, y = KNOT_PATH[k]
    cells = [" ", " "]
    cells[x // 2] = QUAD[(x % 2, y)]
    return "".join(cells)


def waterline(frac: float, width: int, th: Theme, fill: Color, track: Color) -> list:
    """A bar of `width` cells with half-cell resolution: filled background, ▐ for the half step."""
    halves = round(max(0.0, min(1.0, frac)) * width * 2)
    out = []
    for i in range(width):
        h = halves - 2 * i
        if h >= 2:
            out.append((" ", Style(bg=fill)))
        elif h == 1:
            out.append(("▐", Style(fg=track, bg=fill)))  # left half filled, right half track
        else:
            out.append((" ", Style(bg=track)))
    return out


def hull(c, top: int, bottom: int, x0: int, x1: int, bg: Color, outer: Color) -> None:
    """A surface from row `top` to `bottom`, columns [x0, x1), with half-cell rounded corners.
    `outer` is what lies around it (the page or a sidebar)."""
    if bg is None:
        return
    for r in range(top, bottom + 1):
        c.fill(r, x0, x1, bg)
        if bg == outer:
            continue
        first, last = r == top, r == bottom
        if first and last:
            c.put(r, x0, "▐", Style(fg=bg, bg=outer))
            c.put(r, x1 - 1, "▐", Style(fg=outer, bg=bg))
        elif first:
            c.put(r, x0, "▗", Style(fg=bg, bg=outer))
            c.put(r, x1 - 1, "▖", Style(fg=bg, bg=outer))
        elif last:
            c.put(r, x0, "▝", Style(fg=bg, bg=outer))
            c.put(r, x1 - 1, "▘", Style(fg=bg, bg=outer))
        else:
            c.put(r, x0, "▐", Style(fg=bg, bg=outer))
            c.put(r, x1 - 1, "▐", Style(fg=outer, bg=bg))


def best_ink(th: Theme, surface, base, target=4.5):
    """`base`, pushed toward the theme's extreme until it meets `target` on `surface` (RGB only)."""
    if th.ansi or not isinstance(base, str) or not isinstance(surface, str):
        return base
    if contrast(base, surface) >= target:
        return base
    return solve(base, [surface], target, "#000000" if th.light else "#ffffff")
