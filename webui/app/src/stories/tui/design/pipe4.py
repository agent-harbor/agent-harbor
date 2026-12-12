# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Round 4.3 (TUI-Activity-Design-Directions.md §30): shell commands and
pipelines as the WebUI draws them (activity-feed-gui.md FST-B-20..22, 32, 33;
Agent-Activity-TUI-PRD "Unified Command Display"), made terminal-native.

- One shell-like line: `$` (meta ink), the syntax-highlighted command, each
  stage's command name in its status colour (success, failure, not run in
  italic secondary text, running with its colour easing), the operators
  bold; after each `|` the bytes that flowed through it as an inlay hint (a
  subtle band, the meta ink: `| ~1.2 KB sort`). The overall state is also in
  words on the right (`exit 1`, `stage 2 failed`, `running`).
- Long lines wrap before an operator, continuation lines aligned under the
  first command; a single stage too long for a line wraps between words.
- A stage name or a counter is a clickable item: its panel opens under the
  line (Tide's well): the stage's exit, duration, bytes in and out and its
  output with line numbers, stderr marked `!`; or the pipe's bytes as text,
  or as a hex dump (8-digit offset, 16 bytes per line in two groups of 8, 8
  when narrower, an ASCII column).

Byte counts use the WebUI's one format (webui/shared/src/lib/pipe-bytes.ts
`formatBytes`): exact below 1 KB, about two significant digits above (KB =
1024), `~` when rounded.
"""

from __future__ import annotations

import gzip
import io
import re
import tarfile
from dataclasses import dataclass, field
from typing import Optional

from castkit import Style, mix
from feed3 import ink_on
from harbor import Theme, best_ink
from harbor4 import ease, meta_ink

PREVIEW = 4096  # a panel shows the first 4 KiB


# ----------------------------------------------------------------------------- the model

@dataclass
class Stage:
    cmd: str
    op: Optional[str] = None  # the operator before it: | && || ;
    status: str = "success"  # success | failure | skipped | running
    exit: Optional[int] = 0
    out: Optional[int] = None  # bytes it wrote (into the next pipe, or as the command's output)
    ms: int = 0
    stdout: list = field(default_factory=list)
    stderr: list = field(default_factory=list)
    data: Optional[bytes] = None  # the bytes it wrote into the pipe, when captured


def format_bytes(n: int) -> str:
    """webui/shared/src/lib/pipe-bytes.ts formatBytes, line for line."""
    n = max(0, round(n))
    units = ["B", "KB", "MB", "GB", "TB"]
    if n < 1024:
        return f"{n} B"
    unit, scale = 0, 1
    while unit < len(units) - 1 and n >= scale * 1024:
        unit += 1
        scale *= 1024

    def dec(v):
        return 1 if v < 10 else 0

    value = n / scale
    shown = round(value, dec(value))
    if shown >= 1024 and unit < len(units) - 1:
        unit += 1
        scale *= 1024
        value = n / scale
        shown = round(value, dec(value))
    exact = shown * scale == n
    text = f"{shown:.{dec(shown)}f}" if not exact else (str(int(shown)) if shown == int(shown) else str(shown))
    return f"{'' if exact else '~'}{text} {units[unit]}"


def is_text(data: bytes) -> bool:
    try:
        s = data.decode("utf-8")
    except UnicodeDecodeError:
        return False
    s = re.sub(r"\x1b\[[0-9;]*m", "", s)
    return not any(ord(ch) < 32 and ch not in "\t\n\r" for ch in s)


def _tarball() -> bytes:
    """`git archive HEAD src`: a deterministic little tar of the project's sources."""
    files = {
        "src/lib.rs": "pub mod config;\npub mod slug;\npub mod utils;\n\npub use slug::slugify;\n",
        "src/slug.rs": "//! URL slugs.\n\npub fn slugify(input: &str) -> String {\n    input\n"
                       "        .split(|c: char| !c.is_ascii_alphanumeric())\n        .filter(|w| !w.is_empty())\n"
                       "        .map(str::to_ascii_lowercase)\n        .collect::<Vec<_>>()\n        .join(\"-\")\n}\n",
        "src/main.rs": "fn main() {\n    println!(\"{}\", demo_project::slugify(\"Hello, World\"));\n}\n",
        "src/config.rs": "pub struct Config {\n    pub name: String,\n}\n",
    }
    buf = io.BytesIO()
    with tarfile.open(fileobj=buf, mode="w", format=tarfile.USTAR_FORMAT) as tar:
        for name, text in files.items():
            data = text.encode()
            info = tarfile.TarInfo(name)
            info.size, info.mtime, info.mode, info.uname, info.gname = len(data), 1765180800, 0o644, "", ""
            tar.addfile(info, io.BytesIO(data))
    return buf.getvalue()


