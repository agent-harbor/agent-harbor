#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""VA-P6: lays out an existing set of one speaker's sentences as p6_gate.py's takes.

    p6_import.py --src DIR --label adult1 --out SET_DIR

The first member of set H is the operator's own Bulgarian real-voice set: 30
sentences `s01.wav` … `s30.wav` (16 kHz mono), recorded earlier on a headset
(p6-preregistration.md § Test set). The split is by sentence number only,
fixed here before any of them is scored:

- enrollment: s01+s02, s03+s04, s05+s06, each pair joined into one passage
  of about 8 s (Voice Activation's enrollment reads three passages of about
  10 s);
- calibration (the say-it takes, MN-Q6): s07 … s11;
- test: s12 … s30.

Runs on the host that keeps the audio; it only copies and joins WAVs there.
"""

from __future__ import annotations

import argparse
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
from p6_fixture import read_wav, write_wav  # noqa: E402

ENROLL = (("s01", "s02"), ("s03", "s04"), ("s05", "s06"))
CALIB = ("s07", "s08", "s09", "s10", "s11")
TEST = tuple(f"s{i:02d}" for i in range(12, 31))
GAP_S = 0.3          # silence between two joined sentences


def main(argv: list[str] | None = None) -> int:
    import numpy as np
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--src", type=Path, required=True)
    ap.add_argument("--label", required=True, help="a label such as adult1, never a name")
    ap.add_argument("--out", type=Path, required=True)
    a = ap.parse_args(argv)
    d = a.out / a.label
    gap = np.zeros(int(GAP_S * 16000), dtype=np.float32)
    for n, pair in enumerate(ENROLL):
        parts = []
        for s in pair:
            parts += [read_wav(a.src / f"{s}.wav"), gap]
        write_wav(d / f"enroll-{n:02d}.wav", np.concatenate(parts[:-1]))
    for n, s in enumerate(CALIB):
        write_wav(d / f"calib-{n:02d}.wav", read_wav(a.src / f"{s}.wav"))
    for n, s in enumerate(TEST):
        write_wav(d / f"test-{n:02d}.wav", read_wav(a.src / f"{s}.wav"))
    print(f"{d}: 3 enrollment passages, {len(CALIB)} calibration and {len(TEST)} test takes")
    return 0


if __name__ == "__main__":
    sys.exit(main())
