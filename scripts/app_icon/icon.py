#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Agent Harbor app-icon master: geometry, colourings, rendering, contrast.

The app icon is the 12-dot diamond from the Agent Harbor logo. Its geometry
comes from the original `electron-app/assets/icon.svg`: a 261x261 viewBox,
dots of radius 23.5, the centre position left empty. This module keeps that
geometry as data and renders the icon for a given colouring, both as SVG (the
vector master the assets ship) and as raster pixels. Every raster asset is
therefore reproducible from one source, never a hand-edited bitmap.

Rasterising uses Pillow alone (it is in the dev shell's `pythonEnv`): circles
and a rounded tile drawn at high resolution, then downsampled with Lanczos
filtering in premultiplied alpha. No SVG renderer is needed, so the
legibility tests run anywhere the dev shell does.

macOS layout follows Apple's app-icon grid: a 1024x1024 canvas carrying an
824x824 rounded-square tile inset 100 px on every side
(https://developer.apple.com/design/human-interface-guidelines/app-icons).
macOS 26 shrinks an icon that does not fill that tile onto a grey tile of
its own. `render_jailed` approximates that treatment for review.

Contrast uses the WCAG 2.x definitions of relative luminance and contrast
ratio (https://www.w3.org/TR/WCAG22/#dfn-contrast-ratio).
"""

from __future__ import annotations

from dataclasses import dataclass

from PIL import Image, ImageChops, ImageDraw

# Dot centres in the master's 261x261 viewBox, top to bottom and left to
# right: the order Brand-Style-Guide.md numbers c1..c12. The centre
# (130.5, 130.5) is intentionally empty.
DOT_CENTRES: tuple[tuple[float, float], ...] = (
    (130.5, 23.5),
    (77.5, 77.5), (130.5, 77.5), (184.5, 77.5),
    (23.5, 130.5), (77.5, 130.5), (184.5, 130.5), (237.5, 130.5),
    (77.5, 184.5), (130.5, 184.5), (184.5, 184.5),
    (130.5, 237.5),
)
DOT_RADIUS = 23.5
MASTER_BOX = 261.0

CANVAS = 1024
TILE_INSET = 100
TILE_SIZE = CANVAS - 2 * TILE_INSET
# Apple's grid uses a continuous-curvature corner. A circular radius of
# 22.5 % of the tile is the usual approximation in SVG and raster tools.
TILE_RADIUS = round(TILE_SIZE * 0.225, 1)
TILE_STROKE_WIDTH = 4

# Representative Dock backdrops. The macOS 26 Dock is translucent, so its
# colour depends on the wallpaper. These are mid values of the light and
# dark appearances over the default wallpapers.
DOCKS = {"light": "#E6E6E8", "dark": "#2A2A2D"}
# The grey tile macOS 26 puts behind an icon that does not fill the grid.
# An approximation, measured from screenshots.
JAIL_TILES = {"light": "#E9E9EC", "dark": "#3C3C40"}
JAIL_SCALE = 0.80


@dataclass(frozen=True)
class Colouring:
    """One colouring of the unchanged 12-dot shape.

    `tile` is None for a transparent, full-bleed icon (the design shipped
    before operator request R29), or one or two colours: a vertical gradient,
    top to bottom, when two. `dots` is one colour, two colours (a gradient
    along the mark's top-left to bottom-right diagonal) or twelve colours
    (one per dot, in c1..c12 order). `mark_scale` is the mark's width as a
    fraction of the tile. `tile_stroke` draws a thin rim that separates a
    dark tile from a dark Dock.
    """

    key: str
    name: str
    tile: tuple[str, ...] | None
    dots: tuple[str, ...]
    mark_scale: float = 0.74
    tile_stroke: str | None = None
    note: str = ""

    @classmethod
    def from_json(cls, data: dict) -> "Colouring":
        tile = data.get("tile")
        return cls(
            key=data["key"],
            name=data["name"],
            tile=tuple(tile) if tile is not None else None,
            dots=tuple(data["dots"]),
            mark_scale=data.get("mark_scale", 0.74),
            tile_stroke=data.get("tile_stroke"),
            note=data.get("note", ""),
        )

    def __post_init__(self) -> None:
        if len(self.dots) not in (1, 2, len(DOT_CENTRES)):
            raise ValueError(f"{self.key}: dots must hold 1, 2 or 12 colours")
        if self.tile is not None and len(self.tile) not in (1, 2):
            raise ValueError(f"{self.key}: tile must hold 1 or 2 colours")
        if not 0 < self.mark_scale <= 1:
            raise ValueError(f"{self.key}: mark_scale must be in (0, 1]")
        for colour in (*self.dots, *(self.tile or ()), *filter(None, [self.tile_stroke])):
            hex_rgb(colour)

    def mark_box(self) -> tuple[float, float]:
        """The mark's top-left offset and side length on the 1024 canvas."""
        if self.tile is None:
            return 0.0, float(CANVAS)
        side = TILE_SIZE * self.mark_scale
        return (CANVAS - side) / 2, side


def hex_rgb(colour: str) -> tuple[int, int, int]:
    c = colour.lstrip("#")
    if len(c) != 6:
        raise ValueError(f"not a #RRGGBB colour: {colour!r}")
    return int(c[0:2], 16), int(c[2:4], 16), int(c[4:6], 16)


def relative_luminance(rgb: tuple[float, float, float]) -> float:
    def channel(v: float) -> float:
        s = v / 255.0
        return s / 12.92 if s <= 0.04045 else ((s + 0.055) / 1.055) ** 2.4

    r, g, b = (channel(v) for v in rgb)
    return 0.2126 * r + 0.7152 * g + 0.0722 * b


def contrast_ratio(a, b) -> float:
    """WCAG contrast ratio of two colours, each '#RRGGBB' or an RGB tuple."""
    la = relative_luminance(hex_rgb(a) if isinstance(a, str) else a)
    lb = relative_luminance(hex_rgb(b) if isinstance(b, str) else b)
    hi, lo = max(la, lb), min(la, lb)
    return (hi + 0.05) / (lo + 0.05)


# --- SVG ------------------------------------------------------------------


def icon_svg(c: Colouring) -> str:
    """The 1024x1024 SVG of colouring `c`."""
    x0, side = c.mark_box()
    k = side / MASTER_BOX
    defs = []
    if c.tile is not None and len(c.tile) == 2:
        defs.append(
            '<linearGradient id="tile" x1="0" y1="0" x2="0" y2="1">'
            f'<stop offset="0" stop-color="{c.tile[0]}"/>'
            f'<stop offset="1" stop-color="{c.tile[1]}"/></linearGradient>'
        )
    if len(c.dots) == 2:
        defs.append(
            f'<linearGradient id="dots" gradientUnits="userSpaceOnUse" '
            f'x1="{x0:g}" y1="{x0:g}" x2="{x0 + side:g}" y2="{x0 + side:g}">'
            f'<stop offset="0" stop-color="{c.dots[0]}"/>'
            f'<stop offset="1" stop-color="{c.dots[1]}"/></linearGradient>'
        )
    out = [
        f'<svg xmlns="http://www.w3.org/2000/svg" width="{CANVAS}" '
        f'height="{CANVAS}" viewBox="0 0 {CANVAS} {CANVAS}">'
    ]
    if defs:
        out.append(f"<defs>{''.join(defs)}</defs>")
    if c.tile is not None:
        fill = "url(#tile)" if len(c.tile) == 2 else c.tile[0]
        # The rim is drawn inside the tile edge so it never grows the icon.
        half = TILE_STROKE_WIDTH / 2 if c.tile_stroke else 0
        stroke = (
            f' stroke="{c.tile_stroke}" stroke-width="{TILE_STROKE_WIDTH}"'
            if c.tile_stroke else ""
        )
        out.append(
            f'<rect x="{TILE_INSET + half:g}" y="{TILE_INSET + half:g}" '
            f'width="{TILE_SIZE - 2 * half:g}" height="{TILE_SIZE - 2 * half:g}" '
            f'rx="{TILE_RADIUS - half:g}" fill="{fill}"{stroke}/>'
        )
    for i, (cx, cy) in enumerate(DOT_CENTRES):
        paint = (
            c.dots[i] if len(c.dots) == 12
            else "url(#dots)" if len(c.dots) == 2
            else c.dots[0]
        )
        out.append(
            f'<circle cx="{x0 + cx * k:.2f}" cy="{x0 + cy * k:.2f}" '
            f'r="{DOT_RADIUS * k:.2f}" fill="{paint}"/>'
        )
    out.append("</svg>\n")
    return "\n".join(out)


# --- Raster ---------------------------------------------------------------


def _solid(size: int, colour: str) -> Image.Image:
    return Image.new("RGBA", (size, size), hex_rgb(colour) + (255,))


def _ramp(size: int, start: float, end: float, axis: str) -> Image.Image:
    """An 'L' image whose value rises 0..255 from `start` to `end` pixels
    along `axis` ('x' or 'y'), clamped outside that span."""
    span = max(end - start, 1e-9)
    values = [round(255 * min(1.0, max(0.0, (i + 0.5 - start) / span))) for i in range(size)]
    line = Image.new("L", (size, 1) if axis == "x" else (1, size))
    line.putdata(values)
    return line.resize((size, size), Image.NEAREST)


def _paint(size: int, colours: tuple[str, ...], ramp: Image.Image | None) -> Image.Image:
    if len(colours) == 1 or ramp is None:
        return _solid(size, colours[0])
    return Image.composite(_solid(size, colours[1]), _solid(size, colours[0]), ramp)


def _render_canvas(c: Colouring, size: int) -> Image.Image:
    """Render `c` onto a transparent `size` x `size` canvas (no downsample)."""
    f = size / CANVAS
    img = Image.new("RGBA", (size, size), (0, 0, 0, 0))
    if c.tile is not None:
        box = [TILE_INSET * f, TILE_INSET * f,
               (TILE_INSET + TILE_SIZE) * f - 1, (TILE_INSET + TILE_SIZE) * f - 1]
        mask = Image.new("L", (size, size), 0)
        ImageDraw.Draw(mask).rounded_rectangle(box, radius=TILE_RADIUS * f, fill=255)
        ramp = _ramp(size, box[1], box[3], "y") if len(c.tile) == 2 else None
        img.paste(_paint(size, c.tile, ramp), (0, 0), mask)
        if c.tile_stroke:
            ImageDraw.Draw(img).rounded_rectangle(
                box, radius=TILE_RADIUS * f, outline=hex_rgb(c.tile_stroke) + (255,),
                width=max(1, round(TILE_STROKE_WIDTH * f)))
    x0, side = c.mark_box()
    k = side / MASTER_BOX * f
    ox = x0 * f
    if len(c.dots) == 12:
        draw = ImageDraw.Draw(img)
        for (cx, cy), colour in zip(DOT_CENTRES, c.dots):
            r = DOT_RADIUS * k
            draw.ellipse([ox + cx * k - r, ox + cy * k - r, ox + cx * k + r, ox + cy * k + r],
                         fill=hex_rgb(colour) + (255,))
        return img
    mask = Image.new("L", (size, size), 0)
    draw = ImageDraw.Draw(mask)
    for cx, cy in DOT_CENTRES:
        r = DOT_RADIUS * k
        draw.ellipse([ox + cx * k - r, ox + cy * k - r, ox + cx * k + r, ox + cy * k + r], fill=255)
    ramp = None
    if len(c.dots) == 2:
        # Diagonal gradient: the mean of a horizontal and a vertical ramp over
        # the mark's box, matching the SVG gradient's 45-degree axis.
        lo, hi = ox, ox + side * f
        ramp = ImageChops.add(_ramp(size, lo, hi, "x"), _ramp(size, lo, hi, "y"), scale=2.0)
    img.paste(_paint(size, c.dots, ramp), (0, 0), mask)
    return img


def _supersample(px: int) -> int:
    # At least the full 1024 canvas, and a whole multiple of the target.
    factor = max(4, -(-CANVAS // px))
    return px * factor


def _downsample(img: Image.Image, px: int) -> Image.Image:
    # Resample in premultiplied alpha, so transparent pixels' colour does
    # not bleed into the edges.
    return img.convert("RGBa").resize((px, px), Image.LANCZOS).convert("RGBA")


def render(c: Colouring, px: int) -> Image.Image:
    """Render colouring `c` as a `px` x `px` RGBA image."""
    if px < 1:
        raise ValueError("px must be positive")
    return _downsample(_render_canvas(c, _supersample(px)), px)


def render_full_bleed(c: Colouring, px: int) -> Image.Image:
    """Render `c` with its tile filling the whole `px` x `px` square.

    Apple's 100 px inset on the 1024 grid is a Dock convention. A favicon
    has no such grid, and at 16 px the inset would waste a fifth of the
    image, so favicons crop the canvas to the tile."""
    if c.tile is None:
        return render(c, px)
    inner = _supersample(px)
    full = round(inner * CANVAS / TILE_SIZE)
    inset = (full - inner) // 2
    canvas = _render_canvas(c, full).crop((inset, inset, inset + inner, inset + inner))
    return _downsample(canvas, px)


def render_jailed(c: Colouring, px: int, tile_colour: str) -> Image.Image:
    """Approximate macOS 26's treatment of an icon that does not fill the
    grid: the whole icon scaled to `JAIL_SCALE` of a plain grey tile."""
    size = _supersample(px)
    f = size / CANVAS
    img = Image.new("RGBA", (size, size), (0, 0, 0, 0))
    box = [TILE_INSET * f, TILE_INSET * f,
           (TILE_INSET + TILE_SIZE) * f - 1, (TILE_INSET + TILE_SIZE) * f - 1]
    ImageDraw.Draw(img).rounded_rectangle(box, radius=TILE_RADIUS * f,
                                          fill=hex_rgb(tile_colour) + (255,))
    inner = round(TILE_SIZE * JAIL_SCALE * f)
    off = (size - inner) // 2
    img.alpha_composite(_render_canvas(c, CANVAS).resize((inner, inner), Image.LANCZOS), (off, off))
    return _downsample(img, px)


def on_backdrop(icon: Image.Image, colour: str) -> Image.Image:
    """Composite an RGBA icon over an opaque backdrop; returns RGB."""
    bg = Image.new("RGBA", icon.size, hex_rgb(colour) + (255,))
    bg.alpha_composite(icon)
    return bg.convert("RGB")


# --- Legibility metrics ---------------------------------------------------


def sample_points(c: Colouring, px: int, *, jailed: bool = False):
    """Dot centres and field points, in pixels, for `c` rendered at `px`.

    Field points are where the background shows through inside the mark's
    square: the empty centre position and the four empty corners of the
    diamond's bounding box. The gaps between neighbouring dots are only 7
    units of the 54-unit pitch, under half a pixel at 32 px, so they blur
    into the dots and cannot stand for the background.
    """
    if jailed:
        side = TILE_SIZE * JAIL_SCALE
        x0 = (CANVAS - side) / 2
    else:
        x0, side = c.mark_box()
    s = px / CANVAS
    k = side / MASTER_BOX

    def to_px(x: float, y: float) -> tuple[float, float]:
        return (x0 + x * k) * s, (x0 + y * k) * s

    centres = [to_px(cx, cy) for cx, cy in DOT_CENTRES]
    lo, hi = DOT_RADIUS, MASTER_BOX - DOT_RADIUS
    field = [to_px(MASTER_BOX / 2, MASTER_BOX / 2)] + [
        to_px(x, y) for x in (lo, hi) for y in (lo, hi)
    ]
    return centres, field


def _mean(img: Image.Image, points) -> tuple[float, float, float]:
    w, h = img.size
    acc = [0.0, 0.0, 0.0]
    for x, y in points:
        p = img.getpixel((min(w - 1, int(x)), min(h - 1, int(y))))
        for i in range(3):
            acc[i] += p[i]
    return tuple(v / len(points) for v in acc)


def mark_contrast(img: Image.Image, c: Colouring, *, jailed: bool = False) -> float:
    """WCAG contrast between the mean colour at the dot centres and the mean
    colour of the empty field inside the mark, on an opaque RGB render.

    Measured on rendered pixels, so anti-aliasing at small sizes counts
    against the icon exactly as it does in the Dock."""
    centres, field = sample_points(c, img.size[0], jailed=jailed)
    return contrast_ratio(_mean(img, centres), _mean(img, field))


def tile_contrast(img: Image.Image, dock: str) -> float:
    """WCAG contrast between the tile's edge (sampled just inside the middle
    of each side, clear of the rounded corners) and the Dock: how well the
    icon's outline stands apart from the Dock."""
    px = img.size[0]
    inset = TILE_INSET * px / CANVAS
    lo, mid, hi = int(inset) + 1, px // 2, px - int(inset) - 2
    return contrast_ratio(_mean(img, [(mid, lo), (mid, hi), (lo, mid), (hi, mid)]), dock)


def dock_contrast(c: Colouring, px: int = 32) -> dict[str, float]:
    """`mark_contrast` of `c` rendered at `px` on each Dock backdrop."""
    icon = render(c, px)
    return {name: mark_contrast(on_backdrop(icon, colour), c) for name, colour in DOCKS.items()}
