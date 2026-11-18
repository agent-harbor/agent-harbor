#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Each Electron Linux release artifact carries its architecture's AppImage, deb and rpm.

issues/2026-11-18-collect-electron-artifacts-misses-the-x64-appimage-so-no-release-carries-it.org:
electron-builder 26.18.1 names the x64 AppImage `Agent Harbor-<version>.AppImage`,
with no architecture, and the arm64 one `Agent Harbor-<version>-arm64.AppImage`
(specs/Agent-Harbor-GUI.md fact A9; scripts/appimage-toolset.py
`release_images`). scripts/collect-electron-artifacts.sh looked for an x64
AppImage only under names carrying `x86_64` or `x64`, and for no arm64 AppImage
at all, so it copied the deb and the rpm and nothing else. v0.6.17 was
published with no AppImage, and nothing failed.

The cases run the real collector (through its `just` recipe's script) and the
real `run:` script of release.yml's "Require the x64 AppImage, deb and rpm"
step in verify-electron-linux.

Mock justification: the electron-builder output directory is a fixture of
empty files under the exact names electron-builder 26.18.1 writes for
`--linux AppImage deb rpm --x64` and `--arm64` (the names are taken from the
release job logs cited in the issue). The real outputs exist only after a
multi-hour release build, and only their names reach the code under test.
"""

from __future__ import annotations

import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest

import yaml


ROOT = Path(__file__).resolve().parents[1]
COLLECTOR = ROOT / "scripts/collect-electron-artifacts.sh"
RELEASE_WORKFLOW = ROOT / ".github/workflows/release.yml"
VERIFY_JOB = "verify-electron-linux"
REQUIRE_STEP = "Require the x64 AppImage, deb and rpm"
VERSION = "9.8.7"

# What electron-builder 26.18.1 writes to release/<version>/ for each
# architecture: the three packages, its update metadata and debug files, and
# the unpacked app directory.
PACKAGES = {
    "x64": [
        f"Agent Harbor-{VERSION}.AppImage",
        f"agent-harbor-gui_{VERSION}_amd64.deb",
        f"agent-harbor-gui-{VERSION}.x86_64.rpm",
    ],
    "arm64": [
        f"Agent Harbor-{VERSION}-arm64.AppImage",
        f"agent-harbor-gui_{VERSION}_arm64.deb",
        f"agent-harbor-gui-{VERSION}.aarch64.rpm",
    ],
}
OTHER_OUTPUTS = {
    "x64": ["latest-linux.yml", "linux-unpacked/agent-harbor-gui"],
    "arm64": ["latest-linux-arm64.yml", "linux-arm64-unpacked/agent-harbor-gui"],
}
COMMON_OUTPUTS = ["builder-debug.yml", "builder-effective-config.yaml"]


class Tree:
    """A checkout-shaped directory holding electron-app/package.json and the
    electron-builder outputs of the given architectures."""

    def __init__(self, base: Path, arches: list[str], omit: tuple[str, ...] = ()) -> None:
        self.root = base / "tree"
        release = self.root / "electron-app/release" / VERSION
        release.mkdir(parents=True)
        (self.root / "electron-app/package.json").write_text(
            f'{{ "name": "agent-harbor-gui", "version": "{VERSION}" }}\n')
        for name in COMMON_OUTPUTS:
            (release / name).touch()
        for arch in arches:
            for name in PACKAGES[arch] + OTHER_OUTPUTS[arch]:
                if name in omit:
                    continue
                (release / name).parent.mkdir(parents=True, exist_ok=True)
                (release / name).touch()

    def collect(self, arch: str) -> subprocess.CompletedProcess[str]:
        return subprocess.run([str(COLLECTOR), arch], cwd=self.root, text=True, capture_output=True,
                              check=False)

    def dist(self) -> list[str]:
        dist = self.root / "dist"
        return sorted(p.name for p in dist.iterdir()) if dist.is_dir() else []


def require_step_script() -> str:
    workflow = yaml.safe_load(RELEASE_WORKFLOW.read_text())
    steps = workflow["jobs"][VERIFY_JOB]["steps"]
    names = [step.get("name") for step in steps]
    if REQUIRE_STEP not in names:
        raise AssertionError(f"{VERIFY_JOB} has no step {REQUIRE_STEP!r}: {names}")
    # It must run before the containers do, which skip a format they cannot find.
    if names.index(REQUIRE_STEP) > names.index("Verify Electron packages"):
        raise AssertionError(f"{REQUIRE_STEP!r} runs after 'Verify Electron packages'")
    return steps[names.index(REQUIRE_STEP)]["run"]


class CollectElectronArtifacts(unittest.TestCase):
    def setUp(self) -> None:
        self.work = Path(tempfile.mkdtemp(prefix="collect-electron-artifacts-"))

    def tearDown(self) -> None:
        shutil.rmtree(self.work, ignore_errors=True)

    def assert_collects(self, tree: Tree, arch: str) -> None:
        result = tree.collect(arch)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual(tree.dist(), sorted(PACKAGES[arch]), result.stdout + result.stderr)

    def test_each_runner_collects_its_three_packages(self) -> None:
        # The release jobs: each runner's release directory holds one architecture.
        for arch in ("x64", "arm64"):
            with self.subTest(arch=arch):
                tree = Tree(self.work / arch, [arch])
                self.assert_collects(tree, arch)

    def test_both_architectures_in_one_directory_are_kept_apart(self) -> None:
        # `just build-electron-linux` builds both into the same directory; the
        # untagged x64 AppImage must never pull in the arm64 one, nor the reverse.
        for arch in ("x64", "arm64"):
            with self.subTest(arch=arch):
                tree = Tree(self.work / arch, ["x64", "arm64"])
                self.assert_collects(tree, arch)

    def test_a_missing_package_fails_and_collects_nothing(self) -> None:
        for arch in ("x64", "arm64"):
            for missing in PACKAGES[arch]:
                with self.subTest(arch=arch, missing=missing):
                    tree = Tree(self.work / arch / missing.replace(" ", "_"), [arch], omit=(missing,))
                    result = tree.collect(arch)
                    self.assertNotEqual(result.returncode, 0, result.stdout)
                    self.assertEqual(tree.dist(), [], "a failed collection must leave dist/ without packages")

    def test_a_missing_version_directory_fails(self) -> None:
        tree = Tree(self.work, ["x64"])
        (tree.root / "electron-app/release" / VERSION).rename(tree.root / "electron-app/release/0.0.1")
        result = tree.collect("x64")
        self.assertNotEqual(result.returncode, 0, result.stdout)

    def test_an_unknown_architecture_is_refused(self) -> None:
        tree = Tree(self.work, ["x64"])
        self.assertEqual(tree.collect("x86_64").returncode, 2)

    def test_the_verify_job_requires_the_appimage(self) -> None:
        script = require_step_script()

        def run(files: list[str]) -> subprocess.CompletedProcess[str]:
            case = Path(tempfile.mkdtemp(dir=self.work))
            (case / "dist").mkdir()
            for name in files:
                (case / "dist" / name).touch()
            # GitHub runs a `run:` script on Linux as `bash -e {0}`.
            return subprocess.run(["bash", "-e", "-c", script], cwd=case, text=True, capture_output=True,
                                  check=False, env={**os.environ})

        passed = run(PACKAGES["x64"])
        self.assertEqual(passed.returncode, 0, passed.stdout + passed.stderr)
        for missing in PACKAGES["x64"]:
            with self.subTest(missing=missing):
                failed = run([name for name in PACKAGES["x64"] if name != missing])
                self.assertNotEqual(failed.returncode, 0, failed.stdout)
        failed = run(PACKAGES["x64"] + ["Agent Harbor-0.0.1.AppImage"])
        self.assertNotEqual(failed.returncode, 0, "two x64 AppImages must fail: " + failed.stdout)


if __name__ == "__main__":
    sys.exit(0 if unittest.main(exit=False, verbosity=2).result.wasSuccessful() else 1)
