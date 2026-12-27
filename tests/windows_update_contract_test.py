#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""windows_update_contracts: the Windows updater's build and release wiring.

BPP-M2u rows (e), (f) and (h); specs/Packaging.md, "Windows Updates", "Code
Signing" (the publication rule) and the channel 3 row of Public Release
Channels. UPD1 to UPD3, Approved by Zahary Karadjov, 2026-11-25.

- The feed: only AH_RELEASE_TAG_RUN=true selects
  https://downloads.agent-harbor.com/windows; every other build gets the
  staging feed of its run, and a local build `_staging/local/windows`
  (scripts/windows-update-feed.sh, run for real). Both Windows release jobs
  and CI's Windows build compute it with that script, from the same
  AH_RELEASE_TAG_RUN expression as the signing gate, before building, and
  check the built helper reports it (`check --print-feed`). Nothing else
  sets AH_WINDOWS_UPDATE_FEED, and no workflow or recipe enables the helper's
  `e2e-test-identity` feature.
- The package guard (UPD2 (b)): the real WiX hook, run on a project.wxs,
  sets MSIRESTARTMANAGERCONTROL=Disable, MajorUpgrade
  Schedule="afterInstallInitialize", ARPINSTALLLOCATION, and the guard: the
  DLL from AH_MSI_GUARD_DLL in the Binary table, AhGuardPrepare immediate
  before InstallInitialize, AhRefuseWhileRunning deferred, Impersonate="no",
  Return="check", right after RemoveExistingProducts, unconditioned (it decides
  refuse or warn itself: crates/ah-windows-updater's guard tests). A missing
  DLL fails the build.
- The pinned UpgradeCode is electron-builder's for appId; the helper's
  production O= and identity EKU are install.ps1's.
- No NSIS target or recipe remains; the helper is packaged in resources\\cli\\
  for both architectures, built and staged by the Windows recipes, and the
  guard DLL is built for the MSI.
- The publication: a release dry run that asks for it (stage_windows_feed) uploads to _staging/<run id>/windows/
  and probes it with --prefix; the publish job checks the MSIs' signatures
  (osslsigncode) before uploading them; republish_tag re-uploads a tag's
  Windows MSIs from its GitHub release through the same script after the same
  check.

Mock justification: none. The scripts and the hook run for real; the
workflow and recipe files are read as text and YAML, because what they pin
is their content. That the guard really refuses or warns on Windows is
tests/windows-msi-update-e2e/run.ps1's job.
"""

from __future__ import annotations

import os
import re
import subprocess
import sys
import tempfile
import unittest
import uuid
import xml.etree.ElementTree as ET
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT / "tests"))

from msi_user_path_hook_test import PROJECT_WXS, WIX_NS  # noqa: E402

HOOK = ROOT / "electron-app" / "build-resources" / "msiProject.cjs"
FEED = ROOT / "scripts" / "windows-update-feed.sh"
RELEASE = ROOT / ".github" / "workflows" / "release.yml"
CI = ROOT / ".github" / "workflows" / "ci.yml"
JUSTFILE = ROOT / "Justfile"
BUILDER_YML = ROOT / "electron-app" / "electron-builder.yml"
CRATE = ROOT / "crates" / "ah-windows-updater"
INSTALL_PS1 = ROOT / "install" / "install.ps1"
STAGE_CLI = ROOT / "scripts" / "stage-windows-cli-binaries.py"
PROD_FEED = "https://downloads.agent-harbor.com/windows"
TAG_EXPR = "${{ startsWith(github.ref, 'refs/tags/v') && !inputs.dry_run && inputs.republish_tag == '' }}"
NS = {"w": WIX_NS}


def tag(name: str) -> str:
    return f"{{{WIX_NS}}}{name}"


def read(path: Path) -> str:
    return path.read_text(encoding="utf-8")


def job_block(text: str, job: str) -> str:
    """The text of one top-level job of a workflow (two-space indented key)."""
    m = re.search(rf"^  {re.escape(job)}:\n(.*?)(?=^  [A-Za-z0-9_-]+:\n|\Z)", text, re.S | re.M)
    if not m:
        raise AssertionError(f"no job {job}")
    return m.group(1)


def steps(block: str) -> list[str]:
    """The steps of a job, each as its text, in order."""
    return [s for s in re.split(r"^      - ", block, flags=re.M)[1:]]


def step_index(block: str, needle: str) -> int:
    for i, s in enumerate(steps(block)):
        if needle in s:
            return i
    raise AssertionError(f"no step containing {needle!r}")


def rust_sources() -> str:
    return "\n".join(read(p) for p in sorted(CRATE.rglob("*.rs")) if "target" not in p.parts)


class FeedScript(unittest.TestCase):
    def feed(self, **env: str) -> subprocess.CompletedProcess[str]:
        clean = {"PATH": os.environ.get("PATH", "/usr/bin:/bin")}
        clean.update(env)
        return subprocess.run(["bash", str(FEED)], env=clean, capture_output=True, text=True, check=False)

    def test_only_a_release_tag_run_gets_the_published_feed(self) -> None:
        self.assertEqual(self.feed(AH_RELEASE_TAG_RUN="true", GITHUB_RUN_ID="42").stdout.strip(), PROD_FEED)
        for value in ("false", "", "True", "1", "yes"):
            out = self.feed(AH_RELEASE_TAG_RUN=value, GITHUB_RUN_ID="42").stdout.strip()
            self.assertEqual(out, "https://downloads.agent-harbor.com/_staging/42/windows", value)

    def test_a_local_build_gets_the_local_staging_feed(self) -> None:
        self.assertEqual(self.feed().stdout.strip(), "https://downloads.agent-harbor.com/_staging/local/windows")

    def test_a_run_id_that_names_another_directory_is_refused(self) -> None:
        for bad in ("../windows", "a/b", "x y"):
            self.assertNotEqual(self.feed(GITHUB_RUN_ID=bad).returncode, 0, bad)

    def test_the_helpers_compiled_in_default_is_the_local_feed(self) -> None:
        build_rs = read(CRATE / "build.rs")
        self.assertIn("https://downloads.agent-harbor.com/_staging/local/windows", build_rs)
        self.assertIn('rerun-if-env-changed=AH_WINDOWS_UPDATE_FEED', build_rs)


class WorkflowFeed(unittest.TestCase):
    def check_job(self, text: str, job: str, build_step: str, tag_expr: str | None) -> None:
        block = job_block(text, job)
        feed = step_index(block, "scripts/windows-update-feed.sh")
        feed_step = steps(block)[feed]
        self.assertIn("scripts/windows-update-feed.sh --github-env", feed_step)
        if tag_expr is None:
            self.assertNotIn("AH_RELEASE_TAG_RUN", feed_step, f"{job}: a CI build is never a release")
        else:
            self.assertIn(f"AH_RELEASE_TAG_RUN: {tag_expr}", feed_step)
        self.assertLess(feed, step_index(block, build_step), f"{job}: the feed is chosen before the build")
        check = step_index(block, "--print-feed")
        self.assertGreater(check, step_index(block, build_step))
        self.assertIn("AH_WINDOWS_UPDATE_FEED", steps(block)[check])

    def test_release_jobs_choose_the_feed_like_the_signing_gate(self) -> None:
        text = read(RELEASE)
        for job, recipe in (("build-windows-x64", "just build-electron-windows-x64"), ("build-windows-arm64", "just build-electron-windows-arm64")):
            block = job_block(text, job)
            gate = steps(block)[step_index(block, "scripts/windows-signing-gate.sh")]
            self.assertIn(f"AH_RELEASE_TAG_RUN: {TAG_EXPR}", gate)
            self.check_job(text, job, recipe, TAG_EXPR)

    def test_ci_builds_get_their_runs_staging_feed(self) -> None:
        self.check_job(read(CI), "build-electron-windows", "just build-electron-windows-x64", None)

    def test_nothing_else_sets_the_feed_or_the_test_identity(self) -> None:
        for path in list((ROOT / ".github" / "workflows").glob("*.yml")) + [JUSTFILE]:
            text = read(path)
            self.assertNotRegex(text, r"AH_WINDOWS_UPDATE_FEED\s*[:=]", f"{path.name} sets the feed directly")
            if path.name != "windows-update-tests.yml":
                self.assertNotIn("e2e-test-identity", text, f"{path.name} enables the test identity")


class PackageGuardHook(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = Path(tempfile.mkdtemp(prefix="m2u-hook-"))
        self.dll = self.tmp / "ah_msi_guard.dll"
        self.dll.write_bytes(b"MZ guard")
        self.wxs = self.tmp / "project.wxs"
        self.wxs.write_text(PROJECT_WXS, encoding="utf-8")

    def tearDown(self) -> None:
        for p in sorted(self.tmp.rglob("*"), reverse=True):
            p.unlink() if p.is_file() else p.rmdir()
        self.tmp.rmdir()

    def run_hook(self, dll: str | None) -> subprocess.CompletedProcess[str]:
        env = {k: v for k, v in os.environ.items() if k != "AH_MSI_GUARD_DLL"}
        if dll is not None:
            env["AH_MSI_GUARD_DLL"] = dll
        script = (
            "const hook = require(process.argv[1]);"
            "Promise.resolve(hook.default(process.argv[2]))"
            ".catch((e) => { console.error(e.message); process.exit(3); });"
        )
        return subprocess.run(["node", "-e", script, str(HOOK), str(self.wxs)], env=env, capture_output=True, text=True, check=False)

    def product(self) -> ET.Element:
        result = self.run_hook(str(self.dll))
        self.assertEqual(result.returncode, 0, result.stderr)
        root = ET.fromstring(read(self.wxs))
        product = root.find("w:Product", NS)
        assert product is not None
        return product

    def test_restart_manager_is_disabled(self) -> None:
        props = {p.get("Id"): p.get("Value") for p in self.product().findall("w:Property", NS)}
        self.assertEqual(props.get("MSIRESTARTMANAGERCONTROL"), "Disable")

    def test_the_old_product_is_removed_inside_the_transaction(self) -> None:
        upgrades = self.product().findall("w:MajorUpgrade", NS)
        self.assertEqual(len(upgrades), 1)
        self.assertEqual(upgrades[0].get("Schedule"), "afterInstallInitialize")
        self.assertEqual(upgrades[0].get("AllowSameVersionUpgrades"), "yes")

    def test_install_location_is_recorded(self) -> None:
        sets = [s for s in self.product().findall("w:SetProperty", NS) if s.get("Id") == "ARPINSTALLLOCATION"]
        self.assertEqual(len(sets), 1)
        self.assertEqual(sets[0].get("Value"), "[APPLICATIONFOLDER]")
        self.assertEqual(sets[0].get("After"), "CostFinalize")

    def test_the_guard_is_deferred_unimpersonated_and_right_after_remove_existing_products(self) -> None:
        product = self.product()
        binaries = {b.get("Id"): b.get("SourceFile") for b in product.findall("w:Binary", NS)}
        self.assertEqual(binaries.get("AhMsiGuard"), str(self.dll))
        actions = {a.get("Id"): a for a in product.findall("w:CustomAction", NS)}
        guard = actions["AhRefuseWhileRunning"]
        self.assertEqual(
            {k: guard.get(k) for k in ("BinaryKey", "DllEntry", "Execute", "Impersonate", "Return")},
            {"BinaryKey": "AhMsiGuard", "DllEntry": "AhRefuseWhileRunning", "Execute": "deferred", "Impersonate": "no", "Return": "check"},
        )
        prepare = actions["AhGuardPrepare"]
        self.assertEqual(
            {k: prepare.get(k) for k in ("BinaryKey", "DllEntry", "Execute", "Return")},
            {"BinaryKey": "AhMsiGuard", "DllEntry": "AhGuardPrepare", "Execute": "immediate", "Return": "check"},
        )
        sequences = product.findall("w:InstallExecuteSequence", NS)
        self.assertEqual(len(sequences), 1)
        customs = {c.get("Action"): c for c in sequences[0].findall("w:Custom", NS)}
        # After it: a deferred action before a RemoveExistingProducts scheduled
        # afterInstallInitialize is Windows Installer error 2613 (found by
        # windows_msi_update_e2e on win-ci-bare-001, 2026-11-27).
        self.assertEqual(customs["AhRefuseWhileRunning"].get("After"), "RemoveExistingProducts")
        self.assertIsNone(customs["AhRefuseWhileRunning"].get("Before"))
        self.assertEqual(customs["AhGuardPrepare"].get("Before"), "InstallInitialize")
        # Unconditioned: it runs on install, upgrade, repair and uninstall,
        # and decides itself whether to refuse or to warn (UPD2 (b)).
        for name in ("AhRefuseWhileRunning", "AhGuardPrepare"):
            self.assertEqual((customs[name].text or "").strip(), "", name)

    def test_the_path_and_winfsp_parts_are_kept(self) -> None:
        text = (ET.tostring(self.product(), encoding="unicode"))
        self.assertIn("AgentHarborCliMachinePath", text)
        self.assertIn("WINFSPINSTALLED", text)

    def test_is_idempotent(self) -> None:
        self.product()
        once = read(self.wxs)
        self.assertEqual(self.run_hook(str(self.dll)).returncode, 0)
        self.assertEqual(read(self.wxs), once)

    def test_a_missing_guard_dll_fails_the_build_and_leaves_the_project(self) -> None:
        for dll in (None, "", str(self.tmp / "absent.dll")):
            result = self.run_hook(dll)
            self.assertNotEqual(result.returncode, 0, dll)
            self.assertIn("AH_MSI_GUARD_DLL", result.stderr)
            self.assertEqual(read(self.wxs), PROJECT_WXS)

    def test_a_template_that_already_has_an_execute_sequence_is_refused(self) -> None:
        self.wxs.write_text(PROJECT_WXS.replace("</Product>", "<InstallExecuteSequence/></Product>"), encoding="utf-8")
        self.assertNotEqual(self.run_hook(str(self.dll)).returncode, 0)


class Identity(unittest.TestCase):
    def test_the_pinned_upgrade_code_is_electron_builders(self) -> None:
        app_id = re.search(r"^appId:\s*(\S+)", read(BUILDER_YML), re.M).group(1)
        # app-builder-lib MsiTarget: UUID.v5(appId, d752fe43-5d44-44d5-9fc9-6dd1bf19d5cc)
        expected = str(uuid.uuid5(uuid.UUID("d752fe43-5d44-44d5-9fc9-6dd1bf19d5cc"), app_id)).upper()
        self.assertIn(f"{{{expected}}}", rust_sources())
        self.assertNotRegex(read(BUILDER_YML), r"(?m)^\s*upgradeCode:")

    def test_the_helpers_publisher_is_install_ps1s(self) -> None:
        ps1 = read(INSTALL_PS1)
        org = re.search(r"\$AhPublisherOrganization = '([^']*)'", ps1).group(1)
        eku = re.search(r"\$AhPublisherIdentityEku = '([^']*)'", ps1).group(1)
        src = rust_sources()
        self.assertRegex(src, rf'PUBLISHER_ORGANIZATION: &str = "{re.escape(org)}";')
        self.assertRegex(src, rf'PUBLISHER_IDENTITY_EKU: &str = "{re.escape(eku)}";')


class Packaging(unittest.TestCase):
    def test_no_nsis_target_or_recipe_remains(self) -> None:
        builder = read(BUILDER_YML)
        self.assertNotRegex(builder, r"(?m)^\s*-?\s*target:\s*nsis")
        self.assertNotRegex(builder, r"(?m)^nsis:")
        self.assertFalse((ROOT / "electron-app" / "build-resources" / "installer.nsh").exists())
        self.assertNotRegex(read(JUSTFILE), r"--win nsis|build-electron-windows-nsis")

    def test_the_helper_is_packaged_for_both_architectures(self) -> None:
        builder = read(BUILDER_YML)
        for triple in ("x86_64-pc-windows-msvc", "aarch64-pc-windows-msvc"):
            self.assertIn(f"- from: ../target/{triple}/release/ah-update-helper.exe\n      to: cli/ah-update-helper.exe", builder)

    def test_the_recipes_build_stage_and_use_the_helper_and_the_guard(self) -> None:
        just = read(JUSTFILE)
        for arch, triple in (("x64", "x86_64-pc-windows-msvc"), ("arm64", "aarch64-pc-windows-msvc")):
            build = re.search(rf"^build-cli-windows-{arch}:\n((?:    .*\n)+)", just, re.M).group(1)
            self.assertIn("--package ah-windows-updater", build)
            self.assertIn("--package ah-msi-guard", build)
            check = re.search(r"^check-cli-windows-x64:\n((?:    .*\n)+)", just, re.M).group(1)
            self.assertIn("--package ah-windows-updater", check)
            electron = re.search(rf"^build-electron-windows-{arch}:.*\n((?:    .*\n)+)", just, re.M).group(1)
            self.assertIn(f'AH_MSI_GUARD_DLL="{{{{root-dir}}}}/target/{triple}/release/ah_msi_guard.dll"', electron)
        stage = read(STAGE_CLI)
        self.assertIn('"ah-update-helper.exe"', stage)
        self.assertIn('"ah_msi_guard.dll"', stage)


class Publication(unittest.TestCase):
    def test_a_dry_run_stages_its_upload_and_probes_it(self) -> None:
        text = read(RELEASE)
        block = job_block(text, "stage-windows-dry-run")
        self.assertRegex(block, r"if: >-\s+\$\{\{[^}]*inputs\.dry_run && inputs\.stage_windows_feed\b")
        upload = steps(block)[step_index(block, "scripts/upload-windows-cloudflare.sh")]
        self.assertIn('--staging-run-id "${GITHUB_RUN_ID}"', upload)
        probe = steps(block)[step_index(block, "scripts/check-public-channels.sh")]
        self.assertIn('--prefix "_staging/${GITHUB_RUN_ID}"', probe)
        self.assertLess(step_index(block, "upload-windows-cloudflare.sh"), step_index(block, "check-public-channels.sh"))

    def test_only_the_tag_publish_writes_windows_and_it_checks_signatures_first(self) -> None:
        text = read(RELEASE)
        # Invocations (./scripts/...), not the comments that name the script.
        uploads = [m.start() for m in re.finditer(r"\./scripts/upload-windows-cloudflare\.sh", text)]
        self.assertEqual(len(uploads), 3, "publish, republish and the dry-run staging upload")
        for job in ("publish", "republish-windows"):
            block = job_block(text, job)
            check = step_index(block, "scripts/verify-windows-msi-authenticode.sh")
            upload = step_index(block, "scripts/upload-windows-cloudflare.sh")
            self.assertLess(check, upload, job)
            self.assertIn("scripts/windows-signing/microsoft-identity-verification-root-2020.pem", steps(block)[check])
            self.assertNotIn("--staging-run-id", steps(block)[upload], job)
        publish = job_block(text, "publish")
        self.assertNotIn("dry_run", steps(publish)[step_index(publish, "scripts/upload-windows-cloudflare.sh")])

    def test_republish_reuploads_the_tags_windows_msis_through_the_same_script(self) -> None:
        block = job_block(read(RELEASE), "republish-windows")
        self.assertRegex(block, r"if: \$\{\{[^}]*inputs\.republish_tag != ''")
        self.assertIn('--version "${REPUBLISH_TAG#v}"', steps(block)[step_index(block, "scripts/upload-windows-cloudflare.sh")])
        self.assertIn("gh release download", block)


if __name__ == "__main__":
    unittest.main(verbosity=1)
