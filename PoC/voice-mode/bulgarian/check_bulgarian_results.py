#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Check a Bulgarian export (results/<date>-bulgarian.json) against the
pre-registration and recompute every figure from its raw records.

    python3 check_bulgarian_results.py results/2026-11-27-bulgarian.json

It checks that:
- the export's corpus is the committed manifest's (sha256), and the
  pre-registration commit is an ancestor of HEAD with the pre-registered
  files unchanged since it (bench.prereg_problems; --no-git skips this for
  a test copy);
- the STT run is a measured run under that commit, with every fixture item
  (80 + the 10 secondary) under each of the 12 conditions exactly once, with
  the prompt the pre-registration gives its group and condition;
- each TTS run synthesized exactly tts.jobs() (110 texts) with the
  pre-registered seed and threads;
- the round trip used the best condition derived from the STT run and sent
  every synthesized WAV once, with the sha256 its TTS run recorded;
- `derived` equals what export.derive computes from the raw records.

Exit codes: 0 valid, 1 invalid (each problem printed).
"""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

import bg_stt as bench  # noqa: E402
import export as ex  # noqa: E402
import fixture  # noqa: E402
import tts  # noqa: E402


def stt_problems(run: dict, prereg: str | None) -> list[str]:
    p = []
    if run.get("schema") != bench.SCHEMA_RUN or run.get("mode") != "measured":
        p.append("the STT run is not a measured run")
    if run.get("prereg_commit") != prereg:
        p.append(f"the STT run's pre-registration commit {run.get('prereg_commit')} is not the export's {prereg}")
    want = {(it["id"], c) for it in fixture.items() for c in bench.CONDITIONS}
    got = [(r.get("id"), r.get("condition")) for r in run.get("requests", []) if r.get("kind") == "fixture"]
    if len(got) != len(set(got)) or set(got) != want:
        p.append(f"the STT run has {len(got)} fixture requests ({len(set(got))} distinct); "
                 f"the pre-registration needs each of {len(want)} exactly once")
    by = ex.items_by_id()
    for r in run.get("requests", []):
        it = by.get(r.get("id"))
        if it is None or r.get("condition") not in bench.CONDITIONS:
            continue
        want_prompt = bench.prompt_for(it["group"], bench.parse(r["condition"])["prompt_kind"])
        if r.get("prompt") != want_prompt or r.get("group") != it["group"]:
            p.append(f"{r['id']} under {r['condition']}: prompt or group is not the pre-registered one")
    return p


def tts_problems(runs: list[dict]) -> list[str]:
    p = []
    names = [r.get("candidate") for r in runs]
    want_names = sorted([*tts.CANDIDATES, tts.BASELINE])
    if sorted(names) != want_names:
        p.append(f"TTS runs {sorted(names)}, pre-registered {want_names}")
    jobs = [(j["id"], j["form"], j["text"]) for j in tts.jobs()]
    for r in runs:
        got = [(j.get("id"), j.get("form"), j.get("text")) for j in r.get("items", [])]
        if got != jobs:
            p.append(f"{r.get('candidate')}: the synthesized texts are not tts.jobs()")
        if r.get("seed") != tts.SEED or r.get("threads") != tts.THREADS:
            p.append(f"{r.get('candidate')}: seed or threads differ from the pre-registration")
        for k, j in enumerate(r.get("items", [])):
            if j.get("seed") != tts.SEED + k:
                p.append(f"{r.get('candidate')} {j.get('id')}-{j.get('form')}: seed {j.get('seed')}")
                break
            if j.get("audio_secs") and abs(j["rtf"] - j["synth_secs"] / j["audio_secs"]) > 1e-3:
                p.append(f"{r.get('candidate')} {j.get('id')}-{j.get('form')}: rtf is not synth_secs / audio_secs")
    return p


def roundtrip_problems(rt: dict | None, runs: list[dict], best: dict, prereg: str | None) -> list[str]:
    if rt is None:
        return ["no round-trip run"]
    p = []
    if rt.get("mode") != "measured" or rt.get("prereg_commit") != prereg:
        p.append("the round-trip run is not a measured run under the export's pre-registration commit")
    if (rt.get("best_condition") or {}).get("condition") != best["condition"]:
        p.append(f"the round trip used {(rt.get('best_condition') or {}).get('condition')}, "
                 f"but the STT run's best condition is {best['condition']}")
    want = {(r["candidate"], j["id"], j["form"]): j["sha256"] for r in runs for j in r["items"] if j.get("wav")}
    got = [(q.get("candidate"), q.get("id"), q.get("form")) for q in rt.get("requests", [])]
    if len(got) != len(set(got)) or set(got) != set(want):
        p.append(f"the round trip sent {len(got)} WAVs ({len(set(got))} distinct), expected {len(want)}")
    for q in rt.get("requests", []):
        k = (q.get("candidate"), q.get("id"), q.get("form"))
        if k in want and q.get("sha256") != want[k]:
            p.append(f"round trip {k}: sha256 is not the TTS run's")
        if q.get("condition") != best["condition"]:
            p.append(f"round trip {k}: condition {q.get('condition')}")
    return p


def diff(a, b, path="derived") -> list[str]:
    """Where two JSON values differ (floats within 1e-9)."""
    if isinstance(a, dict) and isinstance(b, dict):
        out = []
        for k in sorted(set(a) | set(b), key=str):
            if k not in a or k not in b:
                out.append(f"{path}.{k}: present in only one")
            else:
                out += diff(a[k], b[k], f"{path}.{k}")
        return out
    if isinstance(a, list) and isinstance(b, list):
        if len(a) != len(b):
            return [f"{path}: length {len(a)} vs {len(b)}"]
        return [x for i, (u, v) in enumerate(zip(a, b)) for x in diff(u, v, f"{path}[{i}]")]
    if isinstance(a, float) or isinstance(b, float):
        try:
            return [] if abs(float(a) - float(b)) <= 1e-9 else [f"{path}: {a} vs {b}"]
        except (TypeError, ValueError):
            return [f"{path}: {a!r} vs {b!r}"]
    return [] if a == b else [f"{path}: {a!r} vs {b!r}"]


def check(export: dict, git: bool = True) -> list[str]:
    p = []
    if export.get("schema") != ex.SCHEMA:
        return [f"schema {export.get('schema')!r}, expected {ex.SCHEMA!r}"]
    manifest = fixture.cm.load_manifest(fixture.MANIFEST)
    if export.get("manifest_sha256") != manifest["corpus_sha256"]:
        p.append("the export's corpus is not the committed manifest's")
    p += fixture.structure_problems(fixture.items()) + fixture.cm.text_problems(manifest, fixture.items(), fixture.SCHEMA)
    prereg = export.get("prereg_commit")
    if git:
        p += bench.prereg_problems(prereg) if prereg else ["no pre-registration commit"]
    raw = export.get("raw") or {}
    p += stt_problems(raw.get("stt_run") or {}, prereg)
    p += tts_problems(raw.get("tts_runs") or [])
    if p:
        return p
    try:
        derived = ex.derive(raw, export["draws"])
    except (KeyError, ValueError, TypeError, ZeroDivisionError) as e:
        return [f"cannot recompute the figures: {type(e).__name__}: {e}"]
    p += roundtrip_problems(raw.get("roundtrip_run"), raw["tts_runs"], derived["best_condition"], prereg)
    p += diff(export.get("derived"), derived)
    return p


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("export")
    ap.add_argument("--no-git", action="store_true", help="skip the pre-registration commit check (test copies)")
    a = ap.parse_args(argv)
    problems = check(json.loads(Path(a.export).read_text()), git=not a.no_git)
    if problems:
        print(f"{len(problems)} problem(s):\n  " + "\n  ".join(problems[:50]))
        return 1
    print("valid")
    return 0


if __name__ == "__main__":
    sys.exit(main())
