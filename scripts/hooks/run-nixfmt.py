#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# prek hook: run `nixfmt` over the .nix files prek passes as argv, but
# short-circuit to a no-op on Windows where `nixfmt` isn't packaged.
#
# The bash-based conditional-skip pattern used by
# verify-windows-toolchain-locks depends on `uname`/`$OSTYPE` making it
# through prek's child shell — that's flaky on Windows (prek's shell had
# neither `uname` on PATH nor a matching `$OSTYPE`/`$WINDIR` value in
# practice). Python's `os.name == 'nt'` is a hard fact from CreateProcess,
# so it never surprises us.

import os
import shutil
import subprocess
import sys


def main(argv: list[str]) -> int:
    if os.name == "nt":
        # nixfmt has no native Windows build; the Nix devshell / CI (Linux)
        # is the authoritative formatter for .nix files.
        print(
            "Skipping nixfmt: unavailable in this Windows environment",
            file=sys.stderr,
        )
        return 0
    nixfmt = shutil.which("nixfmt")
    if not nixfmt:
        print("nixfmt: not found on PATH", file=sys.stderr)
        return 127
    return subprocess.run([nixfmt, *argv]).returncode


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