TAR = _tarball()
GZ = gzip.compress(TAR, compresslevel=9, mtime=0)
B64 = __import__("base64").b64encode(GZ) + b"\n"

PIPE_TEXT = [  # grep -rhn 'pub fn' src | sed | sort | uniq -c
    Stage("grep -rhn 'pub fn' src", out=412, ms=6,
          data=("1:pub fn main() {\n4:pub fn init() -> Result<(), Box<dyn std::error::Error>> {\n"
                "5:pub fn slugify(input: &str) -> String {\n8:pub fn version() -> &'static str {\n"
                "3:pub fn load(path: &Path) -> Result<Config, Error> {\n9:pub fn save(&self, path: &Path) -> io::Result<()> {\n"
                "12:pub fn name(&self) -> &str {\n").encode()),
    Stage("sed 's/(.*//'", op="|", out=236, ms=2),
    Stage("sort", op="|", out=236, ms=1),
    Stage("uniq -c", op="|", out=164, ms=1, stdout=["1 12:pub fn name", "1 1:pub fn main", "1 3:pub fn load",
                                                     "1 4:pub fn init", "1 5:pub fn slugify", "1 8:pub fn version",
                                                     "1 9:pub fn save"]),
]

PIPE_LONG = [  # wraps at operators
    Stage("rg --json -n 'pub fn' src", out=6_912, ms=9),
    Stage("jq -r 'select(.type==\"match\") | \"\\(.data.path.text):\\(.data.line_number)\"'", op="|", out=118, ms=24),
    Stage("sort -t: -k1,1 -k2,2n", op="|", out=118, ms=1),
    Stage("awk -F: '{print $1}'", op="|", out=84, ms=2),
    Stage("uniq -c", op="|", out=52, ms=1),
    Stage("sort -rn", op="|", out=52, ms=1, stdout=["3 src/config.rs", "2 src/lib.rs", "1 src/slug.rs", "1 src/main.rs"]),
]

PIPE_BIN = [  # a binary pipe
    Stage("git archive HEAD src", out=len(TAR), ms=11, data=TAR),
    Stage("gzip -9", op="|", out=len(GZ), ms=3, data=GZ),
    Stage("base64", op="|", out=len(B64), ms=1, data=B64),
    Stage("wc -c", op="|", out=5, ms=1, stdout=[str(len(B64))]),
]

PIPE_MID = [  # a failed middle stage
    Stage("cat Cargo.toml", out=312, ms=1,
          data=b'[package]\nname = "demo-project"\nversion = "0.1.0"\nedition = "2021"\n\n[dependencies]\n'),
    Stage("toml get - package.name", op="|", status="failure", exit=127, out=0, ms=4,
          stderr=["bash: line 1: toml: command not found"]),
    Stage("tr -d '\"'", op="|", out=0, ms=1),
]

PIPE_AND = [  # a chain whose second command never ran
    Stage("test -f CHANGELOG.md", status="failure", exit=1, out=0, ms=1),
    Stage("cat CHANGELOG.md", op="&&", status="skipped", exit=None, out=None),
]

PIPE_TEST = [  # running in the background: live counters
    Stage("cargo test --workspace 2>&1", out=6_420, ms=6_800),
    Stage("tee target/test.log", op="|", out=6_420, ms=6_800),
    Stage("grep -E '^test result'", op="|", out=41, ms=6_800, stdout=["test result: ok. 12 passed; 0 failed"]),
]


