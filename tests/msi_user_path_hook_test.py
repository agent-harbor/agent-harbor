#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""The MSI puts the CLI on the user's Path (IS-M11, WQ8).

The per-user MSI installs the CLI core in `<install dir>\\resources\\cli\\`
(`ah.exe`, `oq.exe`, ...; specs/Packaging.md, Windows "Distribution Formats").
WQ8, Approved by Zahary Karadjov, 2026-11-21: the MSI, not the install script,
adds that directory to the user's `Path` (`HKCU\\Environment`), so `ah` runs in
a new terminal; uninstall removes the entry again.

electron-builder's `msi` target compiles one fixed WiX template, so the entry
is spliced into the generated `project.wxs` by the `msiProjectCreated` hook,
`electron-app/build-resources/msiWinFsp.cjs`, beside the WinFsp check. These
cases run the real hook under node on a `project.wxs` and parse the result as
XML. They check:

- a `<Component>` under `APPLICATIONFOLDER` holds an `<Environment>` that sets
  `PATH`, per user (`System="no"`), appended (`Part="last"`), removed on
  uninstall (`Permanent="no"`), to `[APPLICATIONFOLDER]resources\\cli`;
- the component's key path is an HKCU registry value (a per-user component
  needs one, Windows Installer ICE38) and its GUID is fixed, so upgrades and
  uninstall find the same component;
- the component is installed: `ProductFeature`, the template's one feature,
  references it;
- the WinFsp check is still injected, the hook stays idempotent, and it
  refuses a project whose layout it does not recognise;
- the directory is the one electron-builder.yml installs `ah.exe` into and
  the one install/install.ps1 runs `ah.exe` from.

Mock justification: the `project.wxs` is a fixture written to the structure of
app-builder-lib 26.18.1's templates/msi/template.xml (the version yarn.lock
pins) with its placeholders filled in, because the real file exists only
inside an electron-builder MSI build on Windows. The hook under test runs
unchanged. Whether WiX compiles the result and Windows Installer writes the
user Path is checked on a Windows host (IS-M11 F-rows), not here.
"""

from __future__ import annotations

import os
import shutil
import subprocess
import sys
import tempfile
import unittest
import xml.etree.ElementTree as ET
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
HOOK = ROOT / "electron-app" / "build-resources" / "msiWinFsp.cjs"
WIX_NS = "http://wixtoolset.org/schemas/v4/wxs"
NS = {"w": WIX_NS}

# app-builder-lib 26.18.1 templates/msi/template.xml, per-user, with one file.
PROJECT_WXS = f"""<?xml version="1.0" encoding="UTF-8"?>
<Wix xmlns="{WIX_NS}">
  <Product Id="*" Name="Agent Harbor" UpgradeCode="6a3f4d8e-0000-0000-0000-000000000000" Version="0.7.0" Language="1033" Codepage="65001" Manufacturer="Schelling Point Labs Inc">
    <Package Compressed="yes" InstallerVersion="500"/>
    <MajorUpgrade AllowSameVersionUpgrades="yes" DowngradeErrorMessage='A newer version of "[ProductName]" is already installed.'/>
    <MediaTemplate CompressionLevel="high" EmbedCab="yes"/>
    <Property Id="WIXUI_INSTALLDIR" Value="APPLICATIONFOLDER"/>
    <Property Id="ApplicationFolderName" Value="Agent Harbor"/>
    <Property Id="WixAppFolder" Value="WixPerUserFolder"/>
    <Property Id="ALLUSERS" Secure="yes" Value="2"/>
    <Property Id="MSIINSTALLPERUSER" Secure="yes" Value="1"/>
    <Directory Id="TARGETDIR" Name="SourceDir">
      <Directory Id="LocalAppDataFolder">
        <Directory Id="APPLICATIONFOLDER" Name="Agent Harbor"/>
      </Directory>
      <Directory Id="ProgramMenuFolder"/>
    </Directory>
    <!-- Files -->
    <Feature Id="ProductFeature" Absent="disallow">
      <ComponentGroupRef Id="ProductComponents"/>
    </Feature>
    <ComponentGroup Id="ProductComponents" Directory="APPLICATIONFOLDER">
      <Component><File Name="Agent Harbor.exe" Source="C:\\b\\win-unpacked\\Agent Harbor.exe" KeyPath="yes"/></Component>
    </ComponentGroup>
  </Product>
</Wix>
"""


def run_hook(path: Path) -> subprocess.CompletedProcess[str]:
    """Run the hook's default export on `path`, as electron-builder does."""
    script = (
        "const hook = require(process.argv[1]);"
        "Promise.resolve(hook.default(process.argv[2]))"
        ".catch((e) => { console.error(e.message); process.exit(3); });"
    )
    return subprocess.run(
        ["node", "-e", script, str(HOOK), str(path)],
        capture_output=True,
        text=True,
        check=False,
    )


def tag(name: str) -> str:
    return f"{{{WIX_NS}}}{name}"


