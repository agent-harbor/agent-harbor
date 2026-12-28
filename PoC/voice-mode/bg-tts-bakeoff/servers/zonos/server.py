#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""ZONOS3-Mini for the bake-off: Zyphra's own CUDA server, started on the pinned weights.

    python3 server.py --models /models --port 1919

Zyphra's repository (github.com/Zyphra/ZONOS3-Mini, at the commit pins.json
names, built into the image by the Dockerfile) already serves the documented
API (docs/api.md: POST /v2/generate, streamed float32 PCM at 44.1 kHz, GET
/v2/health), so this wrapper adds no HTTP code. It:

1. verifies every pinned file under --models (pins.json; a mismatch stops it);
2. builds a Hugging Face cache snapshot of the pinned revision from those files
   (../serving.hf_snapshot), because the server resolves its weights as
   hf://Zyphra/ZONOS3-Mini/... at `main` (docs/release_checkpoints.md);
3. runs servers/sgl/scripts/serve.sh offline (HF_HUB_OFFLINE=1) with
   TORCH_FORCE_WEIGHTS_ONLY_LOAD=1: the release checkpoints are .pt/.pth
   files, and this makes every torch.load weights-only, so no checkpoint can
   run code (preregistration.md: "Checkpoints load without unpickling code").
   If a checkpoint holds anything but tensors, the server fails to start
   rather than unpickle it.

Unverified until the first container start (flagged in the bake-off report):
- serve.sh's `--host 0.0.0.0` (its README shows `--port` appended; it binds
  127.0.0.1 by default, so the flag is needed for the bench to reach it);
- that offline hf:// resolution finds the snapshot through refs/main.
"""

from __future__ import annotations

import argparse
import os
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

import serving  # noqa: E402

CANDIDATE = "zonos"
REPO_DIR = Path(os.environ.get("ZONOS3_DIR", "/opt/zonos3"))


def command(port: int) -> list[str]:
    """Zyphra's launcher with the bake-off's port, reachable from the bench."""
    return [str(REPO_DIR / "servers/sgl/scripts/serve.sh"), "--host", "0.0.0.0", "--port", str(port)]


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("--models", type=Path, default=Path("/models"))
    ap.add_argument("--hf-home", type=Path, default=Path("/hf"))
    ap.add_argument("--port", type=int, default=1919)
    a = ap.parse_args(argv)
    serving.verify_or_exit(CANDIDATE, a.models)
    serving.hf_snapshot(CANDIDATE, a.models, a.hf_home)
    cmd = command(a.port)
    print("exec", " ".join(cmd), flush=True)
    os.execvpe(cmd[0], cmd, serving.offline_env(a.hf_home))
    return 0


if __name__ == "__main__":
    sys.exit(main())
