#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""scripts/stage-nfpm-electron-tree.sh: the app the nFPM package carries (BPP-M2p size follow-up).

The nFPM agent-harbor package carries electron-builder's linux-unpacked tree
with each CLI binary in resources/cli/ that the payload's bin/ also carries
replaced by a relative link to ../../../../../bin/<name>. The script stages a
copy; the source tree, whose digests the electron-linux-x64-app manifest
records, must not change. scripts/build-lightweight-packages.sh runs it with
the names read from packaging/nfpm/agent-harbor.yaml.

No mocks: the script runs on a real directory tree, and the links are checked
by resolving them in a payload laid out as the package installs it.
"""

from __future__ import annotations

import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
SCRIPT = ROOT / "scripts/stage-nfpm-electron-tree.sh"
NAMES = ("ah", "ah-fs-snapshots-daemon", "llm-api-proxy", "oq", "ah-mcp-connector", "appium")


class StageNfpmElectronTreeTest(unittest.TestCase):
    def setUp(self) -> None:
        self.work = Path(tempfile.mkdtemp(prefix="stage-nfpm-electron-tree-"))
        self.addCleanup(shutil.rmtree, self.work, True)
        self.app = self.work / "linux-unpacked"
        (self.app / "resources/cli").mkdir(parents=True)
        (self.app / "locales").mkdir()
        for name in ("ah", "ah-fs-snapshots-daemon", "llm-api-proxy", "oq", "ah-mcp-connector", "ah-background",
                     "agentharborfs-fuse"):
            (self.app / "resources/cli" / name).write_text(f"electron {name}\n")
            (self.app / "resources/cli" / name).chmod(0o755)
        (self.app / "agent-harbor-gui").write_text("gui\n")
        (self.app / "agent-harbor-gui").chmod(0o755)
        (self.app / "resources/app.asar").write_text("asar\n")
        (self.app / "resources/app.asar").chmod(0o644)
        (self.app / "libEGL-link.so").symlink_to("agent-harbor-gui")

    def stage(self, destination: Path, *names: str) -> subprocess.CompletedProcess[str]:
        return subprocess.run(["bash", str(SCRIPT), str(self.app), str(destination), *names],
                              capture_output=True, text=True)

    def snapshot(self, root: Path) -> dict[str, tuple[str, int, str]]:
        result = {}
        for path in sorted(root.rglob("*")):
            info = path.lstat()
            kind = "l" if path.is_symlink() else "d" if path.is_dir() else "f"
            value = os.readlink(path) if kind == "l" else path.read_text() if kind == "f" else ""
            result[path.relative_to(root).as_posix()] = (kind, info.st_mode & 0o7777, value)
        return result

    def test_each_named_cli_copy_becomes_a_link_into_the_payload_bin(self) -> None:
        before = self.snapshot(self.app)
        # The app as the package installs it: <payload>/opt/agent-harbor/electron.
        payload = self.work / "pkg/0.6.17"
        destination = payload / "opt/agent-harbor/electron"
        result = self.stage(destination, *NAMES)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.snapshot(self.app), before, "the source tree must not change")
        for name in NAMES[:5]:
            link = destination / "resources/cli" / name
            self.assertEqual(os.readlink(link), f"../../../../../bin/{name}")
            self.assertIn(f"resources/cli/{name} -> ../../../../../bin/{name}", result.stdout)
        # appium is a payload the app does not carry; ah-background and
        # agentharborfs-fuse are not this package's payloads: they stay files.
        self.assertFalse((destination / "resources/cli/appium").exists())
        for name in ("ah-background", "agentharborfs-fuse"):
            self.assertFalse((destination / "resources/cli" / name).is_symlink())
        # Everything else is the source, modes and the app's own links kept.
        staged = self.snapshot(destination)
        self.assertEqual({path: record for path, record in staged.items()
                          if not re.fullmatch(r"resources/cli/(ah|ah-fs-snapshots-daemon|llm-api-proxy|oq|"
                                              r"ah-mcp-connector)", path)},
                         {path: record for path, record in before.items()
                          if not re.fullmatch(r"resources/cli/(ah|ah-fs-snapshots-daemon|llm-api-proxy|oq|"
                                              r"ah-mcp-connector)", path)})
        # The links resolve to the payload's bin/, as installed and as copied
        # by activation (`cp -a`, links kept).
        (payload / "bin").mkdir()
        (payload / "bin/ah").write_text("payload ah\n")
        self.assertEqual((destination / "resources/cli/ah").read_text(), "payload ah\n")
        activated = self.work / "versions/0.6.17"
        activated.parent.mkdir()
        subprocess.run(["cp", "-a", f"{payload}/.", f"{activated}/"], check=True)
        self.assertEqual((activated / "opt/agent-harbor/electron/resources/cli/ah").resolve(),
                         (activated / "bin/ah").resolve())

    def test_refusals_leave_nothing_behind(self) -> None:
        cases = {
            "no ah among the names": (("oq",), "the names do not include ah"),
            "a name with a directory": (("ah", "../ah"), "not a file name: '../ah'"),
            "dot-dot": (("ah", ".."), "not a file name: '..'"),
        }
        for label, (names, message) in cases.items():
            with self.subTest(label):
                destination = self.work / f"out-{label.replace(' ', '-')}"
                result = self.stage(destination, *names)
                self.assertEqual(result.returncode, 1, result.stdout)
                self.assertIn(message, result.stderr)
                self.assertFalse(destination.exists())
        self.assertEqual(sorted(path.name for path in self.work.iterdir()), ["linux-unpacked"],
                         "no staging directory is left behind")

    def test_an_app_without_its_cli_is_refused(self) -> None:
        (self.app / "resources/cli/ah").unlink()
        result = self.stage(self.work / "out", "ah")
        self.assertEqual(result.returncode, 1)
        self.assertIn("the app has no regular file resources/cli/ah", result.stderr)

    def test_an_existing_destination_is_refused(self) -> None:
        (self.work / "out").mkdir()
        result = self.stage(self.work / "out", "ah")
        self.assertEqual(result.returncode, 1)
        self.assertIn("the destination exists", result.stderr)
        self.assertEqual(list((self.work / "out").iterdir()), [])

    def test_usage(self) -> None:
        self.assertEqual(self.stage(self.work / "out").returncode, 2)

    def test_the_build_script_stages_the_package_s_own_payloads(self) -> None:
        # build-lightweight-packages.sh reads the names from the config, so a
        # payload added to agent-harbor.yaml is linked without a second list.
        text = (ROOT / "scripts/build-lightweight-packages.sh").read_text()
        self.assertIn("stage-nfpm-electron-tree.sh", text)
        config = (ROOT / "packaging/nfpm/agent-harbor.yaml").read_text()
        names = re.findall(r"^  - src: \$\{BINDIR\}/(\S+)$", config, re.M)
        self.assertEqual(set(names), set(NAMES))


if __name__ == "__main__":
    unittest.main(verbosity=2)
