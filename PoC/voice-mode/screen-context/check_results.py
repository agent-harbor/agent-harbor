#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Check the per-run screen-context results in results/ (bench.py --only chrome
or --only ax): the VMP-M6 verifications screen_context_chrome_capture_ocr_measured
and screen_context_ax_tree_measured.

    python3 check_results.py results/2026-11-03-m4-chrome.json results/2026-11-03-m4-ax.json \\
        [--machine "Apple M4 Max"] [--readme README.md]

Each file holds the stages it was run with (chrome, ax or both). It fails
(exit 1, one line per problem) unless:
- meta records the machine (equal to --machine when given), the repetitions
  (at least MIN_REPS), both permissions, and the 1/5/15-minute load average at
  the start and at the end of the run;
- chrome: Screen Recording granted, the screen not locked, the capture not
  blank, nothing skipped; CGWindowListCreateImage, OCR fast and accurate and
  both pipelines measured (ScreenCaptureKit measured, or its error recorded:
  it refused a Chrome window once before), each over meta.reps repetitions with
  sane timings, OCR recall and precision in [0, 1] against the page, and
  example_summary the summary of the bench's own page (app Google Chrome,
  window bench.CHROME_TITLE, every identifier a word of the page's source,
  ../conductor/screen.py, or of the title);
- ax: the process trusted, every target kind of bench.AX_TARGETS measured with
  AX error "success", at least one node, and sane timings;
- privacy: no text read from the operator's windows is in the file. An AX
  target holds only bench.stage_ax's fields (timings, counts, the app name,
  the AX error, has_selection and the focused element's AX role); every string
  in the file but chrome.example_summary is one line of at most MAX_STRING
  characters; the file has no field the bench does not write;
- the console log next to the file (same name, .txt, since the repository
  ignores *.log) is the bench's table for these results, exactly as
  bench.print_table prints it, then the "wrote" line; it holds no dev-shell
  output (direnv, the signing identity).
With --readme, the README links every results file.

