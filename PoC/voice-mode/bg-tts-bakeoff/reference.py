#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Make the shared reference voice (preregistration.md § Voice): macOS Daria saying
the 2026-11-26 test's reference sentence, written to a file and never played.

    python3 reference.py --out DIR    # DIR/daria-reference.wav and DIR/daria-reference.txt

`say -v Daria -o <file>.aiff` writes the speech to a file (with -o, `say`
does not use the speakers); `afconvert -f WAVE -d LEI16@24000 -c 1` makes a
24 kHz mono PCM16 WAV, exactly as the 2026-11-26 test made BgTTS's reference
(../bulgarian/tts.py, BgTts.speaker_embedding). The sentence is
../bulgarian/tts.SPEAKER_TEXT (imported), outside the bake-off corpus. Daria
is a stock synthetic voice, so no real person's voice is used.

macOS only (say, afconvert). The WAV and its transcript are then copied to
wherever a cloning server needs them; the sha256 printed here goes in the
run record.
"""

from __future__ import annotations

import argparse
import hashlib
import subprocess
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent / "bulgarian"))

import fixture  # noqa: E402  (VOICE = "Daria")

WAV_NAME = "daria-reference.wav"
TEXT_NAME = "daria-reference.txt"
AFCONVERT_24K = ("-f", "WAVE", "-d", "LEI16@24000", "-c", "1")


def speaker_text() -> str:
    """The 2026-11-26 test's reference sentence (../bulgarian/tts.SPEAKER_TEXT)."""
    import tts  # noqa: PLC0415  (imported late: it sets its own work-directory defaults)

    return tts.SPEAKER_TEXT


def make(out_dir: Path, run=subprocess.run) -> dict:
    """Render the reference into out_dir; returns its paths, transcript and sha256."""
    out_dir.mkdir(parents=True, exist_ok=True)
    wav, aiff, txt = out_dir / WAV_NAME, out_dir / "daria-reference.aiff", out_dir / TEXT_NAME
    text = speaker_text()
    run(["say", "-v", fixture.VOICE, "-o", str(aiff), text], check=True)  # -o: to a file, never the speakers
    run(["afconvert", *AFCONVERT_24K, str(aiff), str(wav)], check=True)
    aiff.unlink(missing_ok=True)
    txt.write_text(text + "\n", encoding="utf-8")
    return {"wav": str(wav), "transcript": text, "sha256": hashlib.sha256(wav.read_bytes()).hexdigest()}


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("--out", type=Path, required=True)
    a = ap.parse_args(argv)
    r = make(a.out)
    print(f"{r['wav']}\nsha256 {r['sha256']}\ntranscript: {r['transcript']}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
