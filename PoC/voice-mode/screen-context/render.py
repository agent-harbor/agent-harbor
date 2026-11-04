# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Synthetic Retina screenshots with known text, for OCR timing and accuracy.

Each scene is drawn at 2880x1800 (a 1440x900 @2x screen) with the fonts macOS
apps use (Menlo for code and terminals, Helvetica Neue for UI chrome), and the
exact strings drawn are kept as the ground truth. Scenes:

  editor    VS Code-like window: file tree, tabs, line numbers, highlighted code
  terminal  dark terminal with a shell prompt, `git log` and a test run
  filelist  Finder-like list view: name, date modified, size, kind

`render_all(outdir)` writes <scene>.png plus window-sized crops and a 1x
downscale, and returns {name: {"path", "truth", "size"}}.
"""

from __future__ import annotations

import datetime as dt
import os
import subprocess
from pathlib import Path

from PIL import Image, ImageDraw, ImageFont
from pygments import lex
from pygments.lexers import PythonLexer
from pygments.token import Token

W, H = 2880, 1800
MENLO = "/System/Library/Fonts/Menlo.ttc"
UI = "/System/Library/Fonts/HelveticaNeue.ttc"
HERE = Path(__file__).resolve().parent
REPO = HERE.parents[2]


def font(path: str, size: int) -> ImageFont.FreeTypeFont:
    return ImageFont.truetype(path, size)


class Canvas:
    """Draws text and remembers it, line by line, as ground truth."""

    def __init__(self, bg: str) -> None:
        self.img = Image.new("RGB", (W, H), bg)
        self.d = ImageDraw.Draw(self.img)
        self.truth: list[str] = []
        self.boxes: list[tuple[float, float, str, ImageFont.FreeTypeFont]] = []

    def text(self, xy, s, fnt, fill, record=True):
        self.d.text(xy, s, font=fnt, fill=fill)
        if record and s.strip():
            self.record(xy, s, fnt)

    def record(self, xy, s, fnt):
        self.truth.append(s.strip())
        self.boxes.append((xy[0], xy[1], s, fnt))

    def truth_in(self, box) -> list[str]:
        """Strings inside box (x0, y0, x1, y1), cut where they leave it on the right."""
        x0, y0, x1, y1 = box
        out = []
        for x, y, s, fnt in self.boxes:
            if not (x0 <= x < x1 and y0 <= y and y + fnt.size <= y1):
                continue
            while s and x + fnt.getlength(s) > x1:
                s = s[:-1]
            if s.strip():
                out.append(s.strip())
        return out

    def rect(self, box, fill):
        self.d.rectangle(box, fill=fill)


def _source_lines(n: int) -> list[str]:
    src = (HERE / "bench.py").read_text().splitlines()
    # A dense stretch of real code, not the module docstring.
    start = next(i for i, line in enumerate(src) if line.startswith("def "))
    return [line.rstrip() for line in src[start : start + n]]


PY_COLORS = {
    Token.Keyword: "#0000ff",
    Token.Name.Builtin: "#267f99",
    Token.Name.Function: "#795e26",
    Token.Name.Class: "#267f99",
    Token.Literal.String: "#a31515",
    Token.Literal.Number: "#098658",
    Token.Comment: "#008000",
    Token.Operator: "#000000",
}


def _color(tok) -> str:
    while tok is not Token:
        if tok in PY_COLORS:
            return PY_COLORS[tok]
        tok = tok.parent
    return "#1f1f1f"


def editor() -> Canvas:
    c = Canvas("#ffffff")
    ui, ui_b, mono = font(UI, 24), font(UI, 22), font(MENLO, 26)
    line_h = 39
    # Title bar, activity bar, side bar, tab bar, status bar.
    c.rect((0, 0, W, 56), "#dddddd")
    c.text((1180, 14), "bench.py — screen-context", ui, "#333333")
    c.rect((0, 56, 96, H), "#2c2c2c")
    c.rect((96, 56, 560, H), "#f3f3f3")
    c.text((124, 76), "EXPLORER", ui_b, "#616161")
    c.text((124, 120), "VOICE-MODE", ui_b, "#383838")
    tree = ["brain", "conductor", "livekit", "moshi", "pipecat", "rust-call-core",
            "screen-context", "  .envrc", "  bench.py", "  flake.nix", "  pyproject.toml",
            "  README.md", "  render.py", "speech", "talker", "wake-and-voice-id",
            "conductor-design.md", "flake.nix", "README.md"]
    for i, name in enumerate(tree):
        y = 164 + i * 40
        if name.strip() == "bench.py":
            c.rect((96, y - 6, 560, y + 34), "#cce4f7")
        c.text((140 + (20 if name.startswith("  ") else 0), y), name.strip(), ui, "#383838")
    c.rect((560, 56, W, 112), "#ececec")
    c.rect((560, 56, 820, 112), "#ffffff")
    c.text((590, 70), "bench.py", ui, "#333333")
    c.text((850, 70), "render.py", ui, "#8a8a8a")
    c.text((1110, 70), "README.md", ui, "#8a8a8a")
    c.rect((0, H - 44, W, H), "#007acc")
    c.text((30, H - 38), "voice-mode", ui_b, "#ffffff")
    c.text((2300, H - 38), "Ln 42, Col 17   Spaces: 4   UTF-8   Python", ui_b, "#ffffff")
    # Code with line numbers.
    rows = (H - 44 - 130) // line_h
    for i, line in enumerate(_source_lines(rows)):
        y = 130 + i * line_h
        c.text((600, y), f"{i + 1:>3}", mono, "#237893")
        x = 700
        for tok, val in lex(line, PythonLexer()):
            val = val.rstrip("\n")
            if not val:
                continue
            c.text((x, y), val, mono, _color(tok), record=False)
            x += mono.getlength(val)
        if line.strip():
            c.record((700 + mono.getlength(line[: len(line) - len(line.lstrip())]), y), line.strip(), mono)
    return c


def _git_log() -> list[str]:
    try:
        out = subprocess.run(["git", "-C", str(REPO), "log", "--oneline", "-22"],
                             capture_output=True, text=True, check=True).stdout
        return out.splitlines()
    except Exception:  # noqa: BLE001 - outside a checkout: fixed sample
        return [f"{i:07x} chore: sample commit {i}" for i in range(22)]


def terminal() -> Canvas:
    c = Canvas("#1e1e1e")
    mono = font(MENLO, 26)
    lh = 38
    c.rect((0, 0, W, 56), "#323232")
    c.text((1200, 14), "zahary@m1pro: ~/ah/voice-mode — zsh — 180×44", font(UI, 24), "#d0d0d0")
    lines: list[tuple[str, str]] = [("$ git log --oneline -22", "#87d75f")]
    lines += [(l[:150], "#d0d0d0") for l in _git_log()]
    lines += [("$ cargo test -p ah-voice-call-core --quiet", "#87d75f"),
              ("running 14 tests", "#d0d0d0")]
    tests = ["turn_detector_flushes_on_silence", "barge_in_cancels_tts", "brain_reply_is_spoken",
             "screen_context_is_attached", "wake_word_requires_voice_id", "transcript_survives_reconnect"]
    lines += [(f"test call::tests::{t} ... ok", "#d0d0d0") for t in tests]
    lines += [("test call::tests::vad_hangover_is_bounded ... FAILED", "#ff5f5f"),
              ("failures:", "#d0d0d0"),
              ("---- call::tests::vad_hangover_is_bounded stdout ----", "#d0d0d0"),
              ("thread 'call::tests::vad_hangover_is_bounded' panicked at src/vad.rs:118:9:", "#d0d0d0"),
              ("assertion `left <= right` failed: hangover 412ms exceeds limit 300ms", "#d0d0d0"),
              ("test result: FAILED. 13 passed; 1 failed; 0 ignored; finished in 0.84s", "#ff5f5f"),
              ("$ ", "#87d75f")]
    for i, (s, col) in enumerate(lines[: (H - 80) // lh]):
        c.text((24, 72 + i * lh), s, mono, col)
    return c


def filelist() -> Canvas:
    c = Canvas("#ffffff")
    ui, ui_s = font(UI, 26), font(UI, 22)
    c.rect((0, 0, W, 104), "#f0f0f0")
    c.text((1300, 30), "agent-harbor", font(UI, 28), "#222222")
    c.rect((0, 104, 440, H), "#ebebeb")
    for i, s in enumerate(["Favorites", "Recents", "Applications", "Desktop", "Documents",
                           "Downloads", "Locations", "iCloud Drive", "Network"]):
        c.text((40, 140 + i * 52), s, ui_s if s in ("Favorites", "Locations") else ui, "#555555")
    cols = [(480, "Name"), (1500, "Date Modified"), (2150, "Size"), (2450, "Kind")]
    for x, s in cols:
        c.text((x, 120), s, ui_s, "#6e6e6e")
    entries = sorted(p for p in REPO.iterdir() if not p.name.startswith("."))[:34]
    for i, p in enumerate(entries):
        y = 170 + i * 46
        if i % 2:
            c.rect((440, y - 8, W, y + 38), "#f5f5f5")
        st = p.stat()
        when = dt.datetime.fromtimestamp(st.st_mtime).strftime("%-d %b %Y at %H:%M")
        size = "--" if p.is_dir() else _size(st.st_size)
        kind = "Folder" if p.is_dir() else (p.suffix[1:].upper() + " file" if p.suffix else "Document")
        for (x, _), s in zip(cols, [p.name, when, size, kind]):
            c.text((x, y), s, ui, "#222222")
    return c


def _size(n: int) -> str:
    for unit in ("bytes", "KB", "MB", "GB"):
        if n < 1000 or unit == "GB":
            return f"{n} {unit}" if unit == "bytes" else f"{n:.1f} {unit}"
        n /= 1000
    return str(n)


def render_all(outdir: Path) -> dict[str, dict]:
    outdir.mkdir(parents=True, exist_ok=True)
    out: dict[str, dict] = {}
    for name, fn in [("editor", editor), ("terminal", terminal), ("filelist", filelist)]:
        c = fn()
        p = outdir / f"{name}-2880x1800.png"
        c.img.save(p)
        out[f"{name}-2880x1800"] = {"path": str(p), "truth": c.truth, "size": [W, H]}
        if name == "editor":
            # A window-sized crop (the code pane and tree), and the same screen at 1x.
            crop = c.img.crop((96, 56, 96 + 1600, 56 + 1000))
            p = outdir / "editor-window-1600x1000.png"
            crop.save(p)
            truth = c.truth_in((96, 56, 96 + 1600, 56 + 1000))
            out["editor-window-1600x1000"] = {"path": str(p), "truth": truth, "size": [1600, 1000]}
            p = outdir / "editor-1x-1440x900.png"
            c.img.resize((W // 2, H // 2), Image.LANCZOS).save(p)
            out["editor-1x-1440x900"] = {"path": str(p), "truth": c.truth, "size": [W // 2, H // 2]}
    return out


if __name__ == "__main__":
    import sys

    res = render_all(Path(sys.argv[1] if len(sys.argv) > 1 else "screens"))
    for k, v in res.items():
        print(k, v["path"], len(v["truth"]), "lines")
    os._exit(0)
