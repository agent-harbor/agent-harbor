#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""C6's intelligibility gate (../p1b-preregistration.md § Phonemes and the intelligibility gate).

    gate.py --clips OUT/gate --out OUT/gate.json

Parakeet (C2's recogniser, the model files VA-P1 used, checked by sha256)
transcribes each speaker's 40 clips of a trigger alone. A speaker is kept
when VA-P1a's match M1 accepts at least 20 of the 40 (a dropped clip counts
as not accepted). A speaker that fails is dropped from its role. If every
validation speaker fails, it exits 2 and the run stops there. It sees no
corpus item. The output is refused if it exists.
"""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))
sys.path.insert(0, str(HERE))

RENDERED = 40
KEEP_AT = 20


def decide(accepted: dict[str, int], roles: dict[str, str]) -> dict:
    kept = {name: accepted.get(name, 0) >= KEEP_AT for name in roles}
    stop = not any(k for name, k in kept.items() if roles[name] == "validation")
    return {"rendered": RENDERED, "keep_at": KEEP_AT, "accepted": accepted, "kept": kept,
            "stop": stop}


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--clips", type=Path, required=True)
    ap.add_argument("--out", type=Path, required=True)
    a = ap.parse_args(argv)
    if a.out.exists():
        print(f"{a.out} exists; not overwritten")
        return 1
    import fetch
    import gen_clips as g
    import p1_bench as b
    import p1a_match
    import p1a_partials as pp
    problems = pp.model_problems()
    if problems:
        print("\n".join(problems))
        return 1
    spec = json.loads(fetch.VOICES.read_text())
    roles = {f"{v['key']}-s{s}": v["role"] for v, s in g.speakers(spec, "gate", None)}
    clips = json.loads((a.clips / "clips.json").read_text())["clips"]
    rec = b.c2_recogniser()
    accepted = {name: 0 for name in roles}
    rows = []
    for c in clips:
        text = b.c2_text(rec, b.read_wav(a.clips / c["file"]))
        ok = p1a_match.matches("M1", text)
        accepted[c["speaker"]] += ok
        rows.append({"file": c["file"], "speaker": c["speaker"], "said": c["text"], "heard": text, "accepted": ok})
    out = {"schema": "voice-apps.va-p1b.gate.v1", **decide(accepted, roles), "roles": roles, "rows": rows}
    a.out.write_text(json.dumps(out, ensure_ascii=False, indent=0))
    print(json.dumps({k: out[k] for k in ("accepted", "kept", "stop")}, ensure_ascii=False))
    return 2 if out["stop"] else 0


if __name__ == "__main__":
    sys.exit(main())
