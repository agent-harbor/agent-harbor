#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Check a bake-off export (results/<date>-bg-tts-bakeoff.json) against the
pre-registration and recompute every figure from its raw records.

    python3 check_bakeoff_results.py results/2026-12-NN-bg-tts-bakeoff.json

It checks that:
- the pre-registration commit is an ancestor of HEAD and no pre-registered
  file (bench.PREREGISTERED) differs from it at the head each run recorded,
  a head in HEAD's history that contains the commit (bench.recorded_prereg_problems:
  later work on shared files does not void runs of the frozen code; `--no-git`
  skips this for a test copy, which then compares with the work tree's
  pins.json instead);
- the export's pins.json is the one committed with the pre-registration
  (sha256), every candidate it reports had all its sha256 filled, and each run's own weight check (`pins_verify`) matches pins.json
  (drama's may say "unreadable", never a different hash);
- every run is a measured run of the pre-registered texts, seeds, warm-ups and
  load samples, and every round trip sent each recorded WAV once, with
  large-v3, language=bg and the glossary prompt (bench.record_problems);
- the intervals use the pre-registered 10,000 draws;
- `derived` equals what analysis.derive computes from the raw records.

Exit codes: 0 valid, 1 invalid (each problem printed).
"""

from __future__ import annotations

import argparse
import hashlib
import json
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
sys.path.append(str(HERE.parent / "bulgarian"))

# bench first: the modules analysis imports put ../latency (which has a bench.py of its own)
# at the front of sys.path, so this one must be in sys.modules before they load.
import bench  # noqa: E402,I001
import analysis  # noqa: E402
import check_bulgarian_results as earlier  # noqa: E402  (its JSON diff, floats within 1e-9)
import pins as pinsmod  # noqa: E402


def pins_problems(export: dict, git: bool, pins_bytes: bytes | None = None) -> list[str]:
    """`pins_bytes` (no-git checks only): the pins.json to compare with, by default the work tree's."""
    p = []
    if git:
        shown = bench.git("show", f"{export['prereg']['commit']}:./pins.json")
        want = hashlib.sha256(shown.stdout).hexdigest() if shown.returncode == 0 else None
    else:
        want = hashlib.sha256(pins_bytes if pins_bytes is not None else pinsmod.PINS.read_bytes()).hexdigest()
    if export.get("pins_sha256") != want:
        p.append("the export's pins.json is not the one of the pre-registration commit")
    pins = export.get("pins") or {}
    for r in export["raw"]["runs"]:
        c = r.get("candidate")
        if c not in pins.get("candidates", {}):
            continue
        p += pinsmod.run_problems(pins, c)
        p += bench.verify_report_problems(r.get("pins_verify") or {}, pins, c)
    return p


def check(export: dict, git: bool = True, draws_required: int = analysis.DRAWS,
          pins_bytes: bytes | None = None) -> list[str]:
    if export.get("schema") != analysis.SCHEMA_EXPORT:
        return [f"schema {export.get('schema')!r}, expected {analysis.SCHEMA_EXPORT!r}"]
    prereg = (export.get("prereg") or {}).get("commit")
    runs = (export.get("raw") or {}).get("runs") or []
    p = bench.recorded_prereg_problems(runs, prereg) if git else ([] if prereg else ["no pre-registration commit"])
    p += pins_problems(export, git, pins_bytes)
    raw = export.get("raw") or {}
    p += bench.record_problems(raw.get("runs") or [], raw.get("roundtrips") or [], export.get("pins_sha256"), prereg)
    draws = (export.get("derived") or {}).get("draws")
    if draws != draws_required:
        p.append(f"intervals use {draws} draws, pre-registered {draws_required}")
    if p:
        return p
    try:
        derived = analysis.derive(raw["runs"], raw["roundtrips"], export["pins"], raw.get("ratings"),
                                  raw.get("listening_key"), draws)
    except (KeyError, ValueError, TypeError, ZeroDivisionError) as e:
        return [f"cannot recompute the figures: {type(e).__name__}: {e}"]
    return earlier.diff(export.get("derived"), derived)


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("export")
    ap.add_argument("--no-git", action="store_true", help="skip the pre-registration commit check (test copies)")
    a = ap.parse_args(argv)
    problems = check(json.loads(Path(a.export).read_text(encoding="utf-8")), git=not a.no_git)
    if problems:
        print(f"{len(problems)} problem(s):\n  " + "\n  ".join(problems[:50]))
        return 1
    print("valid")
    return 0


if __name__ == "__main__":
    sys.exit(main())
