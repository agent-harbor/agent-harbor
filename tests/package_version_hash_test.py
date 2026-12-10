#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""A commit hash is never taken as a package version, whatever it starts with.

A release dry run builds the nFPM packages from a commit, so
scripts/build-lightweight-packages.sh derives the package version from
`git describe --tags --always`, which is an abbreviated hash. Hashes that
start with a letter got the prefix `0.0.0+`; a hash that starts with a digit
did not. When every character of it is a digit, nFPM reads it as a semantic
version: the .deb's `Version` becomes `8250371856.0.0-1`, while the relation
`agent-harbor-fs (= 8250371856-1)` of agent-harbor's `depends:` keeps the text
it was given. apt then cannot install agent-harbor, and release dry run
46298029534 (commit 82503718566) failed "Verify Linux packages in containers"
with "E: Unable to correct problems, you have held broken packages".

The script's `--print-version` mode prints the version it would build with
and builds nothing; it is run for real here. No mock: the script is the
unit under test.
"""

import os
import subprocess
import sys
import unittest
from pathlib import Path

SCRIPT = Path(__file__).resolve().parents[1] / "scripts" / "build-lightweight-packages.sh"


def version(value: str) -> str:
    environment = {key: item for key, item in os.environ.items() if key not in {"VERSION", "AH_BUILD_CHANNEL"}}
    environment["VERSION"] = value
    completed = subprocess.run(
        ["bash", str(SCRIPT), "--print-version"], capture_output=True, text=True, env=environment, check=False
    )
    if completed.returncode != 0:
        raise AssertionError(f"--print-version failed for {value!r}: {completed.stderr}")
    return completed.stdout.strip()


class PackageVersionTest(unittest.TestCase):
    def test_a_release_version_is_kept(self) -> None:
        self.assertEqual(version("0.6.18"), "0.6.18")
        self.assertEqual(version("1.2.3-rc1"), "1.2.3-rc1")

    def test_a_hash_that_is_only_digits_is_prefixed(self) -> None:
        # The hash of release dry run 46298029534.
        self.assertEqual(version("8250371856"), "0.0.0+8250371856")

    def test_a_hash_that_starts_with_a_digit_is_prefixed(self) -> None:
        self.assertEqual(version("9edbf3e434"), "0.0.0+9edbf3e434")

    def test_a_hash_that_starts_with_a_letter_is_prefixed(self) -> None:
        self.assertEqual(version("fbacb36018"), "0.0.0+fbacb36018")

    def test_every_hash_prefix_length_is_prefixed(self) -> None:
        # A short abbreviation of an all-digit hash must not become a version either.
        for length in range(4, 41):
            with self.subTest(length=length):
                self.assertTrue(version(("1234567890" * 4)[:length]).startswith("0.0.0+"))


if __name__ == "__main__":
    sys.exit(unittest.main(verbosity=2))