def single(cmd: str, status="success", exit=0, out=None, stdout=(), stderr=()) -> list:
    return [Stage(cmd, status=status, exit=exit, out=out, stdout=list(stdout), stderr=list(stderr))]


# ----------------------------------------------------------------------------- the summary and words

def summary(stages: list, t_frac: float = 1.0) -> tuple:
    """(words, failed?) for the line's right: exit N, stage N failed, running, or the output's size."""
    if any(s.status == "running" for s in stages) and t_frac < 1:
        return "running", False
    last = stages[-1]
    failed = [i for i, s in enumerate(stages) if s.status == "failure"]
    chain = any(s.op in ("&&", "||", ";") for s in stages)
    if failed and (chain or failed[-1] == len(stages) - 1):
        code = stages[failed[-1]].exit
        return f"exit {code}", True
    if failed:
        return f"stage {failed[0] + 1} failed", True
    if last.stdout:
        n = len(last.stdout)
        return f"{n} line{'s' if n != 1 else ''}", False
    return (format_bytes(last.out) if last.out is not None else "exit 0"), False


# ----------------------------------------------------------------------------- styles

class Ink:
    """The command line's styles for a theme (and a surface it sits on)."""

    def __init__(self, th: Theme, bg):
        self.th = th
        mono = getattr(th, "mono", False)
        rgb = not th.ansi and not mono
        page = bg if bg is not None else th.page
        self.text = ink_on(th, th.text, bg)
        self.meta, faint = meta_ink(th, [page, th.hover] if rgb else page)
        self.meta_st = Style(fg=self.meta, faint=faint)
        self.flag = th.secondary if rgb else (ink_on(th, None, bg) if th.ansi else None)
        if rgb:
            self.string = best_ink(th, page, th.kind["thought"])
        elif th.ansi and not th.light:
            self.string = 6 if bg is None else 7  # cyan: magenta is no text colour on Solarized dark
        else:
            self.string = None
        # Names in their status ink (text contrast); on 16 colours red is no text colour on Solarized dark or
        # xterm and blue none on Latte, so a failure is the text colour (bold, with its words) and running cyan.
        self.ok = th.ok_ink if not th.ansi else (2 if (not th.light and bg is None) else self.text)
        self.fail = th.fail_ink if not th.ansi else self.text
        self.skip = th.muted if rgb else (7 if th.ansi and not th.light else None)
        if rgb:
            self.run = best_ink(th, page, th.state["working"])
        else:
            self.run = (6 if bg is None else 7) if th.ansi and not th.light else None
        # The inlay band: a subtle tint of the page; on a 16-colour dark palette ANSI 0; none otherwise.
        if rgb:
            self.band = mix(page, th.text, 0.055 if not th.light else 0.045)
            fg, _ = meta_ink(th, [self.band, th.hover])
            self.inlay = Style(fg=fg, bg=self.band)
        elif th.ansi and not th.light and bg is None:
            self.band = 0
            self.inlay = Style(fg=7, bg=0)
        else:
            self.band = None
            self.inlay = Style(fg=ink_on(th, None, bg), italic=True)
        self.rgb, self.mono, self.page = rgb, mono, page
        self.sel_bg = th.hover if rgb else None


def _tokens(cmd: str) -> list:
    return re.findall(r"""'[^']*'|"(?:\\.|[^"\\])*"|\S+""", cmd)


def stage_spans(st: Stage, i: int, ink: Ink, t: float, m, open_hit, hover_hit) -> list:
    """The stage's tokens as (text, style, hit) pieces; its name is a clickable item ('stage', i)."""
    out = []
    toks = _tokens(st.cmd)
    for k, tok in enumerate(toks):
        if k:
            out.append((" ", Style(), None))
        if k == 0:
            hit = ("stage", i)
            colour = {"success": ink.ok, "failure": ink.fail, "skipped": ink.skip}.get(st.status)
            style = Style(fg=colour, bold=st.status != "skipped", italic=st.status == "skipped")
            if st.status == "running":
                style = Style(fg=ease(ink.th, ink.run, ink.page, t, m, 1600, floor=4.5), bold=True)
            if open_hit == hit:
                style = style(underline=True, bg=ink.sel_bg) if ink.sel_bg is not None else style(underline=True, reverse=True)
            elif hover_hit == hit:
                style = style(underline=True)
            out.append((tok, style, hit))
        elif tok[0] in "'\"":
            # A quoted string, split at its spaces so a long one can wrap between its words.
            for j, word in enumerate(tok.split(" ")):
                if j:
                    out.append((" ", Style(), None))
                out.append((word, Style(fg=ink.string), None))
        elif re.fullmatch(r"\d*[<>]+&?\d*|2>&1", tok):
            out.append((tok, Style(fg=ink.text, bold=True), None))
        elif tok.startswith("-"):
            out.append((tok, Style(fg=ink.flag), None))
        else:
            out.append((tok, Style(fg=ink.text), None))
    return out


