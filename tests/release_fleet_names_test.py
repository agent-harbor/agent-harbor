#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""No shipped `ah` names a machine of Agent Harbor's internal fleet.

issues/2026-12-13-the-dev-channel-ah-embeds-internal-fleet-host-names-and-milestone-measurement-notes.org:
a dev-channel `ah` built from `agents` carried fleet host names and milestone
measurement notes in string literals, in the embedded ah-lib tree and in the
embedded web UI bundle. scripts/check-release-fleet-names.py refuses such an
artifact; scripts/release-fleet-names.txt is the one list of names.

Checked here:

1. The checker refuses bytes holding a listed name, in a file or anywhere
   under a directory, and reports where; it passes clean bytes; it fails
   when the positive control is absent, so a missing or compressed artifact
   cannot pass; it refuses an empty name list.
2. The ah-lib tree, which `ah` embeds verbatim (crates/ah-lib-loader), is
   clean. It is scanned from source: the embed copies it byte for byte.
3. Each release.yml job that packages a Linux portable tarball runs the
   checker on every `ah` the tarball ships, after building it and before
   uploading anything.
4. Optionally, with AH_FLEET_NAMES_BINARY=/path/to/ah, a built `ah` is clean:
   the whole binary, string literals and embedded web UI included.

No mocks: every check runs the real script on real bytes.
"""

from __future__ import annotations

import os
import re
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
CHECK = ROOT / "scripts" / "check-release-fleet-names.py"
NAMES = ROOT / "scripts" / "release-fleet-names.txt"
WORKFLOW = ROOT / ".github" / "workflows" / "release.yml"
TARBALL_SCRIPT = ROOT / "scripts" / "package-portable-linux-tarballs.sh"
CHECK_STEP = re.compile(r"^\s*run: just check-release-fleet-names (?P<args>.+?)\s*$", re.M)


def run_check(*args: str) -> subprocess.CompletedProcess[str]:
    return subprocess.run([sys.executable, "-I", str(CHECK), *args], capture_output=True, text=True, timeout=600)


def job_steps(job: str) -> list[str]:
    """A release.yml job's steps' texts, in order."""
    text = WORKFLOW.read_text()
    match = re.search(rf"^  {re.escape(job)}:\n(?P<body>.*?)(?=^  [a-z0-9-]+:\n|\Z)", text, re.M | re.S)
    assert match, f"release.yml has no {job} job"
    steps = match.group("body").partition("\n    steps:\n")[2]
    return re.split(r"^      - ", steps, flags=re.M)[1:]


def tarball_job_names() -> set[str]:
    """The release.yml jobs that package Linux portable tarballs."""
    text = WORKFLOW.read_text()
    jobs = re.split(r"^  ([a-z0-9-]+):\n", text.partition("\njobs:\n")[2], flags=re.M)[1:]
    return {name for name, body in zip(jobs[::2], jobs[1::2]) if "just package-portable-linux-tarballs" in body}


def shipped_ah_binaries() -> list[str]:
    """Every `ah` the tarball script copies into a tarball: `result-…/bin/ah`."""
    return sorted(set(re.findall(r"^\s*cp -L (result-[a-z0-9-]+/bin/ah) ", TARBALL_SCRIPT.read_text(), re.M)))


class CheckerTest(unittest.TestCase):
    """Point 1: the checker on synthetic bytes shaped like a binary."""

    def setUp(self) -> None:
        self.tmp = Path(tempfile.mkdtemp(prefix="fleet-names-"))

    def write(self, name: str, data: bytes) -> Path:
        path = self.tmp / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(data)
        return path

    def test_a_listed_name_in_a_binary_is_refused_and_located(self) -> None:
        binary = self.write("ah", b"\x7fELF\x00agent-harbor\x00read on NixOS-CI-Bare-003\x00\xff")
        result = run_check(str(binary))
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("NixOS-CI-Bare-003", result.stderr)
        self.assertIn(f"{binary} @ ", result.stderr)

    def test_every_listed_name_is_refused(self) -> None:
        for sample in ("nixos-ci-bare-004", "gpu-server-002", "xps-nixos", "home-pc", "macbook-2012", "eli-pc"):
            with self.subTest(sample=sample):
                result = run_check(str(self.write(f"{sample}.bin", b"agent-harbor " + sample.encode())))
                self.assertEqual(result.returncode, 1, result.stderr)

    def test_a_name_under_a_directory_is_refused(self) -> None:
        self.write("bundle/index.js", b'const x="agent-harbor";')
        self.write("bundle/assets/call.js", b'label:"MiniCPM-o speech-to-speech (gpu-server-002)"')
        result = run_check(str(self.tmp / "bundle"))
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertIn("call.js", result.stderr)

    def test_clean_bytes_with_the_control_pass(self) -> None:
        result = run_check(str(self.write("ah", b"\x00agent-harbor\x00hub.home.arpa\x00host:laptop\x00")))
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("control 'agent-harbor' seen 1 time(s)", result.stdout)

    def test_a_missing_control_fails_even_without_names(self) -> None:
        result = run_check(str(self.write("ah", b"\x1f\x8b compressed bytes, no readable text")))
        self.assertEqual(result.returncode, 1, result.stdout)
        self.assertIn("control string 'agent-harbor' occurs nowhere", result.stderr)

    def test_an_empty_name_list_is_refused(self) -> None:
        names = self.write("names.txt", b"# only comments\n\n")
        result = run_check("--names", str(names), str(self.write("ah", b"agent-harbor")))
        self.assertEqual(result.returncode, 2, result.stderr)

    def test_a_missing_path_is_refused(self) -> None:
        self.assertEqual(run_check(str(self.tmp / "absent")).returncode, 2)


class ShippedTreeTest(unittest.TestCase):
    """Point 2: what `ah` embeds verbatim from the source tree."""

    def test_the_embedded_ah_lib_tree_names_no_fleet_host(self) -> None:
        result = run_check(str(ROOT / "ah-lib"))
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    @unittest.skipUnless(os.environ.get("AH_FLEET_NAMES_BINARY"), "set AH_FLEET_NAMES_BINARY to a built ah")
    def test_a_built_ah_names_no_fleet_host(self) -> None:
        """Point 4: the whole binary, as the release job scans it."""
        result = run_check(os.environ["AH_FLEET_NAMES_BINARY"])
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)


class ReleaseWorkflowTest(unittest.TestCase):
    """Point 3: release.yml refuses a tarball whose `ah` names a fleet host."""

    def test_the_tarball_jobs_are_known(self) -> None:
        self.assertEqual(tarball_job_names(), {"build-linux", "build-portable-linux-aarch64"})
        self.assertIn("result-ah-portable/bin/ah", shipped_ah_binaries())

    def test_each_tarball_job_checks_every_ah_it_ships_before_upload(self) -> None:
        for job in sorted(tarball_job_names()):
            with self.subTest(job=job):
                steps = job_steps(job)
                checks = [(index, match.group("args").split()) for index, step in enumerate(steps)
                          for match in CHECK_STEP.finditer(step)]
                self.assertEqual(len(checks), 1, f"{job}: no single `just check-release-fleet-names` step")
                (index, scanned), = checks
                # The portable ah ships from every tarball job; the musl ah
                # only from the job that builds it (`just build-musl-ah`).
                required = {"result-ah-portable/bin/ah"}
                if any(re.search(r"\bjust build-musl-ah\b", step) for step in steps):
                    required.add("result-ah-musl/bin/ah")
                self.assertLessEqual(required, set(shipped_ah_binaries()))
                for binary in sorted(required):
                    self.assertIn(binary, scanned, f"{job}: {binary} ships unchecked")
                musl_builds = [i for i, step in enumerate(steps) if re.search(r"\bjust build-musl-ah\b", step)]
                self.assertTrue(all(i < index for i in musl_builds), f"{job}: the check runs before the musl ah is built")
                uploads = [i for i, step in enumerate(steps) if "actions/upload-artifact" in step]
                self.assertTrue(uploads and index < min(uploads), f"{job}: the check runs after an upload")
                portable_builds = [i for i, step in enumerate(steps)
                                   if re.search(r"Build portable ah CLI binary", step)]
                self.assertTrue(portable_builds and portable_builds[0] < index, f"{job}: the check runs before ah is built")


if __name__ == "__main__":
    unittest.main()
