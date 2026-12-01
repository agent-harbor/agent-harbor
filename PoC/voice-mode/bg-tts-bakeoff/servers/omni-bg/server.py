#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""OmniVoice-BG for the bake-off: the card's Python API behind POST /synthesize.

    python3 server.py --models /models --ref-audio /ref/daria-reference.wav \\
        --ref-text-file /ref/daria-reference.txt --port 8000

The fine-tune's card (preslaff/omnivoice-bg, Usage) loads the model with
`OmniVoice.from_pretrained(...)` and synthesizes with
`model.generate(text=..., ref_audio=...)`; the base card (k2-fsa/OmniVoice)
adds `ref_text` and loads on CUDA in float16. The card publishes no server
(its "OmniVoice-BG server" is not released), so this is a minimal one:

- POST /synthesize {"text", "seed"} -> the whole 24 kHz mono PCM16 WAV (not
  streaming: generate() returns the finished waveform);
- GET /health -> {"status": "healthy", ...} once the model is loaded (the
  server only listens after loading).

Each request seeds every generator first (omnivoice.utils.common.fix_random_seed,
the card's "seed decoding for reproducibility"), then calls generate() with the
fixed reference clip and its transcript and the library's default generation
settings (pins.json `generation`). The text goes in as given: the bench sends
plain text, and the stress-marked texts only in omni-bg's secondary condition.

The model directory is the fine-tune's files plus the base model's
audio_tokenizer/ (the Higgs Audio V2 codec), laid out by pins.json's `local`
paths; from_pretrained finds audio_tokenizer/ there and downloads nothing.
Every file is verified against pins.json first; the weights are safetensors.
"""

from __future__ import annotations

import argparse
import hashlib
import os
import sys
import threading
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

import serving  # noqa: E402

CANDIDATE = "omni-bg"


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("--models", type=Path, default=Path("/models"))
    ap.add_argument("--ref-audio", type=Path, required=True)
    ap.add_argument("--ref-text-file", type=Path, required=True)
    ap.add_argument("--port", type=int, default=8000)
    ap.add_argument("--device", default="cuda:0")
    a = ap.parse_args(argv)
    serving.verify_or_exit(CANDIDATE, a.models)
    # Offline, and every torch.load weights-only, before the stack is imported.
    os.environ.update(serving.offline_env(Path("/tmp/hf-unused")))
    import torch
    from omnivoice import OmniVoice
    from omnivoice.utils.common import fix_random_seed

    ref_text = a.ref_text_file.read_text(encoding="utf-8").strip()
    model = OmniVoice.from_pretrained(str(a.models / "omni-bg" / "model"), device_map=a.device, dtype=torch.float16)
    rate = int(model.sampling_rate)
    lock = threading.Lock()

    def synth(text: str, seed: int | None) -> bytes:
        with lock:
            if seed is not None:
                fix_random_seed(seed)
            audio = model.generate(text=text, ref_audio=str(a.ref_audio), ref_text=ref_text)
            return serving.wav_bytes(audio[0], rate)

    serving.serve_json(synth, {"status": "healthy", "candidate": CANDIDATE, "rate": rate,
                               "reference_sha256": hashlib.sha256(a.ref_audio.read_bytes()).hexdigest()}, a.port)
    return 0


if __name__ == "__main__":
    sys.exit(main())
