#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The `sandbox-crates-musl` Nix check builds no WebUI derivation.

specs/Agents-Branch-Gates.md AGG-AREQ1. Evaluates the check's real derivation
closure with Nix (nothing is built) and fails while it holds a WebUI
derivation. The dev shell's `nix` wrapper evaluates only a clean checkout, and
an evaluation takes tens of seconds, so this runs from the manual-stage hook
`verify-sandbox-musl-source` (`prek run --hook-stage manual
verify-sandbox-musl-source`), not at every commit; the commit-time hook reads
the check's `src` from the Nix text instead
(scripts/hooks/test_sandbox_musl_trigger.py).
"""

from __future__ import annotations

import json
import os
import subprocess
import sys
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
CHECK_NAME = "sandbox-crates-musl"


def check_closure_names(system: str) -> list[str]:
    """Names of every derivation the check's build depends on, from Nix.

    Evaluated through bash so that the dev shell's `nix` wrapper (BASH_ENV,
    scripts/nix-env.sh), which points the `platform` input at the checkout,
    applies. Evaluation only: nothing is built.
    """
    attr = f".#checks.{system}.{CHECK_NAME}"
    result = subprocess.run(
        ["bash", "-c", f"nix derivation show --recursive '{attr}'"],
        cwd=ROOT,
        capture_output=True,
        text=True,
        check=False,
        timeout=900,
    )
    if result.returncode != 0:
        raise AssertionError(f"nix derivation show {attr} failed:\n{result.stderr[-2000:]}")
    shown = json.loads(result.stdout)
    # Newer Nix nests the derivations under "derivations".
    derivations = shown.get("derivations", shown)
    return sorted({drv.get("name", path) for path, drv in derivations.items()})


@unittest.skipUnless(
    sys.platform == "linux" and os.uname().machine in ("x86_64", "aarch64"),
    "the musl check exists for Linux x86_64 and aarch64 only",
)
class SandboxMuslSourceTest(unittest.TestCase):
    """The check builds from the Rust sources alone.

    specs/Agents-Branch-Gates.md (AGG-AREQ1): none of the crates the check
    builds reads the WebUI bundle, yet its source used to be the workspace
    with the bundle overlaid, so the hermetic WebUI build (a Yarn install and
    a Vite build) ran for every landing that changed the WebUI, and was part
    of the 561 s cold build measured on nixos-ci-bare-001 on 2026-12-09.
    """

    @classmethod
    def setUpClass(cls) -> None:
        cls.names = check_closure_names(f"{os.uname().machine}-linux")

    def test_the_closure_holds_the_rust_workspace_source(self) -> None:
        # Vacuity guard: an evaluation that returned nothing would pass the
        # next test.
        self.assertIn("ah-rust-workspace-src-no-webui", self.names)
        self.assertTrue(any(name.startswith("ah-sandbox-crates-musl-check") for name in self.names), self.names)

    def test_the_check_does_not_build_the_webui(self) -> None:
        # The WebUI derivations: ah-webui-build-src, ah-webui-csr, and the
        # workspace source with the bundle overlaid (ah-rust-workspace-src).
        webui = [name for name in self.names if name.startswith("ah-webui") or name == "ah-rust-workspace-src"]
        self.assertEqual(webui, [], "the sandbox-crates-musl check depends on a WebUI build")


if __name__ == "__main__":
    unittest.main()
