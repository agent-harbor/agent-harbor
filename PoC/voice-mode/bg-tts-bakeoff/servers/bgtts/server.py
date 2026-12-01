#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""BgTTS-38M-V2 for the bake-off, on the CPU: the 2026-11-26 test's BgTts class behind POST /synthesize.

    python3 server.py --work /work --reference /ref/daria-reference.wav --port 8000

The call demo's service clones Piper dimitar and takes no reference, so bgtts
runs the earlier test's own synthesizer instead (preregistration.md, the
paragraph after the candidates table): ../../../bulgarian/tts.py's BgTts,
imported, not copied. It loads the checkpoint with weights_only=True, clones
the voice from a reference WAV through MioCodec's global embedding, and
samples with the card's settings (tts.BGTTS_SAMPLING), seeding torch per
synthesis. This server adds only the HTTP layer:

- POST /synthesize {"text", "seed"} -> the whole 24 kHz mono PCM16 WAV (not streaming);
- GET /health -> {"status": "healthy", "reference_sha256": ...} once loaded.

`--work` is tts.py's work directory (VUC_BG_WORK): its `models/` and
`torch-home/` hold the pinned files at pins.json's `local` paths, and every
one is verified before anything is imported. BgTts reads its reference from
<work>/bgtts-speaker-daria.wav; the shared Daria reference (../../reference.py,
the same `say`/afconvert render the earlier test made) is copied there, and a
different file already in its place stops the server. Torch loads are forced
weights-only for the whole process (TORCH_FORCE_WEIGHTS_ONLY_LOAD), which also
covers torchaudio's WavLM load inside MioCodec.
"""

from __future__ import annotations

import argparse
import hashlib
import os
import shutil
import sys
import threading
from pathlib import Path

HERE = Path(__file__).resolve()
sys.path.insert(0, str(HERE.parents[1]))  # servers/ (serving.py)

import serving  # noqa: E402

CANDIDATE = "bgtts"
REF_NAME = "bgtts-speaker-daria.wav"  # where tts.BgTts.speaker_embedding reads it
# ../bulgarian, from the repository checkout or from the image (Dockerfile keeps the same layout).
BULGARIAN = Path(os.environ.get("BAKEOFF_BULGARIAN", HERE.parents[3] / "bulgarian"))


def place_reference(work: Path, reference: Path) -> str:
    """Put the shared reference where BgTts reads it; refuse to replace a different one."""
    dst = work / REF_NAME
    want = hashlib.sha256(reference.read_bytes()).hexdigest()
    if dst.exists():
        if hashlib.sha256(dst.read_bytes()).hexdigest() != want:
            sys.exit(f"{dst} exists and is not the given reference; refusing to replace it")
    else:
        shutil.copyfile(reference, dst)
    return want


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("--work", type=Path, default=Path("/work"))
    ap.add_argument("--reference", type=Path, required=True)
    ap.add_argument("--port", type=int, default=8000)
    a = ap.parse_args(argv)
    serving.verify_or_exit(CANDIDATE, a.work)
    ref_sha = place_reference(a.work, a.reference)
    os.environ.update(serving.offline_env(a.work / "hf"))
    os.environ.update(VUC_BG_WORK=str(a.work), TORCH_HOME=str(a.work / "torch-home"))
    for p in (BULGARIAN, BULGARIAN.parent / "latency", BULGARIAN.parent / "conductor"):
        sys.path.append(str(p))
    import tts  # noqa: PLC0415  (the 2026-11-26 test's synthesizers; reads VUC_BG_WORK at import)

    engine = tts.BgTts()
    engine.load()
    lock = threading.Lock()

    def synth(text: str, seed: int | None) -> bytes:
        with lock:
            audio, rate = engine.synth(text, tts.SEED if seed is None else seed)
            return serving.wav_bytes(audio, rate)

    serving.serve_json(synth, {"status": "healthy", "candidate": CANDIDATE, "rate": 24000,
                               "reference_sha256": ref_sha, "threads": tts.THREADS}, a.port)
    return 0


if __name__ == "__main__":
    sys.exit(main())
