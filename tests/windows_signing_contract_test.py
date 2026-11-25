#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Windows binaries are signed inside electron-builder, before they are packed.

Until 2026-11-25 the release built the Windows installers unsigned and then
ran `scripts/sign-windows-local.sh --skip-build`, which signed the outer
installers and the already-packed `win-unpacked/` tree. Every binary a user
installed was unsigned, and `latest.yml` and the `.blockmap` hashed an
installer that was never published
(issues/2026-11-25-the-windows-release-signs-its-installers-after-electron-builder-packs-them-so-every-binary-inside-is-unsigned.org).
Decision MSI4 (a) of bpp-msi-only-question.md (Zahary Karadjov, 2026-11-25)
moves signing inside electron-builder, for whichever Windows formats are
built (today NSIS and MSI; the format choice MSI1 is still open), and adds a
check that the update metadata covers the signed bytes
(specs/Packaging.md § "Code Signing").

This pins that contract on the real files:
- electron-builder.yml wires `build-resources/customSign.cjs` as
  `win.signtoolOptions.sign`, signs with SHA-256 only, names the publisher
  and signs DLLs and native modules as well as executables;
- no recipe, script or workflow signs after electron-builder: release.yml
  has no post-build signing step, and sign-windows-local.sh only builds
  (signing inside) and verifies;
- both Windows release jobs give the build step the signing secrets and the
  signing gate's `required`, check the update metadata after the build, and
  verify the binaries inside the installers, not only the installers;
- the MSI stays a signed target (MSI1 (b), MSI only, decided by Zahary
  Karadjov on 2026-11-25 after this work started; NSIS is removed by a
  separate change), and no `latest.yml` or `.blockmap` is collected for
  publication.