Standard library only (bench.py imports its macOS frameworks inside the
stages, so importing it here needs none of them).
"""

from __future__ import annotations

import argparse
import contextlib
import io
import json
import math
import re
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

import bench  # noqa: E402

# The bench's default --reps; a run with fewer is a smoke run, not a measurement.
MIN_REPS = 5
# Longest string allowed outside chrome.example_summary: app names, AX errors
# and roles, stage labels. Window contents would be longer or multi-line.
MAX_STRING = 80

TIMING = ("n", "wall_ms_median", "wall_ms_p90", "cpu_ms_median", "energy_mj_median")
SCK = "SCScreenshotManager (Chrome window, in-memory CGImage)"
CG = "CGWindowListCreateImage (Chrome window, deprecated)"
OCR = {label: f"OCR {label} (Chrome window)" for label in ("fast", "accurate")}
PIPE = {label: f"pipeline: Chrome window -> capture -> OCR {label} -> summary" for label in ("fast", "accurate")}
CHROME_FLAGS = ("screen_recording", "screen_locked", "window_size_pt", "truth_lines", "capture_blank")
CHROME_KEYS = {*CHROME_FLAGS, SCK, CG, *OCR.values(), *PIPE.values(), "example_summary"}
CAPTURE_KEYS = {*TIMING, "pixels"}
OCR_KEYS = {*TIMING, "word_recall", "word_precision", "identifier_recall", "text_chars", "output_tokens",
            "truth_tokens"}
PIPE_KEYS = {*TIMING, "output_tokens", "summary_identifiers_correct"}
AX_KEYS = {*TIMING, "app", "error", "nodes", "text_chars", "output_tokens", "has_selection", "focused_role"}
META_KEYS = {"machine", "macos", "load_at_start", "load_at_end", "reps", "permissions", "tokenizer"}
SUMMARY_FIELDS = ("app", "window", "focus", "selection", "visible")
DEV_SHELL = re.compile(r"direnv|CSC_NAME|CODESIGN_IDENTITY|Apple Development|nix-direnv")


def _num(v) -> bool:
    return isinstance(v, (int, float)) and not isinstance(v, bool) and math.isfinite(v)


def check_timing(where: str, st: dict, reps: int) -> list[str]:
    problems = []
    if st.get("n") != reps:
        problems.append(f"{where}: n {st.get('n')!r}, expected meta.reps {reps}")
    for k in TIMING[1:]:
        if not _num(st.get(k)) or st[k] < 0:
            problems.append(f"{where}: {k} {st.get(k)!r} is not a non-negative number")
    if _num(st.get("wall_ms_median")) and st["wall_ms_median"] <= 0:
        problems.append(f"{where}: wall_ms_median {st['wall_ms_median']} is not positive")
    if _num(st.get("wall_ms_median")) and _num(st.get("wall_ms_p90")) and st["wall_ms_p90"] < st["wall_ms_median"]:
        problems.append(f"{where}: wall_ms_p90 {st['wall_ms_p90']} is below the median {st['wall_ms_median']}")
    return problems


def _extra(where: str, d: dict, allowed: set) -> list[str]:
    extra = sorted(set(d) - allowed)
    return [f"{where}: fields the bench does not write: {extra}"] if extra else []


def check_meta(meta, machine: str | None) -> tuple[list[str], int]:
    if not isinstance(meta, dict):
        return ["meta is missing"], 0
    problems = _extra("meta", meta, META_KEYS)
    reps = meta.get("reps")
    if not isinstance(reps, int) or isinstance(reps, bool) or reps < MIN_REPS:
        problems.append(f"meta.reps {reps!r}: at least {MIN_REPS} repetitions are needed")
        reps = reps if isinstance(reps, int) else 0
    if not isinstance(meta.get("machine"), str) or not meta["machine"]:
        problems.append("meta.machine is not recorded")
    elif machine is not None and meta["machine"] != machine:
        problems.append(f"meta.machine {meta['machine']!r}, expected {machine!r}")
    for k in ("load_at_start", "load_at_end"):
        v = meta.get(k)
        if not (isinstance(v, list) and len(v) == 3 and all(_num(x) and x >= 0 for x in v)):
            problems.append(f"meta.{k} {v!r} is not the 1/5/15-minute load average")
    perms = meta.get("permissions")
    if not (isinstance(perms, dict) and set(perms) == {"accessibility", "screen_recording"}
            and all(isinstance(v, bool) for v in perms.values())):
        problems.append(f"meta.permissions {perms!r} does not record both permissions")
    return problems, reps


def page_words() -> set[str]:
    """Every word of the source the bench's Chrome page is drawn from, and of its title."""
    text = (HERE.parent / "conductor" / "screen.py").read_text() + "\n" + bench.CHROME_TITLE
    # Whitespace words, and the identifier-like runs inside them (OCR and the
    # ranking split "ln.strip()" into "strip", "Rank:" into "Rank").
    return (set(text.split()) | set(re.findall(r"[A-Za-z0-9_.:/\-]+", text))
            | set(re.findall(r"[A-Za-z0-9_]+", text)))


def check_summary(summary) -> list[str]:
    if not isinstance(summary, str):
        return ["chrome.example_summary is missing"]
    fields: dict[str, str] = {}
    problems = []
    for line in summary.split("\n"):
        key, sep, value = line.partition(": ")
        if not sep or key not in SUMMARY_FIELDS or key in fields:
            problems.append(f"chrome.example_summary: unexpected line {line[:60]!r}")
            continue
        fields[key] = value
    if fields.get("app") != "Google Chrome":
        problems.append(f"chrome.example_summary: app {fields.get('app')!r}, expected 'Google Chrome'")
    if fields.get("window") != bench.CHROME_TITLE:
        problems.append(f"chrome.example_summary: window {fields.get('window')!r} is not the bench's page "
                        f"({bench.CHROME_TITLE!r})")
    if "selection" in fields:
        problems.append("chrome.example_summary has a selection (the bench's page has none; AX text?)")
    ids = fields.get("visible", "").split()
    if not ids:
        problems.append("chrome.example_summary has no visible identifiers")
    words = page_words()
    foreign = [i for i in ids if i not in words]
    if foreign:
        problems.append(f"chrome.example_summary: identifiers not on the bench's page: {foreign[:5]}")
    return problems


