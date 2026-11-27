#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""The release jobs read the version and revision stamp back from the packaged app.

specs/Packaging.md § "Version and revision stamp", "Checked": the version
must equal the tag (in a dry run, the version the job built at), and the
revision must be the job's commit; a mismatch or `unknown` fails the job
(BPP-M2w (b) and (c2); issue 2026-11-05, "macOS and Windows releases report
app version 0.0.0-dev").

`scripts/check-electron-app-stamp.py` is run against the layouts the release
jobs produce: electron-builder's `linux-unpacked/` and `win-unpacked/` trees
(`resources/app.asar`), a macOS `.app` (`Contents/Resources/app.asar`) and the
Nix-built `.app` (`Contents/Resources/app/`, no archive). The archives are
real: they are written by `@electron/asar`, the library electron-builder
packs with, so the checker's reader is tested against the real format. With
the JS dependencies missing, the archive cases are skipped unless
AH_REQUIRE_ASAR=1, and the directory cases still run. Nothing is mocked.

`workflow_checks_every_release_target` pins that release.yml runs the check
after each Electron build.
"""

from __future__ import annotations

import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
CHECK = ROOT / "scripts/check-electron-app-stamp.py"
WORKFLOW = ROOT / ".github/workflows/release.yml"
ASAR = ROOT / "node_modules/@electron/asar"
REVISION = "0123456789abcdef0123456789abcdef01234567"


def check(app: Path, *args: str) -> subprocess.CompletedProcess[str]:
    return subprocess.run([sys.executable, "-I", str(CHECK), "--app", str(app), *args],
                          capture_output=True, text=True, timeout=60)


class StampCheckTest(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = Path(tempfile.mkdtemp(prefix="ah-stamp-check-"))
        self.addCleanup(shutil.rmtree, self.tmp, True)

    def app_dir(self, metadata: dict, name: str = "app") -> Path:
        directory = self.tmp / name
        (directory / "dist-electron").mkdir(parents=True)
        (directory / "dist-electron/index.js").write_text("// main\n")
        (directory / "package.json").write_text(json.dumps({"name": "agent-harbor-gui", **metadata}))
        return directory

    def asar(self, metadata: dict, destination: Path) -> None:
        if not (ASAR / "package.json").is_file():
            if os.environ.get("AH_REQUIRE_ASAR") == "1":
                self.fail(f"@electron/asar is not installed at {ASAR}")
            self.skipTest("@electron/asar is not installed (yarn install)")
        source = self.app_dir(metadata, f"asar-src-{len(list(self.tmp.glob('asar-src-*')))}")
        destination.parent.mkdir(parents=True, exist_ok=True)
        script = "require(process.argv[1]).createPackage(process.argv[2], process.argv[3])"
        subprocess.run(["node", "-e", script, str(ASAR), str(source), str(destination)], check=True, timeout=60)

    def good(self, version: str = "0.7.0") -> dict:
        return {"version": version, "agentHarbor": {"revision": REVISION[:12]}}

    def test_each_release_layout_passes_when_the_stamp_matches(self) -> None:
        layouts = {
            "linux-unpacked": "linux-unpacked/resources/app.asar",
            "win-arm64-unpacked": "win-arm64-unpacked/resources/app.asar",
            "macOS app": "mac-arm64/Agent Harbor.app/Contents/Resources/app.asar",
        }
        for name, relative in layouts.items():
            with self.subTest(layout=name):
                archive = self.tmp / name / relative
                self.asar(self.good(), archive)
                root = self.tmp / name / relative.split("/resources/")[0].split("/Contents/")[0]
                result = check(root, "--ref", "refs/tags/v0.7.0", "--revision", REVISION)
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                self.assertIn("0.7.0 (0123456789ab)", result.stdout)

    def test_the_nix_built_app_is_read_from_its_app_directory(self) -> None:
        bundle = self.tmp / "Agent Harbor.app"
        shutil.copytree(self.app_dir(self.good()), bundle / "Contents/Resources/app")
        result = check(bundle, "--ref", "refs/tags/v0.7.0", "--revision", REVISION[:12])
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_a_wrong_or_missing_stamp_fails(self) -> None:
        cases = {
            "another version": ({"version": "0.6.17", "agentHarbor": {"revision": REVISION[:12]}}, "version"),
            "the dev placeholder on a tag": ({"version": "0.0.0-dev", "agentHarbor": {"revision": REVISION[:12]}},
                                             "version"),
            "another revision": ({"version": "0.7.0", "agentHarbor": {"revision": "fedcba987654"}}, "revision"),
            "no revision": ({"version": "0.7.0"}, "revision"),
            "unknown": ({"version": "0.7.0", "agentHarbor": {"revision": "unknown"}}, "revision"),
        }
        for name, (metadata, word) in cases.items():
            with self.subTest(case=name):
                result = check(self.app_dir(metadata, name.replace(" ", "-")), "--ref", "refs/tags/v0.7.0",
                               "--revision", REVISION)
                self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
                self.assertIn(word, result.stderr)

    def test_a_dry_run_expects_the_version_the_job_built_at(self) -> None:
        app = self.app_dir(self.good("0.0.0-dev"))
        ok = check(app, "--ref", "refs/heads/agents", "--dry-run-version", "0.0.0-dev", "--revision", REVISION)
        self.assertEqual(ok.returncode, 0, ok.stdout + ok.stderr)
        wrong = check(app, "--ref", "refs/heads/agents", "--dry-run-version", "0.6.17", "--revision", REVISION)
        self.assertEqual(wrong.returncode, 1, wrong.stdout + wrong.stderr)
        # A branch run with no dry-run version has nothing to compare with.
        missing = check(app, "--ref", "refs/heads/agents", "--revision", REVISION)
        self.assertEqual(missing.returncode, 2, missing.stdout + missing.stderr)

    def test_a_path_that_is_no_app_fails(self) -> None:
        result = check(self.tmp / "nothing-here", "--ref", "refs/tags/v0.7.0", "--revision", REVISION)
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("no packaged app", result.stderr)

    def test_workflow_checks_every_release_target(self) -> None:
        workflow = WORKFLOW.read_text()
        jobs = {"build-electron-linux-x64": "just build-electron-linux-x64",
                "build-electron-linux-arm64": "just build-electron-linux-arm64",
                "build-macos": "just build-macos-electron-app",
                "build-windows-x64": "just build-electron-windows-x64",
                "build-windows-arm64": "just build-electron-windows-arm64"}
        for job, build in jobs.items():
            with self.subTest(job=job):
                match = re.search(rf"^  {re.escape(job)}:\n(.*?)(?=^  [a-z0-9-]+:\n|\Z)", workflow,
                                  re.MULTILINE | re.DOTALL)
                self.assertIsNotNone(match, job)
                body = match.group(1)
                built = body.find(build)
                checked = body.find("scripts/check-electron-app-stamp.py")
                self.assertGreaterEqual(built, 0, f"{job} does not run {build}")
                self.assertGreater(checked, built, f"{job} does not check the stamp after its build")
                step = body[checked:checked + 600]
                self.assertIn('--revision "${GITHUB_SHA}"', step)
                self.assertIn('--ref "${GITHUB_REF}"', step)


if __name__ == "__main__":
    unittest.main()
