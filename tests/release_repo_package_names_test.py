#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""The package-name guard on the repository input (BPP-M2p, PKG-AREQ10).

specs/Packaging.md PKG-AREQ10 (approved by Zahary Karadjov, 2026-11-21,
bpp-answers-2026-11-21d.md): every repository channel carries at most one
package file per format, package name, version and architecture, and no
channel publishes a package no packaging/nfpm/*.yaml declares.
scripts/check-repo-package-names.py reads each package's header, the way the
package manager does, and refuses:

- a header name no nFPM config declares (the retired agent-harbor-cli);
- a file whose name does not start with its header name and the version:
  electron-builder's agent-harbor-gui_<v>_amd64.deb and
  agent-harbor-gui-<v>.x86_64.rpm carry the header name agent-harbor;
- two files of one format with the same header name, version and
  architecture. v0.6.17's YUM input held the nFPM agent-harbor-0.6.17-1.x86_64.rpm
  and electron-builder's agent-harbor-gui-0.6.17.x86_64.rpm, both
  `agent-harbor` 0.6.17 x86_64
  (issues/2026-11-19-the-yum-repository-serves-two-different-agent-harbor-0-6-17-1-x86-64-packages-and-electron-builders-installs-no-usr-bin-ah.org).

The accepted set is the real nFPM configs built in all four formats.

Mock justification: the payloads are tests/lib/nfpm_packages.py's stand-ins,
because the guard reads only the package header, never a payload. The decoys
for electron-builder's packages are built with nFPM under the header name and
file name electron-builder used: the real file is 178 MB and is only in an
internal release, and the header fields the guard reads are the same.
"""

from __future__ import annotations

import importlib.util
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent / "lib"))
from nfpm_packages import PACKAGERS, ROOT, VERSION, build, config_text, require_tools, stage  # noqa: E402

# The keyring packages and the formats each is built in.
KEYRING_FORMATS = {"agent-harbor-archive-keyring": ("deb", "rpm"), "agent-harbor-keyring": ("archlinux",),
                   "agent-harbor-keys": ("apk",)}
KEYRINGS = tuple(KEYRING_FORMATS)


SCRIPT = ROOT / "scripts/check-repo-package-names.py"


def load_guard():
    """The guard as a library (its file name has dashes, so it is loaded by path)."""
    if not SCRIPT.exists():
        raise AssertionError(f"{SCRIPT.relative_to(ROOT)} does not exist")
    spec = importlib.util.spec_from_file_location("check_repo_package_names", SCRIPT)
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


DECOY_CONFIG = """\
name: agent-harbor
arch: amd64
version: {version}
maintainer: 'decoy <decoy@example.invalid>'
description: electron-builder's package, as far as the header goes
contents:
  - src: {payload}
    dst: /opt/Agent Harbor/agent-harbor-gui
"""


class RepoPackageNamesTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        require_tools()
        cls.guard = load_guard()
        cls.work = Path(tempfile.mkdtemp(prefix="repo-package-names-"))
        variables = stage(cls.work / "stage")
        cls.nfpm = cls.work / "nfpm"
        cls.nfpm.mkdir()
        cls.built: dict[tuple[str, str], Path] = {}
        # Each keyring package is built in its own formats only
        # (specs/Packaging.md § "The release key and its keyring package", §
        # "Signed Arch and Alpine repositories").
        for name in ("agent-harbor", "agent-harbor-fs", "agent-harbor-ai-tools") + KEYRINGS:
            text = config_text(name, variables)
            for packager in KEYRING_FORMATS.get(name, PACKAGERS):
                package = build(text, packager, cls.work / "out" / f"{name}-{packager}")
                cls.built[(name, packager)] = shutil.copy2(package, cls.nfpm / package.name)
        # electron-builder's .deb and .rpm, header name agent-harbor, version
        # without a release, file name agent-harbor-gui (v0.6.17's names).
        payload = cls.work / "decoy-payload"
        payload.write_text("stand-in\n")
        decoy = DECOY_CONFIG.format(version=VERSION, payload=payload)
        cls.decoys = {}
        for packager, file_name in (("deb", f"agent-harbor-gui_{VERSION}_amd64.deb"),
                                    ("rpm", f"agent-harbor-gui-{VERSION}.x86_64.rpm")):
            package = build(decoy, packager, cls.work / "out" / f"decoy-{packager}")
            cls.decoys[packager] = package.rename(package.with_name(file_name))
        # The retired CLI-only package, as the v0.6.17 repositories carried it.
        cli = config_text("agent-harbor-fs", variables).replace("name: agent-harbor-fs", "name: agent-harbor-cli")
        cls.cli = build(cli, "deb", cls.work / "out" / "cli-deb")

    @classmethod
    def tearDownClass(cls) -> None:
        shutil.rmtree(cls.work, ignore_errors=True)

    def directory(self, *packages: Path) -> Path:
        directory = Path(tempfile.mkdtemp(dir=self.work, prefix="input-"))
        for package in packages:
            shutil.copy2(package, directory / package.name)
        return directory

    def run_cli(self, directory: Path) -> subprocess.CompletedProcess[str]:
        return subprocess.run([sys.executable, "-I", str(SCRIPT), str(directory)], capture_output=True, text=True)

    def test_reader_returns_name_version_and_architecture_in_every_format(self) -> None:
        # Vacuity guard: a reader that returned nothing would accept anything.
        expected_arch = {"deb": "amd64", "rpm": "x86_64", "archlinux": "x86_64", "apk": "x86_64"}
        for packager in PACKAGERS:
            header = self.guard.read_header(self.built[("agent-harbor", packager)])
            self.assertEqual((header.format, header.name, header.version, header.arch),
                             (packager, "agent-harbor", VERSION, expected_arch[packager]), packager)

    def test_declared_names_are_the_nfpm_configs(self) -> None:
        self.assertEqual(self.guard.declared_names(ROOT / "packaging/nfpm"),
                         {"agent-harbor", "agent-harbor-fs", "agent-harbor-ai-tools", *KEYRINGS})

    def test_the_nfpm_set_is_accepted(self) -> None:
        # Vacuity guard: the set holds the keyring package's .deb and .rpm.
        self.assertIn(("agent-harbor-archive-keyring", "rpm"), self.built)
        header = self.guard.read_header(self.built[("agent-harbor-archive-keyring", "rpm")])
        self.assertEqual((header.name, header.arch), ("agent-harbor-archive-keyring", "noarch"))
        # And the Arch and .apk keyring packages, architecture-independent.
        header = self.guard.read_header(self.built[("agent-harbor-keyring", "archlinux")])
        self.assertEqual((header.name, header.arch), ("agent-harbor-keyring", "any"))
        header = self.guard.read_header(self.built[("agent-harbor-keys", "apk")])
        self.assertEqual((header.name, header.arch), ("agent-harbor-keys", "noarch"))
        result = self.run_cli(self.nfpm)
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_the_v0_6_17_yum_input_is_refused_naming_both_files(self) -> None:
        rpms = [path for (name, packager), path in self.built.items() if packager == "rpm"]
        result = self.run_cli(self.directory(*rpms, self.decoys["rpm"]))
        self.assertEqual(result.returncode, 1, result.stderr)
        duplicate = [line for line in result.stderr.splitlines() if "agent-harbor 0.6.17 x86_64" in line]
        self.assertTrue(duplicate, result.stderr)
        self.assertIn(self.built[("agent-harbor", "rpm")].name, duplicate[0])
        self.assertIn(self.decoys["rpm"].name, duplicate[0])

    def test_a_file_not_named_after_its_header_is_refused(self) -> None:
        for packager in ("deb", "rpm"):
            result = self.run_cli(self.directory(self.decoys[packager]))
            self.assertEqual(result.returncode, 1, result.stderr)
            self.assertIn(f"{self.decoys[packager].name}: header name agent-harbor", result.stderr)

    def test_an_undeclared_name_is_refused(self) -> None:
        result = self.run_cli(self.directory(*self.built.values(), self.cli))
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertIn(f"{self.cli.name}: agent-harbor-cli is not a package any packaging/nfpm/*.yaml declares",
                      result.stderr)

    def test_an_empty_directory_exits_1(self) -> None:
        empty = self.directory()
        (empty / "latest-linux.yml").write_text("not a package\n")
        result = self.run_cli(empty)
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertIn("holds no packages", result.stderr)

    def test_usage_errors_exit_2(self) -> None:
        self.assertEqual(self.run_cli(self.work / "missing").returncode, 2)
        result = subprocess.run([sys.executable, "-I", str(SCRIPT)], capture_output=True, text=True)
        self.assertEqual(result.returncode, 2)

    def test_an_unreadable_package_is_refused(self) -> None:
        directory = self.directory()
        (directory / "agent-harbor_0.6.17-1_amd64.deb").write_bytes(b"not an ar archive")
        result = self.run_cli(directory)
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertIn("agent-harbor_0.6.17-1_amd64.deb: cannot read the package header", result.stderr)


if __name__ == "__main__":
    unittest.main()
