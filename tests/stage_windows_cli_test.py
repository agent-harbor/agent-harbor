#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Exercise the real Windows staging script and its release recipe wiring.

The payload bytes are fixtures because compilation/execution of Windows PE files
is outside this host's scope. No filesystem, copy operation, subprocess or
environment lookup is mocked: the production script copies actual files in
scratch directories. `just --dry-run` verifies that both release build paths call
that script after Cargo and the pinned oq build and before electron-builder,
without compiling Windows, and electron-builder.yml is read as text to check
that every staged file is packaged beside ah.exe for both architectures.
Every test retains its complete subprocess output in a unique log.
"""

from __future__ import annotations

import os
from pathlib import Path
import shlex
import subprocess
import sys
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[1]
SCRIPT = ROOT / "scripts/stage-windows-cli-binaries.py"
# Deliberately independent of the implementation's artifact list: omitting the
# Background Process (or DLL) there must fail this test rather than change it.
PAYLOAD = (
    "ah.exe",
    "ah-background.exe",
    "agentharborfs-winfsp-host.exe",
    "llm-api-proxy.exe",
    "ah_sandbox_interpose_shim.dll",
    # The bundled oq beside ah.exe (operator decision 2026-11-15).
    "oq.exe",
    # The built-in SaaS connector server beside ah.exe (decision S).
    "ah-mcp-connector.exe",
    # The updater's helper (BPP-M2u row (f)).
    "ah-update-helper.exe",
)
# Staged for the build but not installed: the MSI's package guard, which the
# MSI carries in its Binary table (BPP-M2u row (e)).
BUILD_ONLY = ("ah_msi_guard.dll",)
STAGED = PAYLOAD + BUILD_ONLY
OQ_BUILD_SCRIPT = ROOT / "scripts/build-oq-from-cargo-lock.py"
BUILDER_CONFIG = ROOT / "electron-app/electron-builder.yml"
TARGETS = {"x64": "x86_64-pc-windows-msvc", "arm64": "aarch64-pc-windows-msvc"}
LOG_DIR = Path(os.environ.get("AH_TEST_LOG_DIR", ROOT / ".result/test-logs"))


class WindowsCliStaging(unittest.TestCase):
    def setUp(self) -> None:
        self.scratch = tempfile.TemporaryDirectory(prefix="windows staging ")
        self.addCleanup(self.scratch.cleanup)
        self.work = Path(self.scratch.name)
        self.repo = self.work / "repo with spaces"
        self.repo.mkdir()
        self.env = os.environ.copy()
        self.env.pop("CARGO_TARGET_DIR", None)
        self.log = tempfile.NamedTemporaryFile(
            mode="w", prefix=f"{self._testMethodName}.", suffix=".log", dir=LOG_DIR, delete=False
        )
        self.addCleanup(self.log.close)
        self.log.write(f"scratch repository: {self.repo}\n")

    def run_command(self, command: list[str], cwd: Path | None = None) -> subprocess.CompletedProcess[str]:
        self.log.write(f"command: {shlex.join(command)}\n")
        result = subprocess.run(
            command, cwd=cwd or self.repo, env=self.env, text=True, capture_output=True
        )
        self.log.write(f"exit: {result.returncode}\n{result.stdout}{result.stderr}\n")
        self.log.flush()
        return result

    def stage(self, target: str) -> subprocess.CompletedProcess[str]:
        return self.run_command(
            [sys.executable, str(SCRIPT), "--repo-root", str(self.repo), "--target", target]
        )

    def populate(self, root: Path, target: str, label: str = "fresh") -> Path:
        directory = root / target / "release"
        directory.mkdir(parents=True, exist_ok=True)
        for name in STAGED:
            (directory / name).write_bytes(f"{label}:{target}:{name}\n".encode())
        return directory

    def assert_payload(self, target: str, label: str = "fresh") -> None:
        for name in STAGED:
            self.assertEqual(
                (self.repo / "target" / target / "release" / name).read_bytes(),
                f"{label}:{target}:{name}\n".encode(),
            )

    def test_relocated_target_copies_both_architectures_and_replaces_stale_outputs(self) -> None:
        source_root = self.work / "cargo outputs with spaces"
        self.env["CARGO_TARGET_DIR"] = str(source_root)
        for target in TARGETS.values():
            with self.subTest(target=target):
                source = self.populate(source_root, target)
                self.populate(self.repo / "target", target, "stale")
                result = self.stage(target)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assert_payload(target)
                self.assertEqual(len(list(source.iterdir())), len(STAGED))

    def test_default_target_is_a_same_file_noop(self) -> None:
        for target in TARGETS.values():
            with self.subTest(target=target):
                source = self.populate(self.repo / "target", target)
                before = {p.name: p.stat().st_mtime_ns for p in source.iterdir()}
                result = self.stage(target)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assert_payload(target)
                self.assertEqual(before, {p.name: p.stat().st_mtime_ns for p in source.iterdir()})

    def test_relative_target_is_resolved_from_cargo_working_directory(self) -> None:
        self.env["CARGO_TARGET_DIR"] = "relative cargo outputs"
        for target in TARGETS.values():
            self.populate(self.repo / self.env["CARGO_TARGET_DIR"], target)
            result = self.stage(target)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assert_payload(target)

    def test_missing_fresh_output_rejects_stale_destination_before_copying(self) -> None:
        source_root = self.work / "cargo outputs"
        self.env["CARGO_TARGET_DIR"] = str(source_root)
        for target in TARGETS.values():
            for missing in STAGED:
                with self.subTest(target=target, missing=missing):
                    source = self.populate(source_root, target)
                    self.populate(self.repo / "target", target, "stale")
                    (source / missing).unlink()
                    result = self.stage(target)
                    self.assertNotEqual(result.returncode, 0)
                    self.assertIn(str(source / missing), result.stderr)
                    self.assert_payload(target, "stale")

    def test_invalid_target_is_rejected(self) -> None:
        result = self.stage("x86_64-unknown-linux-gnu")
        self.assertNotEqual(result.returncode, 0)
        self.assertFalse((self.repo / "target").exists())

    def test_both_electron_release_recipes_stage_after_cargo(self) -> None:
        for architecture, target in TARGETS.items():
            with self.subTest(architecture=architecture):
                result = self.run_command(
                    ["just", "--justfile", str(ROOT / "Justfile"), "--working-directory", str(ROOT),
                     "--dry-run", f"build-electron-windows-{architecture}"],
                    # The Justfile evaluates the flake of its working directory
                    # while loading, so it runs from the checkout, not the
                    # scratch repository (which has no flake.nix).
                    cwd=ROOT,
                )
                self.assertEqual(result.returncode, 0, result.stderr)
                lines = result.stderr.splitlines()
                cargo = next(i for i, line in enumerate(lines) if "cargo build --release" in line)
                oq = next(i for i, line in enumerate(lines) if str(OQ_BUILD_SCRIPT) in line)
                stage = next(i for i, line in enumerate(lines) if str(SCRIPT) in line)
                package = next(i for i, line in enumerate(lines) if "yarn electron-builder" in line)
                self.assertIn("--package ah-background", lines[cargo])
                # The connector server is built by the same cargo invocation,
                # so the staging step below finds a fresh one (decision S).
                self.assertIn("--package ah-mcp-connector", lines[cargo])
                self.assertIn("--package ah-windows-updater", lines[cargo])
                self.assertIn("--package ah-msi-guard", lines[cargo])
                self.assertEqual(
                    shlex.split(lines[oq]), ["python3", str(OQ_BUILD_SCRIPT), "--target", target]
                )
                self.assertEqual(shlex.split(lines[stage]), ["python3", str(SCRIPT), "--target", target])
                self.assertLess(cargo, stage)
                self.assertLess(oq, stage)
                self.assertLess(stage, package)

    def test_the_installer_packages_every_staged_file_beside_ah_exe(self) -> None:
        """Each staged file reaches `cli/` in the installer, for both architectures.

        Removing the `oq.exe` (or any other) extraResources entry fails here: the
        staging would still succeed and the installer would silently lack it.
        """
        lines = [line.strip() for line in BUILDER_CONFIG.read_text(encoding="utf-8").splitlines()]
        # The top-level `win:` mapping ends where the `msi:` one begins.
        section = lines[lines.index("win:"):lines.index("msi:")]
        for target in TARGETS.values():
            for name in PAYLOAD:
                with self.subTest(target=target, name=name):
                    source = f"- from: ../target/{target}/release/{name}"
                    self.assertIn(source, section)
                    self.assertEqual(section[section.index(source) + 1], f"to: cli/{name}")


if __name__ == "__main__":
    LOG_DIR.mkdir(parents=True, exist_ok=True)
    with tempfile.NamedTemporaryFile(
        mode="w", prefix="stage-windows-cli.", suffix=".log", dir=LOG_DIR, delete=False
    ) as log:
        suite = unittest.defaultTestLoader.loadTestsFromTestCase(WindowsCliStaging)
        result = unittest.TextTestRunner(stream=log, verbosity=2).run(suite)
        log.flush()
        if result.wasSuccessful():
            print(f"Windows CLI staging: {result.testsRun} tests passed; log: {log.name}")
        else:
            print(f"Windows CLI staging FAILED; log: {log.name} ({Path(log.name).stat().st_size} bytes)",
                  file=sys.stderr)
            for failed_test, _ in result.failures + result.errors:
                case = getattr(failed_test, "test_case", failed_test)
                case_log = Path(case.log.name)
                print(f"  {case_log} ({case_log.stat().st_size} bytes)", file=sys.stderr)
        sys.exit(0 if result.wasSuccessful() else 1)
