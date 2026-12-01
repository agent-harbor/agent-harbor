#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""VA-P6: the household speaker gate (Voice-Apps.md § Speaker Gating).

    p6_gate.py manifest --wav-dir D --members a,b,c           # manifest.jsonl for a recorded set
    p6_gate.py embed --wav-dir D [--model M] [--out E.npz]   # one TitaNet-small embedding per take
    p6_gate.py score --wav-dir D --emb E.npz [--margin 0.10] [--out R.json]

A set is a directory of 16 kHz mono WAVs plus `manifest.jsonl`, one line per
take: `file`, `speaker`, `role` (`member` enrolls, `visitor` never does),
`kind` (`enroll`, `calib` or `test`) and `sha256`. p6_fixture.py builds a
synthetic one. For a recorded set, `manifest` builds it from the layout
`<speaker>/<kind>-NN[-<condition>].wav`, the names p6/recording-bg.md asks
for; the speaker labels are pseudonyms, never names.

The gate, as scored here:

- **Profile.** A member's profile is the mean of the L2-normalised
  embeddings of their enrollment passages, normalised again (Voice
  Activation → Voice enrollment).
- **Per-speaker threshold** (MN-Q6: calibrated from the speaker's own
  takes). `thr = clamp(min(calibration scores) − SLACK, FLOOR, CEIL)`, where
  a calibration score is the cosine of one say-it take against the
  speaker's own profile. The constants are this file's and are frozen with
  the pre-registration.
- **Decision.** A take is scored against every member's profile. It is
  identified as the best-matching member when that score reaches the
  member's threshold and the second-best member's score is at least
  `margin` lower; otherwise the gate says "not sure who", which fails every
  gate (Voice-Apps.md § Speaker Gating).

Measures, on `test` takes only (enrollment and calibration takes are never
scored), per member: identified as themselves, "not sure" (a false reject)
and identified as another member (a confusion); per visitor: identified as
any member (a false accept). The margin is swept and each value reported;
the gated margin is the pre-registered one.

