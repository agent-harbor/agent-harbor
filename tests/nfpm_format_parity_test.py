#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""The four nFPM formats of each package install the same files (IS-M9, G3).

specs/Packaging.md § "Package Components": "The `agent-harbor` nFPM package
(`.deb`, `.rpm`, `.pkg.tar.zst`, `.apk`) installs `/usr/bin/oq` as the same
stable launcher as `/usr/bin/ah`". Today
that holds by construction, since each config has one `contents:` list and no
override changes it; nothing checked it, so a future
`overrides.<format>.contents` or packager setting could drop a link from one
format with every test green.

Issue (resolved, in git history): issues/2026-11-19-no-test-checks-that-the-four-nfpm-formats-install-the-same-usr-bin-links-and-payloads.org.

For each packaging/nfpm config, real nFPM packages are built in the four
formats and listed the way each package manager lists them (dpkg-deb -c,
rpm -qp, bsdtar -tv). Checked:

- every format installs the same paths with the same modes, except the
  entries the config itself restricts to one packager (`packager:`, today
  only the .apk's OpenRC service, IS-M6);
- the /usr/bin set of each package is the one below;
- every /usr/bin entry is the repository's agent-harbor-launcher, byte for
  byte, mode 0755, with a payload of the same name under
  usr/lib/agent-harbor/pkg/<version>/bin/.

The negative control builds agent-harbor.yaml with an apk-only `contents:`
override that drops /usr/bin/oq, and the comparison must name the
difference, so the check cannot pass vacuously.

Mock justification: the payloads are tests/lib/nfpm_packages.py's stand-in
files. What is compared is which paths each packager writes and with which
modes, which does not depend on the payloads' contents; the launchers,
units, policy, desktop entry and scripts are the repository's real files.
"""

from __future__ import annotations

import re
import shutil
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent / "lib"))
from nfpm_packages import (CONFIGS, FORMATS, PACKAGERS, ROOT, VERSION, build, config_text, files, member,  # noqa: E402
                           packager_only_paths, require_tools, stage)
from nfpm_packages import parity_problems as compare  # noqa: E402

LAUNCHER = ROOT / "packaging/nfpm/launchers/agent-harbor-launcher"
# The /usr/bin set each package installs (the parity draft's § 2 table).
USR_BIN = {
    # AgentHarborFS's two links are agent-harbor-fs's alone (BPP-M2p).
    # agent-harbor-gui launches the Electron app (BPP-M2p).
    "agent-harbor": {"ah", "ah-fs-snapshots-daemon", "llm-api-proxy", "oq", "agent-harbor-gui"},
    "agent-harbor-fs": {"agentharborfs-fuse", "agentharborfs-daemon"},
    "agent-harbor-ai-tools": {"codex", "codex-acp", "claude-code-acp"},
    # A .deb and an .rpm of keys only, each with its own file (`packager:`).
    "agent-harbor-archive-keyring": set(),
    # The Arch and .apk keyring packages, one format each: keys only.
    "agent-harbor-keyring": set(),
    "agent-harbor-keys": set(),
}
# One `contents:` entry of a config (the negative control drops one).
ENTRY = re.compile(r"^  - src: .*\n(?P<body>(?:    .*\n)+)", re.M)


class FormatParityTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        require_tools("nfpm", "bsdtar", "dpkg-deb", "rpm", "rpm2cpio")
        cls.work = Path(tempfile.mkdtemp(prefix="nfpm-format-parity-"))
        cls.variables = stage(cls.work / "stage")

    @classmethod
    def tearDownClass(cls) -> None:
        shutil.rmtree(cls.work, ignore_errors=True)

    def packages(self, name: str, text: str) -> dict[str, Path]:
        """The config's packages in each of its formats (FORMATS; the keyring has two)."""
        return {packager: build(text, packager, self.work / name / packager)
                for packager in FORMATS.get(name, PACKAGERS)}

    def test_every_format_installs_the_same_files(self) -> None:
        for name in CONFIGS:
            with self.subTest(config=name):
                text = config_text(name, self.variables)
                packages = self.packages(name, text)
                listings = {packager: files(packager, package) for packager, package in packages.items()}
                self.assertTrue(all(listings.values()), "vacuity guard: every listing has files")
                self.assertEqual(compare(listings, packager_only_paths(text)), [])

                for packager, listing in listings.items():
                    usr_bin = {path.removeprefix("usr/bin/") for path in listing if path.startswith("usr/bin/")}
                    self.assertEqual(usr_bin, USR_BIN[name], f"{name} {packager}")
                    for link in sorted(usr_bin):
                        self.assertEqual(listing[f"usr/bin/{link}"], "-rwxr-xr-x", f"{name} {packager} {link}")
                        self.assertEqual(member(packager, packages[packager], f"usr/bin/{link}"),
                                         LAUNCHER.read_bytes(), f"{name} {packager}: usr/bin/{link} is not the launcher")
                        payload = (f"usr/lib/agent-harbor/pkg/{VERSION}/opt/agent-harbor/electron/agent-harbor-gui"
                                   if link == "agent-harbor-gui" else f"usr/lib/agent-harbor/pkg/{VERSION}/bin/{link}")
                        self.assertIn(payload, listing, f"{name} {packager}: usr/bin/{link} has no payload")

    def test_a_format_specific_contents_override_is_caught(self) -> None:
        # Negative control: the apk alone loses /usr/bin/oq.
        text = config_text("agent-harbor", self.variables)
        entries = [match.group(0) for match in ENTRY.finditer(text)]
        self.assertEqual(sum("dst: /usr/bin/oq\n" in entry for entry in entries), 1, "vacuity guard: one oq link entry")
        kept = "".join("  " + line + "\n" for entry in entries if "dst: /usr/bin/oq\n" not in entry
                       for line in entry.splitlines())
        text = text.replace("\n  apk:\n", f"\n  apk:\n    contents:\n{kept}", 1)
        packages = self.packages("agent-harbor-without-apk-oq", text)
        listings = {packager: files(packager, package) for packager, package in packages.items()}
        self.assertNotIn("usr/bin/oq", listings["apk"], "the override did not take effect")
        self.assertIn("usr/bin/oq is only in the deb package of the pair apk/deb", compare(listings, packager_only_paths(text)))


if __name__ == "__main__":
    unittest.main()
