#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Check a Bulgarian real-voice STT export (results/<date>-bg-realvoice.json).

    python3 check_realvoice_results.py results/2026-11-28-bg-realvoice.json [--takes DIR]

Exit 0 only when:
- the export's pre-registration is prereg.json as committed at its `prereg.commit` (same
  sha256), that commit's prereg is approved by a named person, and the commit is in this
  repository's history;
- the export (validity, summary, verdict) is exactly what realvoice.build_export computes from
  the raw record it carries;
- the markdown beside it is render_md's;
- with --takes, every take's sha256 is the registered one.

A valid export may carry an outcome of "no change" or "invalid"; the checker says which.
Exit codes: 0 valid, 1 problems (each printed).
"""

from __future__ import annotations

import argparse
import hashlib
import json
import subprocess
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

import realvoice as rv  # noqa: E402


def problems(export_path: Path, takes: Path | None = None) -> list[str]:
    p: list[str] = []
    doc = json.loads(export_path.read_text(encoding="utf-8"))
    commit = doc.get("prereg", {}).get("commit", "")
    try:
        prereg_bytes = subprocess.run(["git", "-C", str(HERE), "show", f"{commit}:{rv.PREREG_REPO_PATH}"],
                                      check=True, capture_output=True).stdout
    except subprocess.CalledProcessError:
        return [f"prereg.json is not in commit {commit!r}"]
    if hashlib.sha256(prereg_bytes).hexdigest() != doc["prereg"].get("sha256"):
        p.append("the export's prereg sha256 is not the committed prereg's")
    prereg = json.loads(prereg_bytes)
    status = prereg.get("status", "")
    if not status.startswith("approved ") or " by " not in status:
        p.append(f"the committed prereg is not approved by a named person: {status!r}")
    want = rv.build_export(doc["raw"], prereg_bytes, commit)
    for key in ("validity", "summary", "verdict"):
        if json.loads(json.dumps(want[key])) != doc.get(key):
            p.append(f"the export's {key} is not what its raw record gives")
    md = export_path.with_suffix(".md")
    if not md.is_file() or md.read_text(encoding="utf-8") != rv.render_md(doc):
        p.append(f"{md} is not render_md's")
    if takes is not None:
        p += rv.take_problems(prereg, takes)
    return p


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("export", type=Path)
    ap.add_argument("--takes", type=Path)
    a = ap.parse_args(argv)
    p = problems(a.export, a.takes)
    for x in p:
        print("FAIL:", x)
    if p:
        return 1
    doc = json.loads(a.export.read_text(encoding="utf-8"))
    print(f"ok: {a.export.name}: {doc['verdict']['outcome']}; validity {'clean' if not doc['validity'] else 'problems'}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
