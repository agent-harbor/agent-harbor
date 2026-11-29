#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Check a TTS decode integration study export
(results/<date>-tts-decode-integ.json, from integ_analysis.py export):

    python3 check_integ_results.py results/<date>-tts-decode-integ.json [--audio RUN/audio]

Exit 0 only when:
- the export's pre-registration is prereg.json as committed at its
  `prereg_commit` (same bytes, same sha256), and that commit is in this
  repository;
- the summary, the verdict and the validity list recompute to what the
  export says from its raw parts (integ_analysis.py), and the verdict is
  "invalid" exactly when the validity list is not empty;
- the markdown beside it, up to its generated-part marker, is what
  render_md makes of the export;
- with --audio, every reply's WAV has the sha256 the run recorded.
Standard library only (git for the commit).
"""

# cspell:ignore prereg

from __future__ import annotations

import argparse
import hashlib
import json
import subprocess
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

import integ_analysis as ia

REPO = HERE.parents[3]


def committed_prereg(commit: str) -> bytes | None:
    r = subprocess.run(["git", "-C", str(REPO), "show", f"{commit}:{ia.PREREG_REL}"], capture_output=True,
                       check=False)
    return r.stdout if r.returncode == 0 else None


def problems(doc: dict, md: str | None, audio: Path | None, committed: bytes | None) -> list[str]:
    p = []
    if committed is None:
        p.append(f"prereg commit {doc.get('prereg_commit')} has no {ia.PREREG_REL}")
    else:
        if hashlib.sha256(committed).hexdigest() != doc.get("prereg_sha256"):
            p.append("the export's prereg sha256 is not the committed prereg.json's")
        if json.loads(committed) != doc.get("prereg"):
            p.append("the export's prereg differs from the committed prereg.json")
    raw = {k: v for k, v in doc.items() if k not in ("summary", "verdict", "validity")}
    try:
        summary = ia.summarize(raw, doc["prereg"])
        verdict = ia.verdict(summary, doc["prereg"])
        validity = ia.validity(raw, doc["prereg"])
    except (KeyError, TypeError, ValueError, IndexError) as e:
        return p + [f"the export does not recompute: {type(e).__name__}: {e}"]
    if validity:
        verdict["verdict"] = "invalid"
    for name, got, want in (("summary", doc.get("summary"), summary), ("verdict", doc.get("verdict"), verdict),
                            ("validity", doc.get("validity"), validity)):
        if json.loads(json.dumps(want)) != got:
            p.append(f"the export's {name} is not what its raw parts give")
    if md is not None:
        want_md = ia.render_md(doc).split(ia.GENERATED_END)[0]
        if md.split(ia.GENERATED_END)[0] != want_md:
            p.append("the markdown's generated part is not render_md's")
    if audio is not None:
        for blk in doc["blocks"]:
            for r in blk["replies"]:
                path = audio / r["wav"]
                got = hashlib.sha256(path.read_bytes()).hexdigest() if path.is_file() else None
                if got != r["wav_sha256"]:
                    p.append(f"{path}: sha256 {str(got)[:12]}, recorded {r['wav_sha256'][:12]}")
    return p


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("export", type=Path)
    ap.add_argument("--audio", type=Path)
    args = ap.parse_args(argv)
    doc = json.loads(args.export.read_text())
    md_path = args.export.with_suffix(".md")
    md = md_path.read_text() if md_path.is_file() else None
    found = problems(doc, md, args.audio, committed_prereg(doc.get("prereg_commit", "")))
    if md is None:
        found.append(f"{md_path} is missing")
    for x in found:
        print(f"FAIL: {x}")
    if not found:
        print(f"ok: {args.export.name}: verdict {doc['verdict']['verdict']}, validity "
              f"{'clean' if not doc['validity'] else len(doc['validity'])}")
    return 1 if found else 0


if __name__ == "__main__":
    sys.exit(main())