def units(stages: list, ink: Ink, t: float, m, frac: float = 1.0, open_hit=None, hover_hit=None) -> list:
    """Each stage with what precedes it (its operator and, after a `|`, the inlay counter) as a list of pieces."""
    out = []
    for i, st in enumerate(stages):
        pieces = []
        if st.op:
            pieces.append((st.op, Style(fg=ink.text, bold=True), None))
            prev = stages[i - 1]
            if st.op == "|" and prev.out is not None:
                hit = ("bytes", i - 1)
                style = ink.inlay
                if open_hit == hit:
                    style = style(underline=True, bg=ink.sel_bg) if ink.sel_bg is not None else style(reverse=True)
                elif hover_hit == hit:
                    style = style(underline=True)
                pieces.append((" ", Style(), None))
                pieces.append((" " + format_bytes(prev.out * frac) + " ", style, hit))
            pieces.append((" ", Style(), None))
        pieces += stage_spans(st, i, ink, t, m, open_hit, hover_hit)
        out.append(pieces)
    return out


def layout(stages: list, width: int, ink: Ink, t: float, m, frac: float = 1.0, open_hit=None, hover_hit=None,
           wrap: bool = True) -> list:
    """Lines of pieces: `$ ` and the first stage, then each later stage after its operator; a line breaks
    before an operator, continuation lines indented two cells (under the first command)."""
    lines = [[("$", ink.meta_st, None), (" ", Style(), None)]]
    used = 2
    for k, unit in enumerate(units(stages, ink, t, m, frac, open_hit, hover_hit)):
        n = sum(len(p[0]) for p in unit)
        sep = [] if k == 0 else [(" ", Style(), None)]
        if k and wrap and used + 1 + n > width:
            lines.append([("  ", Style(), None)])
            used, sep = 2, []
        if used + len(sep) + n > width and wrap:
            # One stage too long for a line: wrap between its words (a word longer than a line is cut).
            for p in sep + unit:
                if p[0] == " " and used + 1 > width:
                    continue
                if p[0] != " " and used + len(p[0]) > width and used > 4:
                    if lines[-1] and lines[-1][-1][0] == " ":
                        lines[-1].pop()
                    lines.append([("    ", Style(), None)])
                    used = 4
                lines[-1].append(p)
                used += len(p[0])
            continue
        lines[-1] += sep + unit
        used += len(sep) + n
    if not wrap:  # one line, cut at the width
        flat, used = [], 0
        for p in [p for ln in lines for p in ln]:
            if used + len(p[0]) > width:
                flat.append((p[0][: max(0, width - used - 3)] + "...", p[1], p[2]))
                break
            flat.append(p)
            used += len(p[0])
        return [flat]
    return lines


# ----------------------------------------------------------------------------- panels

def hexdump(data: bytes, per: int) -> list:
    """`hexdump -C` lines: an 8-digit offset, `per` bytes in groups of 8, an ASCII column with `.`."""
    out = []
    for off in range(0, len(data), per):
        chunk = data[off: off + per]
        groups = [" ".join(f"{b:02x}" for b in chunk[g: g + 8]) for g in range(0, per, 8)]
        hexpart = "  ".join(g.ljust(23) for g in groups)
        asc = "".join(chr(b) if 32 <= b < 127 else "." for b in chunk)
        out.append((f"{off:08x}", hexpart, asc))
    return out
