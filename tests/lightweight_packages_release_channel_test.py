#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""The release's nFPM packages carry release-channel binaries (IS-M9, dev channel).

specs/Local-State-Channels.md § "Build channels" (DBISO-AREQ1, DBISO-AREQ11):
a release build is a `release`-channel build. The `build-linux` job of
release.yml sets AH_BUILD_CHANNEL=release, but Nix builds do not see it: a
Nix output is `release` only if its derivation sets the channel itself, as
the `*-portable-release` outputs do. scripts/build-lightweight-packages.sh
built `.#ah-portable`, `.#ah-fs-snapshots-daemon-portable` and
`.#llm-api-proxy-portable` whatever the channel, so the `ah` of every
published .deb, .rpm, .apk and Arch package was a dev build
(issues/2026-11-13-the-published-linux-portable-ah-reports-version-dev-and-channel-dev-instead-of-the-release-version-and-channel.org).

Checked here:

1. build-lightweight-packages.sh selects its payload outputs from
   AH_BUILD_CHANNEL the way scripts/stage-electron-linux-portable-cli.sh
   does: unset or `dev` gives the `-portable` outputs, `release` gives
   `ah-portable-release`, `ah-fs-snapshots-daemon-portable-release` and
   `llm-api-proxy-portable-release` (oq, ah-mcp-connector and the
   AgentHarborFS, AI-tool and Appium payloads have no channel), and any
   other value is refused with exit 2 before anything is built. The
   script's own `--print-payload-attributes` mode is run for real; it
   prints the attributes and builds nothing.
2. In release.yml's build-linux, which sets AH_BUILD_CHANNEL=release, every
   nFPM package step runs before the WebUI embed step. The release outputs
   refuse to evaluate a dirty tree, and the embed's `git add --force`
   dirties it (release dry run 41732659870; nix/packages.nix
   releaseChannelEnv), so a package step after it would fail. Before the
   embed, the release `ah` embeds the WebUI the flake builds itself
   (nix/packages.nix webuiClientDir), as the Electron app's does.
3. The Justfile's bundle recipes call the script without setting
   AH_BUILD_CHANNEL, so the job's value reaches it.

No mocks: the script runs unchanged (its attribute mode stops before Nix),
and the workflow and Justfile are the real files.
"""

from __future__ import annotations

import os
import re
import subprocess
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
SCRIPT = ROOT / "scripts/build-lightweight-packages.sh"
WORKFLOW = ROOT / ".github/workflows/release.yml"
CHANNELLED = ("ah", "ah-fs-snapshots-daemon", "llm-api-proxy")
UNCHANNELLED = {
    "agentharborfs-fuse": "agentharborfs-fuse-portable",
    "agentharborfs-daemon": "agentharborfs-daemon-portable",
    "agentharborfs-interpose-shim": "agentharborfs-interpose-shim-portable",
    "oq": "oq-portable",
    "ah-mcp-connector": "ah-mcp-connector-portable",
    "ai-coding-agents": "ai-coding-agents-portable",
}
# The steps that build an nFPM package: `just bundle-<format>[-fs|-cli]` and
# `just bundle-ai-tools-<format>`, not the Nix bundler's `bundle-*-nix`.
NFPM_STEP = re.compile(r"\bjust bundle-(?:(?:deb|rpm|apk|archlinux)(?:-fs|-cli)?|ai-tools-(?:deb|rpm|apk|arch))\s*$",
                       re.M)
EMBED_STEP = re.compile(r"\bjust build-webui-csr-embed\s*$", re.M)


def attributes(channel: str | None) -> subprocess.CompletedProcess[str]:
    environment = {key: value for key, value in os.environ.items() if key != "AH_BUILD_CHANNEL"}
    if channel is not None:
        environment["AH_BUILD_CHANNEL"] = channel
    return subprocess.run(["bash", str(SCRIPT), "--print-payload-attributes"], capture_output=True, text=True,
                          env=environment, cwd=ROOT)


def build_linux_steps() -> tuple[str, list[str]]:
    """build-linux's job header and its steps' texts, in order."""
    text = WORKFLOW.read_text()
    match = re.search(r"^  build-linux:\n(?P<body>.*?)(?=^  [a-z0-9-]+:\n)", text, re.M | re.S)
    assert match, "release.yml has no build-linux job"
    body = match.group("body")
    header, _, steps = body.partition("\n    steps:\n")
    return header, re.split(r"^      - ", steps, flags=re.M)[1:]


class PayloadChannelTest(unittest.TestCase):
    def selection(self, channel: str | None) -> dict[str, str]:
        result = attributes(channel)
        self.assertEqual(result.returncode, 0, result.stderr)
        rows = [line.split("\t") for line in result.stdout.splitlines() if line]
        self.assertTrue(rows and all(len(row) == 2 for row in rows), result.stdout)
        return dict(rows)

    def test_dev_and_unset_select_the_dev_outputs(self) -> None:
        for channel in (None, "dev"):
            with self.subTest(channel=channel):
                self.assertEqual(self.selection(channel),
                                 {**{binary: f"{binary}-portable" for binary in CHANNELLED}, **UNCHANNELLED})

    def test_release_selects_the_release_outputs(self) -> None:
        self.assertEqual(self.selection("release"),
                         {**{binary: f"{binary}-portable-release" for binary in CHANNELLED}, **UNCHANNELLED})

    def test_an_unknown_channel_is_refused(self) -> None:
        result = attributes("nightly")
        self.assertEqual(result.returncode, 2, result.stdout + result.stderr)
        self.assertIn("Unsupported AH_BUILD_CHANNEL: nightly", result.stderr)


class ReleaseWorkflowTest(unittest.TestCase):
    def test_build_linux_packages_before_the_webui_embed(self) -> None:
        header, steps = build_linux_steps()
        self.assertRegex(header, r"(?m)^      AH_BUILD_CHANNEL: release$")
        nfpm = [index for index, step in enumerate(steps) if NFPM_STEP.search(step)]
        embed = [index for index, step in enumerate(steps) if EMBED_STEP.search(step)]
        # Vacuity guard: 4 packages (fs, cli, ai-tools, unified) x 4 formats.
        self.assertEqual(len(nfpm), 16, nfpm)
        self.assertEqual(len(embed), 1, embed)
        late = [steps[index].splitlines()[0] for index in nfpm if index > embed[0]]
        self.assertEqual(late, [], "nFPM package steps after the WebUI embed evaluate the release outputs "
                                   "against a dirty tree")

    def test_bundle_recipes_pass_the_channel_through(self) -> None:
        justfile = (ROOT / "Justfile").read_text()
        recipes = re.findall(r"^(bundle-[a-z-]+):\n((?:    .*\n)+)", justfile, re.M)
        lightweight = {name: body for name, body in recipes if "build-lightweight-packages.sh" in body}
        self.assertGreaterEqual(len(lightweight), 16, sorted(lightweight))
        for name, body in lightweight.items():
            self.assertNotIn("AH_BUILD_CHANNEL", body, name)


if __name__ == "__main__":
    unittest.main()
