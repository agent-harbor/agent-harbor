#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""The native-package upgrade harnesses install agent-harbor, not agent-harbor-cli (BPP-M2p).

specs/Packaging.md § Package Hierarchy (PKG-AREQ10, approved by Zahary
Karadjov, 2026-11-21, amended: agent-harbor-cli removed at once): the
CLI-only `agent-harbor-cli` is retired, and `agent-harbor` carries `ah` and
its activation, depending on `agent-harbor-fs` and `agent-harbor-ai-tools`
of its own version. The opt-in harnesses in tests/native-linux-package-upgrade/
(Docker and Incus, apt, dnf, apk and pacman, upgrade and rollback) and the
package install checks (scripts/verify-*-install.sh,
scripts/lib/verify-installed-cli.sh) used `agent-harbor-cli` as the light
package at version N and N+1 (BPP-M2p deliverable "Tests that used
agent-harbor-cli as the light N/N+1 package ... move to agent-harbor-fs plus
a stub-Electron agent-harbor").

The static cases read the harnesses: none builds, installs, queries or
documents `agent-harbor-cli`; every runner builds the three packages at both
versions through nfpm-package-set.py; every guest driver installs
`agent-harbor` with both components. The build case expands each config the
way the runners do, for all four packagers, and builds it with nFPM from a
staging directory that holds only the four binaries the runners stage: the
stand-ins fill the rest, `agent-harbor` depends on its components at its own
version, and no distribution dependency is left but tmux and fuse3.

Mock justification: the build case's four staged binaries are stand-in
files, as in the other nFPM tests (tests/lib/nfpm_packages.py); what is under
test is the harness wiring and the expanded configs, which are real.
"""

from __future__ import annotations

import re
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
HARNESS_DIR = ROOT / "tests/native-linux-package-upgrade"
sys.path.insert(0, str(ROOT / "tests/lib"))
from nfpm_packages import PACKAGERS, build, pkginfo, require_tools, run  # noqa: E402

RETIRED = "agent-harbor-cli"
PACKAGE_SET = ("agent-harbor-fs", "agent-harbor-ai-tools", "agent-harbor")
# The files of part 6: the harnesses, their design notes, and the package
# install checks.
HARNESS_FILES = sorted([*HARNESS_DIR.glob("*.sh"), *HARNESS_DIR.glob("*.md"), *HARNESS_DIR.glob("*.py"),
                        *(ROOT / "scripts").glob("verify-*-install.sh"),
                        ROOT / "scripts/lib/verify-installed-cli.sh"])
RUNNERS = sorted(HARNESS_DIR.glob("run-*upgrade-test.sh"))
DRIVERS = sorted(HARNESS_DIR.glob("guest-*-driver.sh"))
# How each guest driver names the agent-harbor package file without matching
# agent-harbor-fs or agent-harbor-ai-tools.
FILE_GLOB = {"deb": "agent-harbor_*.deb", "rpm": "agent-harbor-[0-9]*.rpm",
             "pacman": "agent-harbor-[0-9]*.pkg.tar.zst", "apk": "agent-harbor_*.apk"}
SETUP = ("expand", "0.0.100")


class HarnessWiringTest(unittest.TestCase):
    def test_the_file_lists_are_not_empty(self) -> None:
        self.assertGreaterEqual(len(RUNNERS), 24)
        self.assertGreaterEqual(len(DRIVERS), 16)

    def test_no_harness_names_the_retired_package(self) -> None:
        offenders = [f"{path.relative_to(ROOT)}:{number}"
                     for path in HARNESS_FILES
                     for number, line in enumerate(path.read_text().splitlines(), 1) if RETIRED in line]
        self.assertEqual(offenders, [], f"{RETIRED} is retired (PKG-AREQ10)")

    def test_every_runner_builds_the_package_set_at_both_versions(self) -> None:
        for runner in RUNNERS:
            text = runner.read_text()
            with self.subTest(runner=runner.name):
                self.assertIn('"$SCRIPT_DIR/nfpm-package-set.py" expand', text)
                self.assertNotIn("sed -e \"s|\\${VERSION}", text)
                for package in PACKAGE_SET:
                    for version in ("VERSION_N", "VERSION_N_PLUS_ONE"):
                        self.assertRegex(text, rf'build_package {package} "\${version}"')

    def test_every_driver_installs_agent_harbor_with_both_components(self) -> None:
        for driver in DRIVERS:
            family = driver.name.split("-")[1]
            text = driver.read_text()
            with self.subTest(driver=driver.name):
                self.assertIn(FILE_GLOB[family], text)
                for component in PACKAGE_SET[:2]:
                    self.assertIn(f"/{component}", text)
                # Every install list that names agent-harbor names both
                # components with it: agent-harbor depends on them at its own
                # version, and the guests resolve them from the files given.
                for block in re.findall(r'(?:(?:^ *"\$PACKAGES_DIR/[^\n]*\n)+)', text, re.M):
                    if FILE_GLOB[family] in block:
                        for component in PACKAGE_SET[:2]:
                            self.assertIn(f"/{component}", block, block)


class ExpandedConfigTest(unittest.TestCase):
    """nfpm-package-set.py's configs build in every format from the runners' staging."""

    @classmethod
    def setUpClass(cls) -> None:
        require_tools("nfpm", "bsdtar", "dpkg-deb", "rpm")
        cls.work = Path(tempfile.mkdtemp(prefix="native-upgrade-harness-"))
        staging = cls.work / "staging"
        (staging / "bin").mkdir(parents=True)
        (staging / "lib").mkdir()
        # The binaries the runners stage from the portable Nix outputs.
        for name in ("ah", "ah-fs-snapshots-daemon", "agentharborfs-fuse", "llm-api-proxy"):
            (staging / "bin" / name).write_text(f"staged {name}\n")
        cls.staging = staging

    @classmethod
    def tearDownClass(cls) -> None:
        subprocess.run(["rm", "-rf", "--", str(cls.work)], check=False)

    def expand(self, package: str, packager: str) -> Path:
        output = self.work / f"{package}-{packager}.yaml"
        arch = {"deb": "amd64", "rpm": "x86_64", "archlinux": "x86_64", "apk": "x86_64"}[packager]
        result = subprocess.run([sys.executable, str(HARNESS_DIR / "nfpm-package-set.py"), *SETUP[:1], package,
                                 SETUP[1], arch, str(self.staging), str(output)], capture_output=True, text=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        return output

    def test_the_staged_binaries_are_kept(self) -> None:
        self.expand("agent-harbor", "deb")
        self.assertEqual((self.staging / "bin/ah").read_text(), "staged ah\n")

    def test_each_config_builds_with_only_its_own_and_the_base_image_dependencies(self) -> None:
        allowed = re.compile(r"^(!|agent-harbor|tmux$|fuse3$)")
        for packager in PACKAGERS:
            for package in PACKAGE_SET:
                with self.subTest(packager=packager, package=package):
                    built = build(self.expand(package, packager).read_text(), packager,
                                  self.work / f"out-{package}-{packager}")
                    depends, recommends = relations(built, packager)
                    self.assertEqual(recommends, [])
                    self.assertEqual([name for name in depends if not allowed.match(name)], [])
                    if package == "agent-harbor":
                        for component in PACKAGE_SET[:2]:
                            self.assertTrue(any(name.startswith(component) and "0.0.100" in name
                                                for name in depends), depends)


def relations(package: Path, packager: str) -> tuple[list[str], list[str]]:
    """The dependency and recommendation names, with their versions, as the package manager reads them."""
    if packager == "deb":
        fields = {key: run("dpkg-deb", "-f", str(package), key).strip() for key in ("Depends", "Recommends")}
        depends = [re.sub(r"\s+", "", item) for item in fields["Depends"].split(",") if item.strip()]
        return depends, [item for item in fields["Recommends"].split(",") if item.strip()]
    if packager == "rpm":
        depends = [line.replace(" ", "") for line in run("rpm", "-qp", "--requires", str(package)).splitlines()
                   if line and not line.startswith(("rpmlib(", "/bin/sh"))]
        return depends, run("rpm", "-qp", "--recommends", str(package)).split()
    info = pkginfo(package)
    return [value for key, value in info if key == "depend"], [value for key, value in info if key == "optdepend"]

if __name__ == "__main__":
    unittest.main()