class MsiUserPathHookTest(unittest.TestCase):
    def setUp(self) -> None:
        if shutil.which("node") is None:
            self.fail("node is required (enter the dev shell)")
        self.tmp = Path(tempfile.mkdtemp(prefix="msi-user-path-"))
        self.addCleanup(shutil.rmtree, self.tmp)
        self.wxs = self.tmp / "project.wxs"
        self.wxs.write_text(PROJECT_WXS, encoding="utf-8")

    def patched(self) -> ET.Element:
        result = run_hook(self.wxs)
        self.assertEqual(result.returncode, 0, result.stderr)
        return ET.parse(self.wxs).getroot()

    def path_component(self, root: ET.Element) -> ET.Element:
        found = [
            component
            for component in root.iter(tag("Component"))
            if component.find("w:Environment", NS) is not None
        ]
        self.assertEqual(len(found), 1, "expected exactly one component with an <Environment>")
        return found[0]

    def test_sets_the_user_path_to_the_cli_directory(self) -> None:
        component = self.path_component(self.patched())
        env = component.find("w:Environment", NS)
        assert env is not None
        self.assertEqual(env.get("Name"), "PATH")
        self.assertEqual(env.get("Value"), "[APPLICATIONFOLDER]resources\\cli")
        self.assertEqual(env.get("Action"), "set")
        self.assertEqual(env.get("Part"), "last")
        self.assertEqual(env.get("System"), "no")
        self.assertEqual(env.get("Permanent"), "no")

    def test_component_is_per_user_with_a_fixed_guid(self) -> None:
        root = self.patched()
        component = self.path_component(root)
        guid = component.get("Guid", "")
        self.assertRegex(guid, r"^\{?[0-9A-Fa-f]{8}(-[0-9A-Fa-f]{4}){3}-[0-9A-Fa-f]{12}\}?$")
        key = component.find("w:RegistryValue", NS)
        assert key is not None, "no registry key path"
        self.assertEqual(key.get("Root"), "HKCU")
        self.assertEqual(key.get("KeyPath"), "yes")
        # It lives in the install directory.
        parents = [
            ref
            for ref in root.iter(tag("DirectoryRef"))
            if component in list(ref)
        ]
        self.assertEqual([p.get("Id") for p in parents], ["APPLICATIONFOLDER"])
        # The GUID is a constant of the hook, not generated per build.
        self.assertIn(guid.strip("{}").lower(), HOOK.read_text(encoding="utf-8").lower())

    def test_product_feature_installs_the_component(self) -> None:
        root = self.patched()
        component = self.path_component(root)
        features = [f for f in root.iter(tag("Feature")) if f.get("Id") == "ProductFeature"]
        self.assertEqual(len(features), 1)
        refs = [r.get("Id") for r in features[0].iter(tag("ComponentRef"))]
        self.assertEqual(refs, [component.get("Id")])

    def test_keeps_the_winfsp_check(self) -> None:
        root = self.patched()
        searches = [s.get("Key") for s in root.iter(tag("RegistrySearch"))]
        self.assertEqual(searches, ["SOFTWARE\\WinFsp", "SOFTWARE\\WinFsp"])
        actions = [a.get("Id") for a in root.iter(tag("CustomAction"))]
        self.assertIn("WarnWinFspMissing", actions)

    def test_is_idempotent(self) -> None:
        self.patched()
        once = self.wxs.read_text(encoding="utf-8")
        root = self.patched()
        self.assertEqual(self.wxs.read_text(encoding="utf-8"), once)
        self.path_component(root)

    def test_refuses_a_project_without_the_product_feature(self) -> None:
        self.wxs.write_text(
            PROJECT_WXS.replace('<Feature Id="ProductFeature"', '<Feature Id="Other"'),
            encoding="utf-8",
        )
        result = run_hook(self.wxs)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("ProductFeature", result.stderr)
        self.assertEqual(self.wxs.read_text(encoding="utf-8").count("Environment"), 0)

    def test_directory_is_where_the_package_puts_ah_exe(self) -> None:
        builder = (ROOT / "electron-app" / "electron-builder.yml").read_text(encoding="utf-8")
        self.assertRegex(builder, r"(?m)^\s+to: cli/ah\.exe$")
        script = (ROOT / "install" / "install.ps1").read_text(encoding="utf-8")
        self.assertIn("'\\resources\\cli'", script)


if __name__ == "__main__":
    log_dir = Path(os.environ.get("AH_TEST_LOG_DIR", ROOT / ".result" / "test-logs"))
    log_dir.mkdir(parents=True, exist_ok=True)
    fd, log_name = tempfile.mkstemp(prefix="msi-user-path-hook.", suffix=".log", dir=log_dir)
    with os.fdopen(fd, "w", encoding="utf-8") as log:
        runner = unittest.TextTestRunner(stream=log, verbosity=2)
        outcome = runner.run(unittest.defaultTestLoader.loadTestsFromTestCase(MsiUserPathHookTest))
    size = Path(log_name).stat().st_size
    if outcome.wasSuccessful():
        print(f"msi user Path hook test passed; log: {log_name}")
        sys.exit(0)
    print(f"msi user Path hook test failed; log: {log_name} ({size} bytes)", file=sys.stderr)
    sys.exit(1)
