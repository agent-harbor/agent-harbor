#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Supertonic 3 for the bake-off, on the CPU: the card's SDK behind POST /synthesize.

    python3 server.py --models /models --port 8000 [--threads N]

The card's Quick Start is `TTS(...)`, `tts.get_voice_style(voice_name=...)` and
`tts.synthesize(text, voice_style=style, lang=...)` (supertonic 1.3.1). This
server loads the pinned ONNX files from a local directory with
auto_download=False (the SDK would otherwise fetch its own, different
revision), takes the first preset voice of the SDK's sorted list (F1;
preregistration.md § Voice: "its first preset voice") and synthesizes with
lang="bg" and the SDK's defaults (8 steps, speed 1.05).

- POST /synthesize {"text", "seed"} -> the whole mono PCM16 WAV at the model's
  rate (not streaming);
- GET /health -> {"status": "healthy", "voice": "F1", ...} once loaded.

The SDK draws its initial noise with numpy.random.randn, so each request seeds
numpy's global generator first. ONNX files load no Python code.
"""

from __future__ import annotations

import argparse
import sys
import threading
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

import serving  # noqa: E402

CANDIDATE = "supertonic"
VOICE = "F1"


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("--models", type=Path, default=Path("/models"))
    ap.add_argument("--port", type=int, default=8000)
    ap.add_argument("--threads", type=int, default=None, help="ONNX Runtime intra-op threads (default: its own)")
    a = ap.parse_args(argv)
    serving.verify_or_exit(CANDIDATE, a.models)
    import numpy as np
    from supertonic import TTS

    tts = TTS(model="supertonic-3", model_dir=a.models / CANDIDATE, auto_download=False,
              intra_op_num_threads=a.threads)
    if not tts.voice_style_names or tts.voice_style_names[0] != VOICE:
        sys.exit(f"the first preset voice is {tts.voice_style_names[:1]}, expected {VOICE}")
    style = tts.get_voice_style(voice_name=VOICE)
    lock = threading.Lock()

    def synth(text: str, seed: int | None) -> bytes:
        with lock:
            if seed is not None:
                np.random.seed(seed % 2**32)
            wav, _duration = tts.synthesize(text, voice_style=style, lang="bg")
            return serving.wav_bytes(wav, tts.sample_rate)

    serving.serve_json(synth, {"status": "healthy", "candidate": CANDIDATE, "voice": VOICE,
                               "rate": tts.sample_rate, "threads": a.threads}, a.port)
    return 0


if __name__ == "__main__":
    sys.exit(main())
