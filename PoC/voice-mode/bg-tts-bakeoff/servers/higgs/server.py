#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Higgs TTS 3 (4B) for the bake-off: SGLang-Omni's `sgl-omni serve`, started on the pinned weights.

    python3 server.py --models /models --port 8000

The model card names SGLang-Omni as its serving stack (README § SGLang Usage,
AGENTS.md Path B), which already serves the documented API (POST
/v1/audio/speech with `references`, `seed`, `stream` and `response_format`;
GET /health), so this wrapper adds no HTTP code. It verifies every pinned
file under --models (pins.json; a mismatch stops it) and runs the server on
that local directory, offline (HF_HUB_OFFLINE=1), with torch loads forced
weights-only. The weights are safetensors.

Unverified until the first container start (flagged in the bake-off report):
- `--host 0.0.0.0` (the card shows only `--port`);
- that SGLang-Omni needs no other repository for the Higgs audio codec: the
  card ships only model.safetensors, and offline mode makes a missing one fail
  at start-up instead of being fetched unpinned;
- fit on a 24 GB card: AGENTS.md calls 24 GB "reported to work, not officially
  verified", so its static memory is capped (--mem-fraction-static 0.6, about
  9.9 GB) and the bench sends one request at a time.
"""

from __future__ import annotations

import argparse
import os
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

import serving  # noqa: E402

CANDIDATE = "higgs"


def command(models: Path, port: int) -> list[str]:
    return ["sgl-omni", "serve", "--model-path", str(models / CANDIDATE), "--host", "0.0.0.0",
            # No --max-running-requests: the Higgs pipeline config has no such top-level field
            # (sgl-omni refused it in the first development window), and the bench sends one
            # request at a time anyway.
            "--port", str(port),
            # SGLang's static memory budget (weights + KV pool). In this SGLang it is a fraction
            # of the memory free when the engine starts (about 16.5 GB beside the card's other
            # services), not of the whole card: 0.45 left no KV cache after the 8 GB of weights
            # (the first development window; SGLang's minimum was 0.486). 0.6 is about 9.9 GB,
            # inside main-manager's 13 GB for the shared GPU; the watchdog reads the whole card.
            "--mem-fraction-static", os.environ.get("BAKEOFF_MEM_FRACTION_STATIC", "0.6")]


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("--models", type=Path, default=Path("/models"))
    ap.add_argument("--hf-home", type=Path, default=Path("/hf"))
    ap.add_argument("--port", type=int, default=8000)
    a = ap.parse_args(argv)
    serving.verify_or_exit(CANDIDATE, a.models)
    cmd = command(a.models, a.port)
    print("exec", " ".join(cmd), flush=True)
    os.execvpe(cmd[0], cmd, serving.offline_env(a.hf_home))
    return 0


if __name__ == "__main__":
    sys.exit(main())
