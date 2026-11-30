#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Check a brief-terms STT export (results/<date>-bg-briefterms.json).

    python3 check_briefterms_results.py results/2026-11-28-bg-briefterms.json [--takes DIR]

Exit 0 only when the export's pre-registration is prereg-brief-terms.json as committed at its
commit (same sha256, approved by a named person), its validity, summary and verdict are exactly
what briefterms.build_export computes from the raw record it carries, the markdown beside it is
render_md's, and (with --takes) every take's sha256 is the registered one.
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

import briefterms as bt  # noqa: E402
import realvoice as rv  # noqa: E402


def problems(export_path: Path, takes: Path | None = None) -> list[str]:
    doc = json.loads(export_path.read_text(encoding="utf-8"))
    commit = doc.get("prereg", {}).get("commit", "")
    try:
        prereg_bytes = subprocess.run(["git", "-C", str(HERE), "show", f"{commit}:{bt.PREREG_REPO_PATH}"],
                                      check=True, capture_output=True).stdout
    except subprocess.CalledProcessError:
        return [f"prereg-brief-terms.json is not in commit {commit!r}"]
    p = []
    if hashlib.sha256(prereg_bytes).hexdigest() != doc["prereg"].get("sha256"):
        p.append("the export's prereg sha256 is not the committed prereg's")
    prereg = json.loads(prereg_bytes)
    status = prereg.get("status", "")
    if not status.startswith("approved ") or " by " not in status:
        p.append(f"the committed prereg is not approved by a named person: {status!r}")
    want = bt.build_export(doc["raw"], prereg_bytes, commit)
    for key in ("validity", "summary", "verdict"):
        if json.loads(json.dumps(want[key])) != doc.get(key):
            p.append(f"the export's {key} is not what its raw record gives")
    md = export_path.with_suffix(".md")
    if not md.is_file() or md.read_text(encoding="utf-8") != bt.render_md(doc):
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
