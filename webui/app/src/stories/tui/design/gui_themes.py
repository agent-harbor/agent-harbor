# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The WebUI's colour themes (webui/shared/src/lib/themes.ts) as TUI colour roles.

Reads the theme blocks of webui/app/src/app.css (the `:root` dark block, the
`:root.light` block, and one `[data-theme='<id>']` block per theme, each over
its base) and maps tokens to roles the way specs/TUI-Color-Theme.md TCT-AREQ1
and TCT-AREQ3 do: `base` <- --surface-page, `surface` <- --surface-card,
`surface_selected` <- --surface-hover, `surface_raised` <- --surface-elevated,
`code_bg` <- --surface-inset, `text` <- --text-primary, `muted` <- --text-muted,
and the status roles from the status tokens. Every cell of a cast drawn with
these roles carries a theme colour (the TUI paints the whole screen).

`rgb(r g b / a)` values are composited over the theme's page; `color-mix(...)`
is mixed in sRGB (an approximation of oklab/oklch, close enough for roles).
"""

from __future__ import annotations

import os
import re

APP_CSS = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "..", "..", "app.css")

# id -> (name, base) as in themes.ts
THEMES = {
    "dark": ("Neon Cyan", "dark"),
    "light": ("Figma Clean", "light"),
    "nocturne": ("Nocturne", "dark"),
    "fjord": ("Fjord", "dark"),
    "onyx": ("Onyx", "dark"),
    "graphite": ("Graphite", "dark"),
    "charcoal": ("Charcoal", "dark"),
    "dusk": ("Dusk", "dark"),
    "solar-dark": ("Solar Dark", "dark"),
    "solar-light": ("Solar Light", "light"),
    "daylight": ("Daylight", "light"),
}


def _block(css: str, selector_re: str) -> dict[str, str]:
    m = re.search(selector_re + r"[^{]*\{", css)
    if not m:
        raise KeyError(selector_re)
    depth, i = 1, m.end()
    while depth:
        if css[i] == "{":
            depth += 1
        elif css[i] == "}":
            depth -= 1
        i += 1
    body = re.sub(r"/\*.*?\*/", "", css[m.end() : i - 1], flags=re.S)
    return {k: v.strip() for k, v in re.findall(r"(--[a-z0-9-]+)\s*:\s*([^;]+);", body)}


def _tokens(theme: str) -> dict[str, str]:
    css = open(APP_CSS, encoding="utf-8").read()
    toks = dict(_block(css, r"\n:root,\s*\n:where\(\[data-theme\]\)"))
    if THEMES[theme][1] == "light":
        toks.update(_block(css, r"\n:root\.light,"))
    if theme not in ("dark", "light"):
        toks.update(_block(css, r"\n:root\[data-theme='" + re.escape(theme) + r"'\]"))
    return toks


def _hex(c) -> str:
    return "#%02x%02x%02x" % tuple(max(0, min(255, round(v))) for v in c)


def _rgb(h: str):
    h = h.lstrip("#")
    if len(h) == 3:
        h = "".join(x * 2 for x in h)
    return tuple(int(h[i : i + 2], 16) for i in (0, 2, 4))


def resolve(theme: str) -> dict[str, str]:
    """Every token of the theme that resolves to a colour, as #rrggbb."""
    toks = _tokens(theme)
    out: dict[str, str] = {}

    def val(v: str, depth=0):
        v = v.strip()
        if depth > 12:
            return None
        if re.fullmatch(r"#[0-9a-fA-F]{3}|#[0-9a-fA-F]{6}", v):
            return _rgb(v), 1.0
        m = re.fullmatch(r"var\((--[a-z0-9-]+)(?:,\s*(.+))?\)", v)
        if m:
            if m.group(1) in toks:
                return val(toks[m.group(1)], depth + 1)
            return val(m.group(2), depth + 1) if m.group(2) else None
        m = re.fullmatch(r"rgba?\(\s*(\d+)[ ,]+(\d+)[ ,]+(\d+)\s*(?:[/,]\s*([\d.]+%?))?\s*\)", v)
        if m:
            a = m.group(4)
            alpha = 1.0 if a is None else (float(a[:-1]) / 100 if a.endswith("%") else float(a))
            return (int(m.group(1)), int(m.group(2)), int(m.group(3))), alpha
        if v == "transparent":
            return (0, 0, 0), 0.0
        m = re.fullmatch(r"color-mix\(in [a-z]+,\s*(.+?)\s+([\d.]+)%\s*,\s*(.+?)(?:\s+([\d.]+)%)?\s*\)", v)
        if m:
            a, p, b = val(m.group(1), depth + 1), float(m.group(2)) / 100, val(m.group(3), depth + 1)
            if not a or not b:
                return None
            (ca, aa), (cb, ab) = a, b
            alpha = aa * p + ab * (1 - p)
            if alpha == 0:
                return (0, 0, 0), 0.0
            c = tuple((x * aa * p + y * ab * (1 - p)) / alpha for x, y in zip(ca, cb))
            return c, alpha
        return None

    page = val(toks["--surface-page"])[0]
    for k, v in toks.items():
        r = val(v)
        if r is None:
            continue
        c, a = r
        out[k[2:]] = _hex(tuple(x * a + y * (1 - a) for x, y in zip(c, page)))
    return out


if __name__ == "__main__":
    import sys

    for t in sys.argv[1:] or THEMES:
        r = resolve(t)
        keys = ["surface-page", "surface-card", "surface-hover", "surface-elevated", "surface-inset",
                "surface-input", "text-primary", "text-secondary", "text-muted", "text-heading",
                "border-default", "brand-primary", "status-active", "status-success", "status-error",
                "status-warning", "status-waiting", "status-queued"]
        print(t, " ".join(f"{k.split('-', 1)[1]}={r.get(k)}" for k in keys))
