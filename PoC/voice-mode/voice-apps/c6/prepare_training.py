#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Lay out C6's clips for openWakeWord 0.6.0's train.py, as C5 did (../c5/prepare_training.py).

    prepare_training.py --clips OUT/training --downloads DL --work NEW_WORK

The only changes from C5 (../p1b-preregistration.md § Training): the model
is named pansion_c6, and its positives and negatives are the training
speakers' clips (gen_clips.py --role training): positives are the
"positive" clips, negatives are the "near_miss" and "continuation" clips.
They are split 90/10 into train.py's own train and test folders, as C5's
were; that split is train.py's internal check only. C6's threshold is fixed
on the held-out voices by run_c6.py. Every other setting, the background
noise and the room impulse responses are C5's, from the same DL directory,
and DL's feature files must match voices.json (fetch.py verify-features).
"""

from __future__ import annotations

import argparse
import json
import os
import random
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
C5_PREPARE = HERE.parent / "c5" / "prepare_training.py"

MODEL = "pansion_c6"
SEED = 20261224


def gather(clips: Path, kinds: tuple[str, ...], dest: Path) -> int:
    """Hard-link every clip of these kinds into one flat folder (names keep the speaker)."""
    dest.mkdir(parents=True, exist_ok=False)
    n = 0
    for spk in sorted(p for p in clips.iterdir() if p.is_dir()):
        for kind in kinds:
            for f in sorted((spk / kind).glob("*.wav")):
                os.link(f, dest / f"{spk.name}-{f.name}")
                n += 1
    return n


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--clips", type=Path, required=True)
    ap.add_argument("--downloads", type=Path, required=True)
    ap.add_argument("--work", type=Path, required=True)
    a = ap.parse_args(argv)
    import fetch
    spec = json.loads(fetch.VOICES.read_text())
    problems = fetch.verify_features(spec, a.downloads)
    if problems:
        print("\n".join(problems))
        return 1
    import importlib.util
    mod = importlib.util.spec_from_file_location("c5_prepare", C5_PREPARE)
    c5 = importlib.util.module_from_spec(mod)
    mod.loader.exec_module(c5)
    a.work.mkdir(parents=True, exist_ok=False)
    flat = a.work / "flat"
    n_pos = gather(a.clips, ("positive",), flat / "positive")
    n_neg = gather(a.clips, ("near_miss", "continuation"), flat / "negative")
    rng = random.Random(SEED)
    root = a.work / MODEL
    p_tr, p_te = c5.split(flat / "positive", root / "positive_train", root / "positive_test", rng)
    n_tr, n_te = c5.split(flat / "negative", root / "negative_train", root / "negative_test", rng)
    print(f"positive {n_pos}: {p_tr}/{p_te}; negative {n_neg}: {n_tr}/{n_te}")
    parquets = sorted((a.downloads / "audioset").glob("*.parquet"))
    if not parquets or not any((a.downloads / "mit_rirs").glob("*.wav")):
        print("missing augmentation data: the AudioSet shards or the MIT RIRs")
        return 1
    print(f"background clips: {c5.background(parquets, a.work / 'background')}")
    (a.work / "stub").mkdir(parents=True)
    (a.work / "stub" / "generate_samples.py").write_text(c5.STUB.replace("C5 uses gen_clips.py", "C6 uses gen_clips.py"))
    cfg = c5.config(a.work, a.downloads, p_tr, p_te)
    old = f'model_name: "{c5.MODEL}"'
    if cfg.count(old) != 1:
        print("C5's config template changed; refusing to guess")
        return 1
    (a.work / "c6.yml").write_text(cfg.replace(old, f'model_name: "{MODEL}"'))
    print(f"wrote {a.work / 'c6.yml'}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
