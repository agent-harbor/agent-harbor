#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Run the producer's CLI policy from its Reprobuild graph edge.

The consumer's development shell must not select Harbor's compiler or Cargo
cache. dev-bin/just enters Harbor's pinned shell before evaluating its policy;
Windows Just recipes perform their own Repro environment activation.
"""

import os
import subprocess
from pathlib import Path


def main() -> int:
    root = Path(__file__).resolve().parent.parent
    environment = os.environ.copy()
    for key in ("IN_NIX_SHELL", "CARGO_TARGET_DIR", "RUSTC_WORKSPACE_WRAPPER"):
        environment.pop(key, None)
    launcher = "just" if os.name == "nt" else str(root / "dev-bin" / "just")
    return subprocess.run(
        [launcher, "build-cli-repro"], cwd=root, env=environment, check=False
    ).returncode


if __name__ == "__main__":
    raise SystemExit(main())