Nothing is mocked: the cases read the committed files and run
sign-windows-local.sh's argument handling, which refuses before any signing
on a non-Windows host. Signing itself needs a Windows runner (the release
job's "Verify the installers and the binaries inside them are signed").
"""

from __future__ import annotations

from pathlib import Path
import re
import subprocess
import unittest

import yaml


ROOT = Path(__file__).resolve().parents[1]
BUILDER = ROOT / "electron-app/electron-builder.yml"
RELEASE = ROOT / ".github/workflows/release.yml"
JUSTFILE = ROOT / "Justfile"
SIGN_SCRIPT = ROOT / "scripts/sign-windows-local.sh"
COLLECT = ROOT / "scripts/collect-windows-artifacts.ps1"
HOOK = "./build-resources/customSign.cjs"
PUBLISHER = "Schelling Point Labs Inc"
WINDOWS_JOBS = {"build-windows-x64": "x64", "build-windows-arm64": "arm64"}
SIGNING_SECRETS = (
    "AZURE_CODE_SIGNING_NAME",
    "AZURE_CERT_PROFILE_NAME",
    "AZURE_TENANT_ID",
    "AZURE_CLIENT_ID",
    "AZURE_CLIENT_SECRET",
)


def load_yaml(path: Path) -> dict:
    # PyYAML reads the workflow key `on:` as True; nothing here needs it.
    return yaml.safe_load(path.read_text())


class ElectronBuilderSignsInside(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls.win = load_yaml(BUILDER)["win"]

    def test_the_hook_is_wired(self) -> None:
        options = self.win.get("signtoolOptions") or {}
        self.assertEqual(options.get("sign"), HOOK)
        self.assertTrue((BUILDER.parent / HOOK).is_file())

    def test_only_sha256_is_signed(self) -> None:
        # electron-builder calls the hook once per digest; its default
        # ["sha1", "sha256"] would sign every .exe twice and the MSI with SHA-1.
        self.assertEqual(self.win["signtoolOptions"].get("signingHashAlgorithms"), ["sha256"])

    def test_the_publisher_is_named(self) -> None:
        # With no certificate file to read it from (the hook signs through
        # Azure), electron-updater would otherwise check no publisher at all.
        self.assertEqual(self.win["signtoolOptions"].get("publisherName"), PUBLISHER)
        self.assertIn(PUBLISHER, load_yaml(BUILDER)["copyright"])

    def test_dlls_and_native_modules_are_signed_too(self) -> None:
        # By default electron-builder signs only .exe files.
        exts = self.win.get("signExts") or []
        for ext in (".dll", ".node"):
            self.assertIn(ext, exts)
        self.assertFalse(any(e.startswith("!") for e in exts), exts)

    def test_signing_is_not_disabled_or_routed_elsewhere(self) -> None:
        self.assertNotEqual(self.win.get("signAndEditExecutable"), False)
        self.assertNotEqual(self.win.get("signExecutable"), False)
        # azureSignOptions would make electron-builder ignore signtoolOptions.
        self.assertNotIn("azureSignOptions", self.win)

    def test_the_msi_is_built_and_so_signed(self) -> None:
        # MSI1 (b), MSI only: the MSI must stay a target this hook signs
        # (MsiTarget signs its artifact through the same hook). NSIS may be
        # present until the MSI-only change removes it; nothing here needs it.
        targets = [t["target"] if isinstance(t, dict) else t for t in self.win["target"]]
        self.assertIn("msi", targets)
        self.assertTrue(set(targets) <= {"msi", "nsis"}, targets)

    def test_no_recipe_overrides_the_signing_configuration(self) -> None:
        # One source of truth: the yml. A CLI override in one recipe would
        # sign that recipe's build differently from the others.
        text = JUSTFILE.read_text()
        recipes = re.findall(r"^build-electron-windows[\w-]*:.*?(?=^\S)", text, re.M | re.S)
        self.assertGreaterEqual(len(recipes), 2, "expected the Windows electron-builder recipes")
        for recipe in recipes:
            self.assertIn("electron-builder --publish never --win", recipe)
            self.assertNotIn("signtoolOptions", recipe)


class ReleaseWorkflow(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls.jobs = load_yaml(RELEASE)["jobs"]

    def steps(self, job: str) -> list[dict]:
        return self.jobs[job]["steps"]

    def index(self, job: str, predicate) -> int:
        hits = [i for i, s in enumerate(self.steps(job)) if predicate(s)]
        self.assertEqual(len(hits), 1, f"{job}: expected exactly one matching step, found {len(hits)}")
        return hits[0]

    def test_no_step_signs_after_the_build(self) -> None:
        for job, spec in self.jobs.items():
            for step in spec.get("steps", []):
                run = step.get("run", "")
                self.assertNotIn("sign-windows-local.sh", run, f"{job}: {step.get('name')}")
                self.assertNotIn("signtool", run, f"{job}: {step.get('name')}")
        for job in WINDOWS_JOBS:
            names = [s.get("name", "") for s in self.steps(job)]
            self.assertFalse([n for n in names if re.match(r"Sign\b", n)], names)

    def test_the_build_step_signs_with_the_gate_s_secrets(self) -> None:
        for job, arch in WINDOWS_JOBS.items():
            with self.subTest(job=job):
                i = self.index(job, lambda s: f"just build-electron-windows-{arch}" in s.get("run", ""))
                env = self.steps(job)[i].get("env") or {}
                for name in SIGNING_SECRETS:
                    self.assertEqual(env.get(name), "${{ secrets.%s }}" % name)
                # The endpoint is job-level env, which the hook selects Azure by.
                self.assertEqual(
                    self.jobs[job]["env"]["AZURE_CODE_SIGNING_ENDPOINT"],
                    "${{ secrets.AZURE_CODE_SIGNING_ENDPOINT }}",
                )
                self.assertEqual(
                    env.get("AH_WINDOWS_SIGNING_REQUIRED"),
                    "${{ steps.signing-gate.outputs.required }}",
                )
                gate = self.index(job, lambda s: s.get("id") == "signing-gate")
                self.assertLess(gate, i)

    def test_the_update_metadata_is_checked_after_the_build(self) -> None:
        for job, arch in WINDOWS_JOBS.items():
            with self.subTest(job=job):
                build = self.index(job, lambda s: f"just build-electron-windows-{arch}" in s.get("run", ""))
                check = self.index(job, lambda s: "check-windows-update-metadata.py" in s.get("run", ""))
                upload = self.index(job, lambda s: str(s.get("uses", "")).startswith("actions/upload-artifact"))
                self.assertLess(build, check)
                self.assertLess(check, upload)
                # Every build, signed or not: it compares hashes with bytes.
                self.assertNotIn("if", self.steps(job)[check])

    def test_the_binaries_inside_the_installers_are_verified(self) -> None:
        for job in WINDOWS_JOBS:
            with self.subTest(job=job):
                verify = self.index(job, lambda s: s.get("id") == "verify-signatures")
                step = self.steps(job)[verify]
                self.assertIn("verify-windows-installer-signatures.ps1", step["run"])
                self.assertRegex(step["run"], r"-Contents\b")
                # Whenever the build signed, not only on release tags.
                self.assertEqual(step["if"], "${{ steps.signing-gate.outputs.sign == 'true' }}")
                collect = self.index(job, lambda s: "collect-windows-artifacts.ps1" in s.get("run", ""))
                upload = self.index(job, lambda s: str(s.get("uses", "")).startswith("actions/upload-artifact"))
                self.assertLess(collect, verify)
                self.assertLess(verify, upload)
                self.assertEqual(
                    self.jobs[job]["outputs"]["signed"], "${{ steps.verify-signatures.outputs.signed }}"
                )

    def test_no_update_metadata_is_published_yet(self) -> None:
        # MSI only (MSI1 (b)): electron-updater's latest.yml is not published.
        text = COLLECT.read_text()
        self.assertNotIn("latest", text)
        self.assertNotIn("blockmap", text)


class SignWindowsLocal(unittest.TestCase):
    def run_script(self, *args: str) -> subprocess.CompletedProcess[str]:
        return subprocess.run(["bash", str(SIGN_SCRIPT), *args], capture_output=True, text=True, check=False)

    def test_sign_file_needs_a_path(self) -> None:
        result = self.run_script("--sign-file")
        self.assertEqual(result.returncode, 1)
        self.assertIn("--sign-file needs a path", result.stderr)

    def test_sign_file_refuses_off_windows(self) -> None:
        result = self.run_script("--sign-file", "C:\\x\\Agent Harbor.exe")
        self.assertEqual(result.returncode, 1)
        self.assertIn("must be run on Windows", result.stderr)

    def test_the_pipeline_has_no_post_build_signing_pass(self) -> None:
        text = SIGN_SCRIPT.read_text()
        self.assertNotRegex(text, r"(?m)^step_sign\(\)")
        self.assertNotIn("win-unpacked/resources/cli", text)
        main = text[text.index("\nmain() {") :]
        self.assertNotIn("step_sign", main)
        self.assertIn("step_verify", main)

    def test_help_describes_signing_inside_the_build(self) -> None:
        result = self.run_script("--help")
        self.assertEqual(result.returncode, 0)
        self.assertIn("--sign-file", result.stdout)
        self.assertIn("customSign.cjs", result.stdout)


if __name__ == "__main__":
    unittest.main()
