#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""The release signs every Electron helper with V8's JIT entitlements.

`.github/workflows/release.yml` (job `build-macos`, step "Sign App Bundle")
signs the whole app with one rcodesign call. rcodesign does not carry
entitlements into nested bundles, and electron-builder signs nothing there
(signing is off for the release), so every nested bundle that needs
entitlements gets them from a scoped `--entitlements-xml-file
"<bundle path>:<file>"`. The Electron helpers in
`Contents/Frameworks/<product> Helper<suffix>.app` run V8. Under the hardened
runtime that `--for-notarization` turns on, V8 needs
`com.apple.security.cs.allow-jit` and
`com.apple.security.cs.allow-unsigned-executable-memory`. Without them a
renderer dies at start in v8_initializer (EXC_BREAKPOINT), and the window
stays empty, while notarization and spctl accept the app.

This file reads the step and the entitlements files it names. It fails
unless each helper the fleet signing lane lists (scripts/fleet_sign_macos.py,
HELPER_SUFFIXES and PRODUCT_NAME, the latter checked against electron-builder's
productName) is scoped to a file granting both keys.
Mutations (a helper line removed, a helper scoped to a file without
allow-jit, the step renamed) must be rejected. A control, the fleet lane's
own list, must be accepted.

Run: `python3 tests/macos_release_helper_entitlements_contract_test.py`
(standard library only, any host).
"""

from __future__ import annotations

import ast
import plistlib
import re
import shutil
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
RELEASE = ".github/workflows/release.yml"
FLEET_HELPER = "scripts/fleet_sign_macos.py"
BUILDER = "electron-app/electron-builder.yml"
JOB = "build-macos"
SIGN_STEP = "Sign App Bundle"
V8_KEYS = ("com.apple.security.cs.allow-jit", "com.apple.security.cs.allow-unsigned-executable-memory")


def job_text(release: str, job: str = JOB) -> str:
    start = re.search(rf"^  {re.escape(job)}:\n", release, re.M)
    if not start:
        return ""
    end = re.search(r"^  [A-Za-z0-9_-]+:\n", release[start.end() :], re.M)
    return release[start.end() : start.end() + end.start()] if end else release[start.end() :]


def steps_of(job: str) -> dict[str, str]:
    steps: dict[str, str] = {}
    for part in re.split(r"^      - name: ", job, flags=re.M)[1:]:
        name, _, body = part.partition("\n")
        steps[name.strip().strip("'\"")] = body
    return steps


def code_of(text: str) -> str:
    return "\n".join(line for line in text.splitlines() if not line.lstrip().startswith("#"))


def scoped_files(sign_step: str) -> dict[str, str]:
    """Bundle-relative path -> entitlements file, for each scoped --entitlements-xml-file."""
    scoped = {}
    for value in re.findall(r'--entitlements-xml-file[= ]+"([^"]+)"', code_of(sign_step)):
        rel, sep, path = value.rpartition(":")
        if sep:
            scoped[rel] = path
    return scoped


def builder_product_name(root: Path) -> str | None:
    match = re.search(r"^productName:\s*(.+?)\s*$", (root / BUILDER).read_text(), re.M)
    return match.group(1).strip("'\"") if match else None


def fleet_constants(source: str) -> dict:
    values = {}
    for node in ast.parse(source).body:
        if isinstance(node, ast.Assign) and len(node.targets) == 1 and isinstance(node.targets[0], ast.Name):
            if node.targets[0].id in ("PRODUCT_NAME", "HELPER_SUFFIXES"):
                values[node.targets[0].id] = ast.literal_eval(node.value)
    return values


def fleet_helpers(source: str) -> list[str]:
    """The helper bundles the fleet lane scopes, from its module-level constants."""
    values = fleet_constants(source)
    product, suffixes = values["PRODUCT_NAME"], values["HELPER_SUFFIXES"]
    return [f"Contents/Frameworks/{product} Helper{suffix}.app" for suffix in suffixes]


def violations(release: str, fleet_source: str, root: Path) -> list[str]:
    job = job_text(release)
    if not job:
        return [f"{RELEASE} has no job {JOB}"]
    steps = steps_of(job)
    if SIGN_STEP not in steps:
        return [f"{JOB} has no step {SIGN_STEP!r}"]
    product = fleet_constants(fleet_source)["PRODUCT_NAME"]
    if builder_product_name(root) != product:
        return [f"{FLEET_HELPER} PRODUCT_NAME {product!r} is not {BUILDER} productName {builder_product_name(root)!r}"]
    helpers = fleet_helpers(fleet_source)
    if len(helpers) < 4:
        return [f"{FLEET_HELPER} lists {len(helpers)} helpers; expected the four Electron helpers"]
    scoped = scoped_files(steps[SIGN_STEP])
    found = []
    for helper in helpers:
        path = scoped.get(helper)
        if path is None:
            found.append(f"{SIGN_STEP!r} gives {helper} no scoped entitlements file")
            continue
        file = root / path
        if not file.is_file():
            found.append(f"{helper}: entitlements file {path} does not exist")
            continue
        with file.open("rb") as f:
            entitlements = plistlib.load(f)
        missing = [k for k in V8_KEYS if entitlements.get(k) is not True]
        if missing:
            found.append(f"{helper} is signed with {path}, which lacks {', '.join(missing)}")
    return found


def mutate(text: str, old: str, new: str) -> str:
    assert old in text, f"mutation anchor not found: {old!r}"
    return text.replace(old, new, 1)


class ReleaseHelperEntitlementsContractTests(unittest.TestCase):
    def setUp(self) -> None:
        self.release = (ROOT / RELEASE).read_text()
        self.fleet = (ROOT / FLEET_HELPER).read_text()
        self.tmp = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, self.tmp)

    def test_release_conforms(self) -> None:
        self.assertEqual(violations(self.release, self.fleet, ROOT), [])

    def test_the_lists_are_read(self) -> None:
        # Anti-vacuity: the four helpers are known, and the step's scoped
        # files are parsed (the extension and the login item are among them).
        helpers = fleet_helpers(self.fleet)
        self.assertEqual(len(helpers), 4, helpers)
        self.assertIn("Contents/Frameworks/Agent Harbor Helper (Renderer).app", helpers)
        scoped = scoped_files(steps_of(job_text(self.release))[SIGN_STEP])
        self.assertIn("Contents/Library/LoginItems/Agent Harbor Background Process.app", scoped)

    def test_each_mutation_is_rejected(self) -> None:
        renderer = '--entitlements-xml-file "Contents/Frameworks/Agent Harbor Helper (Renderer).app:'
        line = next(l for l in self.release.splitlines(keepends=True) if renderer in l)
        for label, release in {
            "renderer line removed": mutate(self.release, line, ""),
            "renderer line commented out": mutate(self.release, line, "#" + line),
            "renderer scoped to a file without V8's keys": mutate(
                self.release, renderer + "electron-app/build-resources/entitlements.mac.inherit.plist",
                renderer + "crates/ah-background/macos/entitlements.plist"),
            "step renamed": mutate(self.release, f"      - name: {SIGN_STEP}\n", "      - name: Sign\n"),
        }.items():
            with self.subTest(mutation=label):
                self.assertNotEqual(release, self.release)
                self.assertNotEqual(violations(release, self.fleet, ROOT), [], f"mutation {label!r} was accepted")
        # A file that grants only one of the two keys.
        root = self.tmp / "root"
        inherit = "electron-app/build-resources/entitlements.mac.inherit.plist"
        (root / inherit).parent.mkdir(parents=True)
        with (ROOT / inherit).open("rb") as f:
            entitlements = plistlib.load(f)
        del entitlements["com.apple.security.cs.allow-jit"]
        with (root / inherit).open("wb") as f:
            plistlib.dump(entitlements, f)
        shutil.copy(ROOT / BUILDER, root / "electron-app" / "electron-builder.yml")
        with self.subTest(mutation="inherit file without allow-jit"):
            self.assertNotEqual(violations(self.release, self.fleet, root), [])
        # The product renamed in electron-builder only: every helper path moves.
        builder = (ROOT / BUILDER).read_text()
        renamed = re.sub(r"^productName:.*$", "productName: Harbor", builder, count=1, flags=re.M)
        self.assertNotEqual(renamed, builder)
        (root / "electron-app" / "electron-builder.yml").write_text(renamed)
        (root / inherit).write_bytes((ROOT / inherit).read_bytes())
        with self.subTest(mutation="productName renamed in electron-builder only"):
            self.assertNotEqual(violations(self.release, self.fleet, root), [])

    def test_a_fifth_helper_must_be_scoped_too(self) -> None:
        # Control in the other direction: a helper the fleet lane adds and the
        # release does not scope is reported.
        fleet = mutate(self.fleet, 'HELPER_SUFFIXES = ("", " (GPU)", " (Plugin)", " (Renderer)")',
                       'HELPER_SUFFIXES = ("", " (GPU)", " (Plugin)", " (Renderer)", " (Alerts)")')
        self.assertEqual(violations(self.release, fleet, ROOT),
                         [f"{SIGN_STEP!r} gives Contents/Frameworks/Agent Harbor Helper (Alerts).app no scoped entitlements file"])


if __name__ == "__main__":
    unittest.main()
