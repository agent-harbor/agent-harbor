#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""The released macOS app claims no restricted entitlement it has no profile for.

An entitlement under `com.apple.developer.` is restricted, and so are
`keychain-access-groups` and `com.apple.application-identifier`: with Developer ID,
macOS (AMFI) launches a program that claims one only when a provisioning
profile embedded in its bundle authorizes it. Otherwise the program is
refused at launch ("Restricted entitlements not validated ... No matching
profile found", docs/contributors/how-to-set-up-code-signing-for-fskit-development.md).
Notarization, stapling, `codesign --verify` and `spctl` all accept such an
app, so the release job passes and the shipped app does not start.

`.github/workflows/release.yml` (job `build-macos`, step "Sign App Bundle")
signs the app with rcodesign: one unscoped `--entitlements-xml-file` for the
main program and scoped ones (`<bundle path>:<file>`) for nested bundles and
programs. This file reads that step and every entitlements file it names,
and fails when one of them claims a restricted entitlement while the job
embeds no profile for that bundle. A nested program the step re-signs without
a scoped file is not seen here.

The FSKit extension is the one exception: it needs `fskit.fsmodule`, and
without its profile it does not load while the app still starts (the release
then falls back to the interpose backend). Embedding both profiles is a
separate release requirement
(docs/contributors/how-to-set-up-production-code-signing.md, Step 6).

A job "embeds a profile" here when it says so in its text: electron-builder's
afterPack embeds both unless the build step sets SKIP_CODESIGN=1, and a step
that copies a profile to `<bundle>/Contents/embedded.provisionprofile` embeds
that one. Whether the embedded profile authorizes the entitlement is
checked on the built app, not here.

The checks are re-run on mutated copies (a restricted entitlement added to
the main program's file or to a nested program's, the main program pointed at
the extension's file, the signing flag renamed); each must be rejected. The
negative controls (the same added entitlement with a host-app profile
embedded) must be accepted, so the check is not a blanket refusal.

Run: `python3 tests/macos_release_entitlements_contract_test.py` (standard
library only, any host).
"""

from __future__ import annotations

import plistlib
import re
import shutil
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
RELEASE = ".github/workflows/release.yml"
JOB = "build-macos"
SIGN_STEP = "Sign App Bundle"
BUILD_STEP = "Build Electron App"
MAIN_ENTITLEMENTS = "electron-app/build-resources/entitlements.mac.plist"
RESTRICTED_PREFIX = "com.apple.developer."
# Restricted without that prefix (TN3125): they too need an authorizing profile.
RESTRICTED_KEYS = {"keychain-access-groups", "com.apple.application-identifier"}
EXTENSION_BUNDLE = "AgentHarborFSKitExtension.appex"
PROFILE_NAME = "Contents/embedded.provisionprofile"


def job_text(release: str, job: str = JOB) -> str:
    """The text of one job of a workflow: from its key to the next job's key."""
    start = re.search(rf"^  {re.escape(job)}:\n", release, re.M)
    if not start:
        return ""
    end = re.search(r"^  [A-Za-z0-9_-]+:\n", release[start.end() :], re.M)
    return release[start.end() : start.end() + end.start()] if end else release[start.end() :]


def steps_of(job: str) -> dict[str, str]:
    """Each step's text by its name (a step is `      - name: ...` up to the next one)."""
    parts = re.split(r"^      - name: ", job, flags=re.M)[1:]
    steps: dict[str, str] = {}
    for part in parts:
        name, _, body = part.partition("\n")
        steps[name.strip().strip("'\"")] = body
    return steps


def code_of(text: str) -> str:
    """The text without its comment lines, so a comment never counts as code."""
    return "\n".join(line for line in text.splitlines() if not line.lstrip().startswith("#"))


def signing_targets(sign_step: str) -> list[tuple[str, str]]:
    """(bundle-relative path, entitlements file) for each --entitlements-xml-file; '' is the main program."""
    # The step scopes the extension by "${EXTENSION_REL}", the found .appex's
    # path below the app; it is resolved only when the step defines it so.
    extension_rel = None
    if re.search(r'^\s*EXTENSION_REL="\$\{EXTENSION_BUNDLE#"\$APP"/\}"', sign_step, re.M):
        extension_rel = "Contents/Extensions/" + EXTENSION_BUNDLE
    targets = []
    for quoted, bare in re.findall(r'--entitlements-xml-file[= ]+(?:"([^"]+)"|([^\s"\\]+))', code_of(sign_step)):
        value = quoted or bare
        rel, sep, path = value.rpartition(":")
        if rel == "${EXTENSION_REL}" and extension_rel:
            rel = extension_rel
        targets.append((rel if sep else "", path))
    return targets


def profile_embedded(job: str, steps: dict[str, str], rel: str) -> bool:
    job = code_of(job)
    build = code_of(steps.get(BUILD_STEP, ""))
    if not re.search(r"^\s*SKIP_CODESIGN:\s*['\"]?1['\"]?\s*$", build, re.M):
        return True  # afterPack embeds the host app's and the extension's profiles
    if rel == "":
        # A host-app profile copied to the app's own Contents/, not a nested bundle's.
        return bool(re.search(r'\$\{?APP\}?"?/' + re.escape(PROFILE_NAME), job))
    return (rel + "/" + PROFILE_NAME) in job or (rel.split("/")[-1] + "/" + PROFILE_NAME) in job


def restricted_keys(path: Path) -> list[str]:
    with path.open("rb") as f:
        entitlements = plistlib.load(f)
    return sorted(k for k in entitlements if k.startswith(RESTRICTED_PREFIX) or k in RESTRICTED_KEYS)


def violations(release: str, root: Path) -> list[str]:
    found: list[str] = []
    job = job_text(release)
    if not job:
        return [f"{RELEASE} has no job {JOB}"]
    steps = steps_of(job)
    if SIGN_STEP not in steps:
        return [f"{JOB} has no step {SIGN_STEP!r}"]
    targets = signing_targets(steps[SIGN_STEP])
    flags = len(re.findall(r"--entitlements-xml-file", code_of(steps[SIGN_STEP])))
    if flags != len(targets):
        return [f"{SIGN_STEP!r} has {flags} --entitlements-xml-file flags but {len(targets)} were read"]
    main = [path for rel, path in targets if rel == ""]
    if len(main) != 1:
        return [f"{SIGN_STEP!r} names {len(main)} unscoped entitlements files, expected 1 (the main program's)"]
    for rel, path in targets:
        what = "the main program" if rel == "" else rel
        file = root / path
        if not file.is_file():
            found.append(f"{what}: entitlements file {path} does not exist")
            continue
        if rel.endswith(EXTENSION_BUNDLE):
            continue
        keys = restricted_keys(file)
        if keys and not profile_embedded(job, steps, rel):
            found.append(f"{what} is signed with {path}, which claims {', '.join(keys)}, and {JOB} embeds no profile for it")
    return found


def mutate(text: str, old: str, new: str) -> str:
    assert old in text, f"mutation anchor not found: {old!r}"
    return text.replace(old, new, 1)


def add_entitlement(path: Path, key: str) -> None:
    with path.open("rb") as f:
        entitlements = plistlib.load(f)
    entitlements[key] = True
    with path.open("wb") as f:
        plistlib.dump(entitlements, f)


class ReleaseEntitlementsContractTests(unittest.TestCase):
    def setUp(self) -> None:
        self.release = (ROOT / RELEASE).read_text()
        self.tmp = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, self.tmp)

    def copy_root(self) -> Path:
        """A copy of every entitlements file the sign step names, at its repository path."""
        root = self.tmp / "root"
        steps = steps_of(job_text(self.release))
        for _, path in signing_targets(steps[SIGN_STEP]):
            dest = root / path
            dest.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(ROOT / path, dest)
        return root

    def test_release_conforms(self) -> None:
        self.assertEqual(violations(self.release, ROOT), [])

    def test_the_step_is_read(self) -> None:
        # Anti-vacuity: the parser sees the main program's file, the extension's
        # and the nested programs', so a pass is about those files.
        targets = signing_targets(steps_of(job_text(self.release))[SIGN_STEP])
        self.assertIn(("", MAIN_ENTITLEMENTS), targets)
        self.assertTrue(any(rel.endswith(EXTENSION_BUNDLE) for rel, _ in targets), targets)
        self.assertGreaterEqual(len([rel for rel, _ in targets if rel and not rel.endswith(EXTENSION_BUNDLE)]), 1, targets)
        self.assertTrue(re.search(r"^\s*SKIP_CODESIGN:\s*1\s*$", steps_of(job_text(self.release))[BUILD_STEP], re.M),
                        "the build step no longer sets SKIP_CODESIGN=1: revisit how profiles are embedded")

    def test_main_program_claims_no_restricted_entitlement(self) -> None:
        self.assertEqual(restricted_keys(ROOT / MAIN_ENTITLEMENTS), [])

    def test_each_mutation_is_rejected(self) -> None:
        nested = next(path for rel, path in signing_targets(steps_of(job_text(self.release))[SIGN_STEP])
                      if rel and not rel.endswith(EXTENSION_BUNDLE))
        for label, key, path in [
            ("main program: system-extension.install", "com.apple.developer.system-extension.install", MAIN_ENTITLEMENTS),
            ("main program: fskit.fsmodule", "com.apple.developer.fskit.fsmodule", MAIN_ENTITLEMENTS),
            ("nested program: a restricted key", "com.apple.developer.networking.networkextension", nested),
            ("main program: keychain-access-groups", "keychain-access-groups", MAIN_ENTITLEMENTS),
        ]:
            with self.subTest(mutation=label):
                root = self.copy_root()
                add_entitlement(root / path, key)
                self.assertNotEqual(violations(self.release, root), [], f"mutation {label!r} was accepted")
        ext = "adapters/macos/xcode/AgentHarborFSKitExtension/AgentHarborFSKitExtension/AgentHarborFSKitExtension.entitlements"
        for label, mutated in {
            "main program signed with the extension's file": mutate(
                self.release, f'--entitlements-xml-file "{MAIN_ENTITLEMENTS}"', f'--entitlements-xml-file "{ext}"'),
            "signing flag renamed": self.release.replace("--entitlements-xml-file", "--entitlements-file"),
            "step renamed": mutate(self.release, f"      - name: {SIGN_STEP}\n", "      - name: Sign\n"),
            "a single-quoted value (read as a file that does not exist)": mutate(
                self.release, f'--entitlements-xml-file "{MAIN_ENTITLEMENTS}"', f"--entitlements-xml-file '{MAIN_ENTITLEMENTS}'"),
        }.items():
            with self.subTest(mutation=label):
                self.assertNotEqual(mutated, self.release)
                self.assertNotEqual(violations(mutated, ROOT), [], f"mutation {label!r} was accepted")

    def test_a_comment_does_not_embed_a_profile(self) -> None:
        sign = f"      - name: {SIGN_STEP}\n"
        release = mutate(self.release, sign, sign + '        # cp "$PROFILE_APP_PATH" "$APP/' + PROFILE_NAME + '"\n')
        root = self.copy_root()
        add_entitlement(root / MAIN_ENTITLEMENTS, "com.apple.developer.system-extension.install")
        self.assertNotEqual(violations(release, root), [])

    def test_negative_controls_are_accepted(self) -> None:
        # The same added entitlement is fine once the job embeds the host app's profile.
        sign = f"      - name: {SIGN_STEP}\n"
        for label, release in {
            "host-app profile copied into the app": mutate(
                self.release, sign,
                '      - name: Embed the host app profile\n        run: cp "$PROFILE_APP_PATH" "$APP/' + PROFILE_NAME + '"\n' + sign),
            "afterPack embeds (no SKIP_CODESIGN)": re.sub(r"^\s*SKIP_CODESIGN:\s*1\s*\n", "", self.release, count=1, flags=re.M),
        }.items():
            with self.subTest(control=label):
                self.assertNotEqual(release, self.release)
                root = self.copy_root()
                add_entitlement(root / MAIN_ENTITLEMENTS, "com.apple.developer.system-extension.install")
                self.assertEqual(violations(release, root), [])


if __name__ == "__main__":
    unittest.main()
