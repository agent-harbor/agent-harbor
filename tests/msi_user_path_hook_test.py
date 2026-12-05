#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""The MSI puts the CLI on the Path of its install scope (IS-M11, WQ8).

The MSI installs the CLI core in `<install dir>\\resources\\cli\\`
(`ah.exe`, `oq.exe`, ...; specs/Packaging.md, Windows "Distribution Formats").
WQ8, Approved by Zahary Karadjov, 2026-11-21: the MSI, not the install script,
adds that directory to `Path`, so `ah` runs in a new terminal; uninstall
removes the entry again. The MSI is dual-purpose: a per-user install writes the
user's `Path` (`HKCU\\Environment`), a per-machine one (`ALLUSERS=1`, the
"everyone" choice of its scope dialog) the machine's (MSI1 (b), Zahary
Karadjov, 2026-11-25: "Fix the per-machine Path component").

electron-builder's `msi` target compiles one fixed WiX template, so the entry
is spliced into the generated `project.wxs` by the `msiProjectCreated` hook,
`electron-app/build-resources/msiProject.cjs`, beside the WinFsp check. These
cases run the real hook under node on a `project.wxs` and parse the result as
XML. They check:

- two `<Component>`s under `APPLICATIONFOLDER` each hold an `<Environment>`
  that sets `PATH`, appended (`Part="last"`), removed on uninstall
  (`Permanent="no"`), to `[APPLICATIONFOLDER]resources\\cli`: one per user
  (`System="no"`), one per machine (`System="yes"`);
- the per-user component's key path is an HKCU registry value (a per-user
  component needs one, Windows Installer ICE38), the per-machine one's an HKLM
  value, and both GUIDs are fixed, so upgrades and uninstall find the same
  components;
- each component's `<Condition>` selects it for exactly one install scope:
  evaluated with Windows Installer's condition rules for every way the scope
  is set (the dialog's ALLUSERS="" or 1, the command line's ALLUSERS=1, or
  ALLUSERS=2 with MSIINSTALLPERUSER 1 or ""), exactly one component is
  installed, the one of that scope;
- both components are installed by `ProductFeature`, the template's one
  feature;
- the WinFsp check is still injected, the hook stays idempotent, and it
  refuses a project whose layout it does not recognise;
- the directory is the one electron-builder.yml installs `ah.exe` into and
  the one install/install.ps1 runs `ah.exe` from.

