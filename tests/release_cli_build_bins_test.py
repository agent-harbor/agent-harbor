#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The Linux release CLI recipes build exactly the binaries the release ships.

`cargo build --package P` builds every binary of P. For the Linux CLI recipes
that meant ah-cli's probes, `ah-fs-snapshots-daemonctl` and llm-api-proxy's
`capture-agent-request-fixtures` and probes, none of which ships. Linking one
of them on a Linux arm64 guest failed with `gcc: Argument list too long` and
failed the whole Electron arm64 job (release dry run 45768959783, twice, on two
guests), after an hour and a half of compiling.

`build-cli-linux-arm64` and `build-cli-linux-x64` therefore name the binaries
with `--bin`, and this test requires that list to equal the one
scripts/stage-linux-cli-binaries.sh stages, less `oq`, which
scripts/build-oq-from-cargo-lock.py builds. It reads the real files; nothing is
mocked.
"""

import re
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
JUSTFILE = (ROOT / "Justfile").read_text()
STAGE = (ROOT / "scripts" / "stage-linux-cli-binaries.sh").read_text()
# Built by its own recipe step, not by the `cargo build` of these packages.
BUILT_ELSEWHERE = {"oq"}


def staged_binaries() -> set[str]:
    lists = re.findall(r"for binary in ([a-z0-9_ -]+); do", STAGE)
    assert lists, "no `for binary in ...; do` list in stage-linux-cli-binaries.sh"
    assert len(set(lists)) == 1, f"the staging script lists differ: {lists}"
    return set(lists[0].split())


def recipe_cargo_line(recipe: str) -> str:
    match = re.search(rf"^{re.escape(recipe)}:\n((?:    .*\n)+)", JUSTFILE, re.M)
    assert match, f"recipe {recipe} not found in the Justfile"
    lines = [l for l in match.group(1).splitlines() if l.strip().startswith("cargo build")]
    assert len(lines) == 1, f"{recipe}: expected one `cargo build` line, found {lines}"
    return lines[0]


class ReleaseCliBuildBins(unittest.TestCase):
    def check(self, recipe: str, triple: str) -> None:
        line = recipe_cargo_line(recipe)
        self.assertIn(f"--target {triple}", line)
        bins = set(re.findall(r"--bin ([A-Za-z0-9_-]+)", line))
        self.assertEqual(bins, staged_binaries() - BUILT_ELSEWHERE)
        packages = set(re.findall(r"--package ([A-Za-z0-9_-]+)", line))
        # `--bin` narrows the targets; the packages (and so the feature
        # resolution) stay as they were.
        self.assertEqual(
            packages, {"ah-cli", "ah-fs-snapshots-daemon", "llm-api-proxy", "ah-mcp-connector"}
        )

    def test_arm64_recipe_builds_only_the_staged_binaries(self) -> None:
        self.check("build-cli-linux-arm64", "aarch64-unknown-linux-gnu")

    def test_x64_recipe_builds_only_the_staged_binaries(self) -> None:
        self.check("build-cli-linux-x64", "x86_64-unknown-linux-gnu")

    def test_the_scan_sees_the_staged_list(self) -> None:
        # Guards the scan: an empty or changed list must not pass silently.
        self.assertGreaterEqual(len(staged_binaries()), 4)


if __name__ == "__main__":
    unittest.main()