def check_chrome(ch, reps: int) -> list[str]:
    if not isinstance(ch, dict):
        return ["chrome is not a stage record"]
    problems = _extra("chrome", ch, CHROME_KEYS)
    for k in ("skipped", "sck_error"):
        if k in ch:
            problems.append(f"chrome.{k}: {ch[k]!r}")
    if ch.get("screen_recording") is not True:
        problems.append("chrome: Screen Recording is not granted")
    if ch.get("screen_locked") is not False:
        problems.append(f"chrome: screen_locked {ch.get('screen_locked')!r} (a locked screen captures blank)")
    if ch.get("capture_blank") is not False:
        problems.append(f"chrome: capture_blank {ch.get('capture_blank')!r}")
    size = ch.get("window_size_pt")
    if not (isinstance(size, list) and len(size) == 2 and all(_num(x) and x > 0 for x in size)):
        problems.append(f"chrome: window_size_pt {size!r}")
    if not (isinstance(ch.get("truth_lines"), int) and ch["truth_lines"] > 0):
        problems.append(f"chrome: truth_lines {ch.get('truth_lines')!r} (no known text to score OCR against)")
    for name in (SCK, CG):
        st = ch.get(name)
        if name == SCK and isinstance(st, dict) and set(st) == {"error"}:
            continue  # SCK refused the window; the CGWindowList capture carries the run
        if not isinstance(st, dict):
            problems.append(f"chrome: {name!r} is missing")
            continue
        problems += _extra(f"chrome {name!r}", st, CAPTURE_KEYS) + check_timing(f"chrome {name!r}", st, reps)
        px = st.get("pixels")
        if not (isinstance(px, list) and len(px) == 2 and all(isinstance(x, int) and x > 0 for x in px)):
            problems.append(f"chrome {name!r}: pixels {px!r}")
    for name in OCR.values():
        st = ch.get(name)
        if not isinstance(st, dict):
            problems.append(f"chrome: {name!r} is missing")
            continue
        problems += _extra(f"chrome {name!r}", st, OCR_KEYS) + check_timing(f"chrome {name!r}", st, reps)
        for k in ("word_recall", "word_precision", "identifier_recall"):
            if not (_num(st.get(k)) and 0 <= st[k] <= 1):
                problems.append(f"chrome {name!r}: {k} {st.get(k)!r} is not in [0, 1]")
        for k in ("text_chars", "output_tokens", "truth_tokens"):
            if not (isinstance(st.get(k), int) and st[k] > 0):
                problems.append(f"chrome {name!r}: {k} {st.get(k)!r} is not a positive count")
    for name in PIPE.values():
        st = ch.get(name)
        if not isinstance(st, dict):
            problems.append(f"chrome: {name!r} is missing")
            continue
        problems += _extra(f"chrome {name!r}", st, PIPE_KEYS) + check_timing(f"chrome {name!r}", st, reps)
        if not (isinstance(st.get("output_tokens"), int) and st["output_tokens"] > 0):
            problems.append(f"chrome {name!r}: output_tokens {st.get('output_tokens')!r}")
        v = st.get("summary_identifiers_correct")
        if not (_num(v) and 0 <= v <= 1):
            problems.append(f"chrome {name!r}: summary_identifiers_correct {v!r} is not in [0, 1]")
    return problems + check_summary(ch.get("example_summary"))


def check_ax(ax, reps: int) -> list[str]:
    if not isinstance(ax, dict):
        return ["ax is not a stage record"]
    problems = _extra("ax", ax, {"trusted", *bench.AX_TARGETS})
    if ax.get("trusted") is not True:
        problems.append(f"ax: trusted {ax.get('trusted')!r} (no Accessibility permission)")
    for kind in bench.AX_TARGETS:
        st = ax.get(kind)
        if not isinstance(st, dict):
            problems.append(f"ax: no {kind} was measured")
            continue
        problems += _extra(f"ax {kind}", st, AX_KEYS) + check_timing(f"ax {kind}", st, reps)
        if st.get("error") != "success":
            problems.append(f"ax {kind}: AX error {st.get('error')!r}")
        if not (isinstance(st.get("nodes"), int) and st["nodes"] > 0):
            problems.append(f"ax {kind}: nodes {st.get('nodes')!r} (nothing was read)")
        for k in ("text_chars", "output_tokens"):
            if not (isinstance(st.get(k), int) and not isinstance(st[k], bool) and st[k] >= 0):
                problems.append(f"ax {kind}: {k} {st.get(k)!r} is not a count")
        if not isinstance(st.get("has_selection"), bool):
            problems.append(f"ax {kind}: has_selection {st.get('has_selection')!r} is not a flag")
        role = st.get("focused_role")
        if role is not None and not (isinstance(role, str) and re.fullmatch(r"AX[A-Za-z]{1,40}", role)):
            problems.append(f"ax {kind}: focused_role {str(role)[:60]!r} is not an AX role")
        if not isinstance(st.get("app"), str) or not st["app"]:
            problems.append(f"ax {kind}: app {st.get('app')!r}")
    return problems