Mock justification: the `project.wxs` is a fixture written to the structure of
app-builder-lib 26.18.1's templates/msi/template.xml (the version yarn.lock
pins) with its placeholders filled in, because the real file exists only
inside an electron-builder MSI build on Windows. The hook under test runs
unchanged. The condition evaluator below implements only the subset of the
Windows Installer condition syntax the hook uses
(https://learn.microsoft.com/en-us/windows/win32/msi/conditional-statement-syntax),
and refuses anything else, so a condition it cannot read fails rather than
passes. Whether WiX compiles the result and Windows Installer writes the user
or machine Path is checked on a Windows host (IS-M11 F-rows), not here.
"""

from __future__ import annotations

import os
import re
import shutil
import subprocess
import sys
import tempfile
import unittest
import xml.etree.ElementTree as ET
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
HOOK = ROOT / "electron-app" / "build-resources" / "msiProject.cjs"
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
    """Run the hook's default export on `path`, as electron-builder does.

    The hook also adds the package guard, whose DLL it requires
    (AH_MSI_GUARD_DLL); a placeholder file beside the project stands in for
    the built ah_msi_guard.dll, whose content the hook does not read
    (tests/windows_update_contract_test.py covers the guard).
    """
    dll = path.parent / "ah_msi_guard.dll"
    if not dll.exists():
        dll.write_bytes(b"MZ")
    env = dict(os.environ, AH_MSI_GUARD_DLL=str(dll))
    script = (
        "const hook = require(process.argv[1]);"
        "Promise.resolve(hook.default(process.argv[2]))"
        ".catch((e) => { console.error(e.message); process.exit(3); });"
    )
    return subprocess.run(
        ["node", "-e", script, str(HOOK), str(path)],
        env=env,
        capture_output=True,
        text=True,
        check=False,
    )


def tag(name: str) -> str:
    return f"{{{WIX_NS}}}{name}"


# The ways an install's scope is set, the properties Windows Installer then
# evaluates component conditions with, and the scope that results
# (https://learn.microsoft.com/en-us/windows/win32/msi/single-package-authoring;
# electron-builder's InstallScopeDlg publishes ALLUSERS "" or 1). An unset
# property is the empty string.
SCOPES = (
    ("dialog: just for you", {"ALLUSERS": "", "MSIINSTALLPERUSER": "1"}, "user"),
    ("dialog: everyone", {"ALLUSERS": "1", "MSIINSTALLPERUSER": "1"}, "machine"),
    ("command line default (ALLUSERS=2, MSIINSTALLPERUSER=1)", {"ALLUSERS": "2", "MSIINSTALLPERUSER": "1"}, "user"),
    ("msiexec ALLUSERS=1", {"ALLUSERS": "1", "MSIINSTALLPERUSER": "1"}, "machine"),
    ('msiexec MSIINSTALLPERUSER=""', {"ALLUSERS": "2", "MSIINSTALLPERUSER": ""}, "machine"),
)


def msi_condition(text: str, props: dict[str, str]) -> bool:
    """Evaluate a Windows Installer condition of the form the hook writes.

    Grammar: or := and ("OR" and)*; and := not ("AND" not)*;
    not := "NOT" not | atom; atom := "(" or ")" | NAME "=" INT.
    Comparison binds tighter than the logical operators, as in Windows
    Installer. A property compared with an integer is equal only when its
    value is that integer.
    """
    tokens = re.findall(r"\(|\)|=|[A-Za-z_][A-Za-z0-9_.]*|\d+|\S", text)
    pos = 0

    def peek() -> str | None:
        return tokens[pos] if pos < len(tokens) else None

    def take(expected: str | None = None) -> str:
        nonlocal pos
        token = peek()
        if token is None or (expected is not None and token != expected):
            raise ValueError(f"condition {text!r}: expected {expected or 'a token'} at {token!r}")
        pos += 1
        return token

    def parse_or() -> bool:
        value = parse_and()
        while peek() == "OR":
            take()
            value = parse_and() or value
        return value

    def parse_and() -> bool:
        value = parse_not()
        while peek() == "AND":
            take()
            value = parse_not() and value
        return value

    def parse_not() -> bool:
        if peek() == "NOT":
            take()
            return not parse_not()
        return parse_atom()

    def parse_atom() -> bool:
        if peek() == "(":
            take("(")
            value = parse_or()
            take(")")
            return value
        name = take()
        if not re.fullmatch(r"[A-Z_][A-Z0-9_]*", name) or name in ("AND", "OR", "NOT"):
            raise ValueError(f"condition {text!r}: unexpected {name!r}")
        take("=")
        number = take()
        if not number.isdigit():
            raise ValueError(f"condition {text!r}: {name} compared with {number!r}, not an integer")
        return props.get(name, "") == number

    value = parse_or()
    if peek() is not None:
        raise ValueError(f"condition {text!r}: trailing {peek()!r}")
    return value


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

    def path_components(self, root: ET.Element) -> dict[str, ET.Element]:
        """The Path components, by scope: `System="no"` user, `"yes"` machine."""
        found: dict[str, ET.Element] = {}
        for component in root.iter(tag("Component")):
            env = component.find("w:Environment", NS)
            if env is None:
                continue
            scope = {"no": "user", "yes": "machine"}.get(env.get("System", ""))
            self.assertIsNotNone(scope, f"<Environment System={env.get('System')!r}>")
            self.assertNotIn(scope, found, f"two {scope} Path components")
            found[scope] = component
        self.assertEqual(sorted(found), ["machine", "user"])
        return found

    def test_sets_the_path_of_each_scope_to_the_cli_directory(self) -> None:
        for scope, component in self.path_components(self.patched()).items():
            with self.subTest(scope=scope):
                env = component.find("w:Environment", NS)
                assert env is not None
                self.assertEqual(env.get("Name"), "PATH")
                self.assertEqual(env.get("Value"), "[APPLICATIONFOLDER]resources\\cli")
                self.assertEqual(env.get("Action"), "set")
                self.assertEqual(env.get("Part"), "last")
                self.assertEqual(env.get("Permanent"), "no")

    def test_components_have_their_scope_key_path_and_a_fixed_guid(self) -> None:
        root = self.patched()
        components = self.path_components(root)
        hook = HOOK.read_text(encoding="utf-8").lower()
        guids = set()
        for scope, hive in (("user", "HKCU"), ("machine", "HKLM")):
            with self.subTest(scope=scope):
                component = components[scope]
                guid = component.get("Guid", "")
                self.assertRegex(guid, r"^\{?[0-9A-Fa-f]{8}(-[0-9A-Fa-f]{4}){3}-[0-9A-Fa-f]{12}\}?$")
                guids.add(guid.lower())
                key = component.find("w:RegistryValue", NS)
                assert key is not None, "no registry key path"
                self.assertEqual(key.get("Root"), hive)
                self.assertEqual(key.get("KeyPath"), "yes")
                # It lives in the install directory.
                parents = [ref for ref in root.iter(tag("DirectoryRef")) if component in list(ref)]
                self.assertEqual([p.get("Id") for p in parents], ["APPLICATIONFOLDER"])
                # The GUID is a constant of the hook, not generated per build.
                self.assertIn(guid.strip("{}").lower(), hook)
        self.assertEqual(len(guids), 2, "the two components share a GUID")

    def test_each_install_scope_installs_exactly_its_own_component(self) -> None:
        components = self.path_components(self.patched())
        conditions = {}
        for scope, component in components.items():
            condition = component.findall("w:Condition", NS)
            self.assertEqual(len(condition), 1, f"the {scope} component needs one <Condition>")
            conditions[scope] = (condition[0].text or "").strip()
        for label, props, expected in SCOPES:
            with self.subTest(label):
                selected = [s for s, c in conditions.items() if msi_condition(c, props)]
                self.assertEqual(selected, [expected], f"{props} selects {selected}")

    def test_condition_evaluator_refuses_what_it_cannot_read(self) -> None:
        for text in ("ALLUSERS", "ALLUSERS = 1 OR", "ALLUSERS >= 1", "ALLUSERS = \"1\"", "(ALLUSERS = 1"):
            with self.subTest(text):
                with self.assertRaises(ValueError):
                    msi_condition(text, {})
        self.assertTrue(msi_condition("NOT (A = 1) AND B = 2", {"B": "2"}))
        self.assertFalse(msi_condition("A = 1 OR (B = 2 AND NOT (C = 1))", {"B": "2", "C": "1"}))

    def test_product_feature_installs_both_components(self) -> None:
        root = self.patched()
        components = self.path_components(root)
        features = [f for f in root.iter(tag("Feature")) if f.get("Id") == "ProductFeature"]
        self.assertEqual(len(features), 1)
        refs = sorted(r.get("Id") or "" for r in features[0].iter(tag("ComponentRef")))
        self.assertEqual(refs, sorted(c.get("Id") or "" for c in components.values()))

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
        self.path_components(root)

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
