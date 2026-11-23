#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""The CLI-only Homebrew formula is retired in favour of the cask (BPP-M2p).

specs/Packaging.md § What Goes in the DMG vs. What's Separate and PKG-AREQ10
(approved by Zahary Karadjov, 2026-11-21, bpp-answers-2026-11-21d.md, G5 (a)
amended: "no users, so retire the CLI-only Homebrew formula straight away in
favour of the cask. No deprecation window"). Checked:

- packaging/homebrew holds the cask template and no formula;
- no script or recipe of this repository writes, updates or verifies a
  formula: update-homebrew-formula.sh and verify-homebrew-formula.sh are gone,
  and no Justfile recipe or workflow step names them;
- stage-homebrew-tap-release-assets.sh stages the cask (and the CLI tarball the
  nixpkgs darwin package downloads from the tap's release) and no Formula/.

The tap's own deletion of Formula/agent-harbor.rb (and of the formula update
in its publish-release-assets.yml) is the matching change in
agent-harbor/homebrew-tap; the channel probe's RETIRED report for a formula
still in the tap is a separate BPP-M2p deliverable.

No mocks: the checks read the repository's files.
"""

from __future__ import annotations

import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]


class HomebrewFormulaRetiredTest(unittest.TestCase):
    def test_only_the_cask_is_packaged(self) -> None:
        self.assertTrue((ROOT / "packaging/homebrew/agent-harbor.rb.cask").is_file(), "vacuity guard: the cask")
        self.assertFalse((ROOT / "packaging/homebrew/agent-harbor.rb").exists(), "the CLI-only formula is retired")

    def test_no_script_or_recipe_maintains_a_formula(self) -> None:
        for script in ("scripts/update-homebrew-formula.sh", "scripts/verify-homebrew-formula.sh"):
            self.assertFalse((ROOT / script).exists(), script)
        for path in [ROOT / "Justfile", *sorted((ROOT / ".github/workflows").glob("*.yml"))]:
            text = path.read_text()
            for name in ("update-homebrew-formula", "verify-homebrew-formula", "packaging/homebrew/agent-harbor.rb\n"):
                self.assertNotIn(name, text, f"{path.relative_to(ROOT)} names {name.strip()}")

    def test_the_staging_script_stages_no_formula(self) -> None:
        text = (ROOT / "scripts/stage-homebrew-tap-release-assets.sh").read_text()
        code = "\n".join(line for line in text.splitlines() if not line.lstrip().startswith("#"))
        self.assertIn("Casks/agent-harbor.rb", code, "vacuity guard: the cask is staged")
        self.assertNotRegex(code, r"Formula/", "the staging script must not stage a formula")
        self.assertNotIn("update the Homebrew formula", text)


if __name__ == "__main__":
    unittest.main()