def check_strings(node, path: str = "") -> list[str]:
    """Every string but chrome.example_summary is one short line: no window text."""
    if path == "chrome.example_summary":
        return []
    if isinstance(node, dict):
        out = []
        for k, v in node.items():
            out += check_strings(str(k), f"{path}<key>") + check_strings(v, f"{path}.{k}" if path else str(k))
        return out
    if isinstance(node, list):
        return [p for i, v in enumerate(node) for p in check_strings(v, f"{path}[{i}]")]
    if isinstance(node, str) and (len(node) > MAX_STRING or "\n" in node):
        return [f"{path}: a {len(node)}-character string ({node[:30]!r}…): window text must not be stored"]
    return []


def render_table(results: dict) -> str:
    buf = io.StringIO()
    with contextlib.redirect_stdout(buf):
        bench.print_table(results)
    return buf.getvalue().lstrip("\n")


def check_log(results: dict, log_path: Path) -> list[str]:
    if not log_path.exists():
        return [f"{log_path.name}: the bench's console output is missing"]
    log = log_path.read_text()
    problems = []
    bad = [ln for ln in log.splitlines() if DEV_SHELL.search(ln)]
    if bad:
        problems.append(f"{log_path.name}: {len(bad)} dev-shell line(s), e.g. {bad[0][:40]!r}…")
    table = render_table(results)
    if not log.startswith(table):
        problems.append(f"{log_path.name}: not the bench's table for these results (bench.print_table)")
    rest = log[len(table):] if log.startswith(table) else ""
    if log.startswith(table) and rest.strip() != f"wrote results/{log_path.stem}.json":
        problems.append(f"{log_path.name}: after the table expected only 'wrote results/{log_path.stem}.json'")
    return problems


def check(results: dict, log_path: Path | None, machine: str | None) -> list[str]:
    if not isinstance(results, dict):
        return ["not a results object"]
    problems = _extra("results", results, {"meta", "chrome", "ax"})
    meta_problems, reps = check_meta(results.get("meta"), machine)
    problems += meta_problems
    if "chrome" not in results and "ax" not in results:
        problems.append("neither a chrome nor an ax stage")
    if "chrome" in results:
        problems += check_chrome(results["chrome"], reps)
    if "ax" in results:
        problems += check_ax(results["ax"], reps)
    problems += check_strings(results)
    if log_path is not None:
        problems += check_log(results, log_path)
    return problems


def describe(results: dict) -> str:
    meta = results["meta"]
    out = [f"  {meta['machine']}, reps {meta['reps']}, load {meta['load_at_start']} -> {meta['load_at_end']}"]
    ch = results.get("chrome") or {}
    for name in (SCK, CG, *OCR.values(), *PIPE.values()):
        st = ch.get(name) or {}
        if "wall_ms_median" in st:
            acc = f", ids recall {st['identifier_recall']}" if "identifier_recall" in st else ""
            out.append(f"  {name}: {st['wall_ms_median']} ms, {st['cpu_ms_median']} ms CPU{acc}")
    for kind, st in (results.get("ax") or {}).items():
        if isinstance(st, dict):
            out.append(f"  ax {kind} ({st.get('app')}): {st.get('wall_ms_median')} ms, "
                       f"{st.get('nodes')} nodes, {st.get('output_tokens')} tokens")
    return "\n".join(out)


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("results", nargs="+", type=Path)
    ap.add_argument("--machine", help="meta.machine must equal this (e.g. 'Apple M4 Max')")
    ap.add_argument("--readme", type=Path, help="this README must link every results file")
    args = ap.parse_args(argv)
    failed = False
    readme = args.readme.read_text() if args.readme else None
    for path in args.results:
        try:
            results = json.loads(path.read_text())
        except (OSError, ValueError) as e:
            print(f"FAIL {path}: {e}")
            failed = True
            continue
        problems = check(results, path.with_suffix(".txt"), args.machine)
        if readme is not None and f"results/{path.name}" not in readme:
            problems.append(f"{args.readme} does not link results/{path.name}")
        if problems:
            failed = True
            print(f"FAIL {path}")
            for p in problems:
                print(f"  {p}")
        else:
            print(f"PASS {path}\n{describe(results)}")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