The embedding model is NeMo TitaNet-small through sherpa-onnx, one thread,
the model Voice Activation's enrollment names
(https://github.com/k2-fsa/sherpa-onnx/releases/tag/speaker-recongition-models).
"""

from __future__ import annotations

import argparse
import hashlib
import json
import re
import sys
from pathlib import Path

import numpy as np

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
from check_p1_results import wilson  # noqa: E402
from p6_fixture import read_wav  # noqa: E402

MODEL = Path.home() / ".cache" / "agent-harbor" / "voice-poc" / "voice-apps" / "va-p6" / "models" / "nemo_en_titanet_small.onnx"
MODEL_SHA256 = "ad4a1802485d8b34c722d2a9d04249662f2ece5d28a7a039063ca22f515a789e"
SLACK = 0.05
FLOOR = 0.30
CEIL = 0.70
MARGIN = 0.10                        # the spec's proposed margin
MARGINS = (0.0, 0.05, 0.10, 0.15, 0.20)
NOT_SURE = "not sure"


def load_manifest(wav_dir: Path) -> list[dict]:
    rows = [json.loads(ln) for ln in (wav_dir / "manifest.jsonl").read_text().splitlines() if ln.strip()]
    for r in rows:
        if hashlib.sha256((wav_dir / r["file"]).read_bytes()).hexdigest() != r["sha256"]:
            raise ValueError(f"{r['file']} doesn't match its manifest hash")
    return rows


TAKE = re.compile(r"^(enroll|calib|test)-(\d{2})(?:-([a-z]+))?\.wav$")


def cmd_manifest(a) -> int:
    members = set(filter(None, a.members.split(",")))
    rows, bad = [], []
    for f in sorted(a.wav_dir.glob("*/*.wav")):
        m = TAKE.match(f.name)
        if not m:
            bad.append(str(f.relative_to(a.wav_dir)))
            continue
        spk = f.parent.name
        role = "member" if spk in members else "visitor"
        if role == "visitor" and m.group(1) != "test":
            bad.append(f"{f.relative_to(a.wav_dir)} (a visitor's takes are test takes only)")
            continue
        read_wav(f)                                    # refuses anything but 16 kHz mono 16-bit
        rows.append({"file": str(f.relative_to(a.wav_dir)), "speaker": spk, "role": role, "kind": m.group(1),
                     "n": int(m.group(2)), "condition": m.group(3) or "", "sha256": hashlib.sha256(f.read_bytes()).hexdigest()})
    missing = members - {r["speaker"] for r in rows}
    if bad or missing:
        print("\n".join([f"unexpected: {b}" for b in bad] + [f"no takes for member {m}" for m in sorted(missing)]))
        return 1
    with (a.wav_dir / "manifest.jsonl").open("w") as out:
        for r in rows:
            out.write(json.dumps(r, ensure_ascii=False) + "\n")
    print(f"wrote {a.wav_dir / 'manifest.jsonl'}: {len(rows)} takes, members {sorted(members)}")
    return 0


def unit(v: np.ndarray) -> np.ndarray:
    n = float(np.linalg.norm(v))
    if n == 0:
        raise ValueError("zero embedding")
    return v / n


def cmd_embed(a) -> int:
    import sherpa_onnx
    if hashlib.sha256(a.model.read_bytes()).hexdigest() != MODEL_SHA256:
        print(f"{a.model} is not the pinned TitaNet-small")
        return 1
    ex = sherpa_onnx.SpeakerEmbeddingExtractor(
        sherpa_onnx.SpeakerEmbeddingExtractorConfig(model=str(a.model), num_threads=1))
    rows = load_manifest(a.wav_dir)
    embs = []
    for r in rows:
        st = ex.create_stream()
        st.accept_waveform(16000, read_wav(a.wav_dir / r["file"]))
        st.input_finished()
        embs.append(np.asarray(ex.compute(st), dtype=np.float32))
    out = a.out or a.wav_dir / "embeddings.npz"
    np.savez(out, files=np.array([r["file"] for r in rows]), sha256=np.array([r["sha256"] for r in rows]),
             emb=np.stack(embs))
    print(f"wrote {out}: {len(rows)} embeddings of {embs[0].shape[0]}")
    return 0


def profiles(rows: list[dict], E: dict[str, np.ndarray]) -> tuple[dict, dict, dict]:
    """Each member's profile, calibration scores and threshold."""
    members = sorted({r["speaker"] for r in rows if r["role"] == "member"})
    prof, calib, thr = {}, {}, {}
    for m in members:
        enroll = [unit(E[r["file"]]) for r in rows if r["speaker"] == m and r["kind"] == "enroll"]
        if not enroll:
            raise ValueError(f"member {m} has no enrollment passages")
        prof[m] = unit(np.mean(enroll, axis=0))
        calib[m] = [float(unit(E[r["file"]]) @ prof[m]) for r in rows if r["speaker"] == m and r["kind"] == "calib"]
        if not calib[m]:
            raise ValueError(f"member {m} has no calibration takes")
        thr[m] = float(np.clip(min(calib[m]) - SLACK, FLOOR, CEIL))
    return prof, calib, thr


def decide(scores: dict[str, float], thr: dict[str, float], margin: float) -> str:
    """The gate's answer for one take: a member's name, or NOT_SURE."""
    ranked = sorted(scores, key=scores.get, reverse=True)
    best = ranked[0]
    second = scores[ranked[1]] if len(ranked) > 1 else -1.0
    if scores[best] >= thr[best] and scores[best] - second >= margin:
        return best
    return NOT_SURE


def tally(rows: list[dict], decisions: list[str]) -> dict:
    per = {}
    for r, d in zip(rows, decisions):
        t = per.setdefault(r["speaker"], {"role": r["role"], "n": 0, "self": 0, "not_sure": 0, "other_member": 0,
                                          "as": {}})
        c = t.setdefault("by_condition", {}).setdefault(r.get("condition", ""), {"n": 0, "self": 0, "not_sure": 0,
                                                                                  "other_member": 0})
        outcome = "not_sure" if d == NOT_SURE else "self" if d == r["speaker"] else "other_member"
        for x in (t, c):
            x["n"] += 1
            x[outcome] += 1
        if outcome == "other_member":
            t["as"][d] = t["as"].get(d, 0) + 1
    for t in per.values():
        k = t["other_member"]
        t["other_member_ci"] = [round(x, 3) for x in wilson(k, t["n"])]
        if t["role"] == "member":
            t["false_reject_ci"] = [round(x, 3) for x in wilson(t["not_sure"], t["n"])]
    return per


def cmd_score(a) -> int:
    rows = load_manifest(a.wav_dir)
    z = np.load(a.emb)
    E = {f: e for f, s, e in zip(z["files"], z["sha256"], z["emb"])}
    stale = [r["file"] for r in rows if r["file"] not in E or
             dict(zip(z["files"], z["sha256"]))[r["file"]] != r["sha256"]]
    if stale:
        print(f"{len(stale)} takes have no current embedding, e.g. {stale[:3]}; run embed again")
        return 1
    prof, calib, thr = profiles(rows, E)
    test = [r for r in rows if r["kind"] == "test"]
    scores = [{m: float(unit(E[r["file"]]) @ p) for m, p in prof.items()} for r in test]
    by_margin = {f"{mg:.2f}": tally(test, [decide(s, thr, mg) for s in scores]) for mg in MARGINS}
    pair = {m: {o: round(float(np.mean([s[o] for r, s in zip(test, scores) if r["speaker"] == m])), 3)
                for o in prof} for m in sorted({r["speaker"] for r in test})}
    out = {"schema": "voice-apps.va-p6.score.v1", "wav_dir": str(a.wav_dir), "model_sha256": MODEL_SHA256,
           "constants": {"slack": SLACK, "floor": FLOOR, "ceil": CEIL}, "gated_margin": a.margin,
           "thresholds": {m: round(t, 3) for m, t in thr.items()},
           "calibration_scores": {m: [round(x, 3) for x in c] for m, c in calib.items()},
           "mean_score_by_speaker_and_profile": pair, "by_margin": by_margin,
           "rows": [{"file": r["file"], "speaker": r["speaker"], "scores": {m: round(v, 4) for m, v in s.items()}}
                    for r, s in zip(test, scores)]}
    path = a.out or a.wav_dir / "score.json"
    path.write_text(json.dumps(out, ensure_ascii=False, indent=1))
    g = by_margin[f"{a.margin:.2f}"]
    print("thresholds", out["thresholds"])
    for spk, t in sorted(g.items()):
        if t["role"] == "member":
            print(f"  member {spk:9} self {t['self']:2}/{t['n']}  not sure {t['not_sure']:2}  as another {t['other_member']} {t['as']}")
        else:
            print(f"  visitor {spk:8} let in {t['other_member']:2}/{t['n']} {t['as']}")
    print(f"wrote {path}")
    return 0


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    sub = ap.add_subparsers(dest="cmd", required=True)
    m = sub.add_parser("manifest")
    m.add_argument("--wav-dir", type=Path, required=True)
    m.add_argument("--members", required=True, help="comma-separated speaker directories that enroll")
    e = sub.add_parser("embed")
    e.add_argument("--wav-dir", type=Path, required=True)
    e.add_argument("--model", type=Path, default=MODEL)
    e.add_argument("--out", type=Path)
    s = sub.add_parser("score")
    s.add_argument("--wav-dir", type=Path, required=True)
    s.add_argument("--emb", type=Path, required=True)
    s.add_argument("--margin", type=float, default=MARGIN)
    s.add_argument("--out", type=Path)
    a = ap.parse_args(argv)
    return {"manifest": cmd_manifest, "embed": cmd_embed, "score": cmd_score}[a.cmd](a)


if __name__ == "__main__":
    sys.exit(main())
