#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Lay out C5's clips and data the way openWakeWord 0.6.0's train.py reads them.

    prepare_training.py --clips CLIPS --downloads DL --work WORK

- Splits CLIPS/positive and CLIPS/negative (from gen_clips.py) 90/10 into
  WORK/pansion_c5/{positive,negative}_{train,test}/, as hard links.
- Decodes the AudioSet balanced-train shards in DL/audioset/*.parquet to
  16 kHz mono WAVs in WORK/background/ (the background noise of
  c5-training.md § Training data).
- Writes WORK/stub/generate_samples.py and WORK/c5.yml (below).

train.py imports `generate_samples` from the Piper sample generator even
when no clips are generated (train.py line 639). The recipe uses
gen_clips.py's clips and never passes --generate_clips, so WORK/stub holds
a stand-in that raises if called. It is a stub, not a mock: nothing calls
it, and a call would mean that train.py was asked to make clips the recipe
does not allow.

The config keeps the release's example values (examples/custom_model.yml at
v0.6.0: 50,000 steps, layer size 32, negative weight 1,500, batch sizes)
except the false-alarm target, which c5-training.md fixes at 0.5 per hour.
"""

from __future__ import annotations

import argparse
import io
import os
import random
import sys
import wave
from pathlib import Path

import numpy as np

SEED = 20261130
SR = 16000
MODEL = "pansion_c5"
STUB = '''"""Stand-in for piper-sample-generator: C5 never generates clips here (prepare_training.py)."""


def generate_samples(*args, **kwargs):
    raise RuntimeError("C5 uses gen_clips.py's clips; train.py must not be run with --generate_clips")
'''


def split(src: Path, train: Path, test: Path, rng: random.Random) -> tuple[int, int]:
    files = sorted(src.glob("*.wav"))
    rng.shuffle(files)
    n_test = len(files) // 10
    for d in (train, test):
        d.mkdir(parents=True, exist_ok=True)
    for i, f in enumerate(files):
        dest = (test if i < n_test else train) / f.name
        if not dest.exists():
            os.link(f, dest)
    return len(files) - n_test, n_test


def background(parquets: list[Path], out: Path) -> int:
    import pyarrow.parquet as pq
    import soundfile as sf
    from scipy.signal import resample_poly
    out.mkdir(parents=True, exist_ok=True)
    n = 0
    for p in parquets:
        table = pq.read_table(p, columns=["audio"])
        for row in table.column("audio").to_pylist():
            try:
                data, rate = sf.read(io.BytesIO(row["bytes"]), dtype="float32", always_2d=True)
            except Exception as e:  # a clip the decoder cannot read is skipped, and counted
                print(f"skip {row.get('path')}: {e}", file=sys.stderr)
                continue
            mono = data.mean(axis=1)
            if rate != SR:
                g = np.gcd(rate, SR)
                mono = resample_poly(mono, SR // g, rate // g)
            with wave.open(str(out / f"{p.stem}-{n:05d}.wav"), "wb") as w:
                w.setnchannels(1)
                w.setsampwidth(2)
                w.setframerate(SR)
                w.writeframes((np.clip(mono, -1, 1) * 32767).astype(np.int16).tobytes())
            n += 1
    return n


def config(work: Path, dl: Path, n_pos: int, n_pos_val: int) -> str:
    return f"""model_name: "{MODEL}"
target_phrase:
  - "пансион"
custom_negative_phrases: []
n_samples: {n_pos}
n_samples_val: {n_pos_val}
tts_batch_size: 50
augmentation_batch_size: 16
piper_sample_generator_path: "{work / 'stub'}"
output_dir: "{work}"
rir_paths:
  - "{dl / 'mit_rirs'}"
background_paths:
  - "{work / 'background'}"
background_paths_duplication_rate:
  - 1
false_positive_validation_data_path: "{dl / 'validation_set_features.npy'}"
augmentation_rounds: 1
feature_data_files:
  "ACAV100M_sample": "{dl / 'openwakeword_features_ACAV100M_2000_hrs_16bit.npy'}"
batch_n_per_class:
  "ACAV100M_sample": 1024
  "adversarial_negative": 50
  "positive": 50
model_type: "dnn"
layer_size: 32
steps: 50000
max_negative_weight: 1500
target_false_positives_per_hour: 0.5
"""


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--clips", type=Path, required=True)
    ap.add_argument("--downloads", type=Path, required=True)
    ap.add_argument("--work", type=Path, required=True)
    a = ap.parse_args(argv)
    rng = random.Random(SEED)
    root = a.work / MODEL
    n_pos, n_pos_val = split(a.clips / "positive", root / "positive_train", root / "positive_test", rng)
    n_neg, n_neg_val = split(a.clips / "negative", root / "negative_train", root / "negative_test", rng)
    print(f"positive {n_pos}/{n_pos_val}, negative {n_neg}/{n_neg_val}")
    parquets = sorted((a.downloads / "audioset").glob("*.parquet"))
    if not parquets or not any((a.downloads / "mit_rirs").glob("*.wav")):
        print("missing augmentation data: the AudioSet shards or the MIT RIRs")
        return 1
    print(f"background clips: {background(parquets, a.work / 'background')}")
    (a.work / "stub").mkdir(parents=True, exist_ok=True)
    (a.work / "stub" / "generate_samples.py").write_text(STUB)
    (a.work / "c5.yml").write_text(config(a.work, a.downloads, n_pos, n_pos_val))
    print(f"wrote {a.work / 'c5.yml'}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
