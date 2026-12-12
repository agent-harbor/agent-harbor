# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""The GnuPG programs the keyring tests run (gpg, gpgv, gpgconf).

The dev shell carries no GnuPG of its own, only rpm, whose rpmsign runs the
GnuPG rpm was built with (`rpm --eval '%__gpg'`). A program is taken from the
directory of the `gpg` on PATH when there is one, else from that GnuPG's
directory: the same rule as scripts/lib/gnupg-tools.sh.
"""

from __future__ import annotations

import shutil
import subprocess
from pathlib import Path


def tool(name: str) -> str:
    """The path of GnuPG program `name`; AssertionError when there is none."""
    candidates = [shutil.which("gpg")]
    if shutil.which("rpm"):
        candidates.append(subprocess.run(["rpm", "--eval", "%__gpg"], capture_output=True, text=True).stdout.strip())
    for gpg in candidates:
        if gpg and Path(gpg).is_file() and (Path(gpg).parent / name).is_file():
            return str(Path(gpg).parent / name)
    raise AssertionError(f"{name} is not beside a gpg on PATH or rpm's GnuPG: run inside the dev shell")
