#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Tests for `scripts/check-macos-background-process.py`, the release check that
fails a macOS build whose `Agent Harbor.app` (or DMG) lacks the Background
Process bundle or its entitlements (BPP-M1 in
milestones/2026-11-02-Background-Process-Packaging.milestones.org).

Each test builds a small app layout on disk and runs the real script on it as
a subprocess. Nothing is mocked: `codesign` and `hdiutil` are Apple's own
tools, and the fixtures are signed with real ad-hoc signatures, so the
entitlement and `--verify --deep --strict` checks read real signatures. The
fixtures differ from a release build only in what does not matter to the
check:

* The executables are copies of `/usr/bin/true` rather than `ah-background`
  and Electron: the check looks at where the executable is, its mode and the
  bundle's signature, never at what the program does, and a real build is far
  too large for a unit test.
* The Background Process Info.plist is rendered from the real template,
  `crates/ah-background/macos/Info.plist.in`, and the good fixture is signed
  with the real `crates/ah-background/macos/entitlements.plist`, so a change
  to either that the check does not accept fails here first.
* The linkage tests rewrite the fixture's load commands with the real
  `install_name_tool`, or link a two-line C program with the real compiler,
  to reproduce what a wrongly built `ah-background` links.
* Signatures are ad hoc (`codesign --sign -`), because a test must never use
  a real signing identity; the check is the same for any identity.

The layout tests (missing bundle, missing or non-executable binary, wrong
bundle id) need no signature and run on any host. The signature and DMG
tests need macOS and are skipped elsewhere.

`StagingTests` covers the other half of a loadable ah-background in the DMG:
`scripts/stage-darwin-cli-binaries.sh` deleting the /nix/store LC_RPATH the
dev shell bakes into it.

Run with `python3 -m unittest scripts/test_check_macos_background_process.py`
from the repository root (`just test-check-macos-background-process`; the
prek hook `verify-macos-background-process-check` runs it too). Each test
writes its full output to a log file and prints the path only on failure.
"""

from __future__ import annotations

import plistlib
import re
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

SCRIPTS = Path(__file__).resolve().parent
REPO_ROOT = SCRIPTS.parent
SCRIPT = SCRIPTS / "check-macos-background-process.py"
BACKGROUND_SOURCES = REPO_ROOT / "crates/ah-background/macos"
INFO_TEMPLATE = BACKGROUND_SOURCES / "Info.plist.in"
ENTITLEMENTS = BACKGROUND_SOURCES / "entitlements.plist"
RELEASE_WORKFLOW = REPO_ROOT / ".github/workflows/release.yml"

BUNDLE_REL = Path("Contents/Library/LoginItems/Agent Harbor Background Process.app")
AUDIO_INPUT = "com.apple.security.device.audio-input"

ON_MACOS = sys.platform == "darwin" and Path("/usr/bin/codesign").exists()
NEEDS_MACOS = "needs Apple codesign/hdiutil (macOS only)"


def _executable_bytes() -> bytes:
    """A real Mach-O on macOS (so it can be signed); any bytes elsewhere."""
    true = Path("/usr/bin/true")
    if ON_MACOS and true.exists():
        return true.read_bytes()
    return b"#!/bin/sh\nexit 0\n"


class TestCase(unittest.TestCase):
    """Scratch directory, per-test log file, and fixture builders."""

    def setUp(self) -> None:
        self.tmp = Path(tempfile.mkdtemp(prefix=f"{self.id().rsplit('.', 1)[-1]}-"))
        self.log_path = self.tmp / "test.log"
        self.log = self.log_path.open("w")

    def _failed(self) -> bool:
        # Python 3.11+ reports a test-method failure to the result before
        # tearDown runs, so the result already lists this test if it failed.
        # Older versions (macOS's /usr/bin/python3 is 3.9) keep it in
        # _outcome.errors until after tearDown.
        result = getattr(self._outcome, "result", None)
        if result is not None and any(
            test is self for test, _ in result.failures + result.errors
        ):
            return True
        return any(exc_info is not None for _, exc_info in getattr(self._outcome, "errors", []))

    def tearDown(self) -> None:
        self.log.close()
        if self._failed():
            size = self.log_path.stat().st_size
            print(f"\n{self.id()} failed; log: {self.log_path} ({size} bytes)", file=sys.stderr)
            return
        shutil.rmtree(self.tmp, ignore_errors=True)

    # -- running tools -------------------------------------------------------

    def run_tool(self, args: list[str], check: bool = True) -> subprocess.CompletedProcess[str]:
        self.log.write(f"$ {' '.join(args)}\n")
        result = subprocess.run(args, capture_output=True, text=True, check=False)
        self.log.write(result.stdout + result.stderr + f"[exit {result.returncode}]\n")
        self.log.flush()
        if check:
            self.assertEqual(result.returncode, 0, f"{args[0]} failed; log: {self.log_path}")
        return result

    def run_check(self, *targets: Path) -> subprocess.CompletedProcess[str]:
        return self.run_tool([sys.executable, str(SCRIPT), *map(str, targets)], check=False)

    def assert_fails_with(self, result: subprocess.CompletedProcess[str], pattern: str) -> None:
        self.assertEqual(result.returncode, 1, f"expected exit 1; log: {self.log_path}")
        self.assertRegex(result.stderr, pattern, f"log: {self.log_path}")

    # -- fixtures ------------------------------------------------------------

    def make_app(
        self,
        *,
        with_bundle: bool = True,
        with_binary: bool = True,
        bundle_id: str | None = None,
        entitlements: Path | None = ENTITLEMENTS,
        relink: list[str] | None = None,
        binary_source: Path | None = None,
        sign: bool = False,
    ) -> Path:
        """Build `Agent Harbor.app` with its Background Process bundle.

        Every keyword argument breaks one thing the check looks at; the
        defaults give the layout a release build has.
        """
        app = self.tmp / "Agent Harbor.app"
        host_macos = app / "Contents/MacOS"
        host_macos.mkdir(parents=True)
        self.write_executable(host_macos / "Agent Harbor")
        with (app / "Contents/Info.plist").open("wb") as handle:
            plistlib.dump(
                {
                    "CFBundleIdentifier": "com.agentharbor.AgentHarbor",
                    "CFBundleExecutable": "Agent Harbor",
                    "CFBundleName": "Agent Harbor",
                    "CFBundlePackageType": "APPL",
                },
                handle,
            )
        if with_bundle:
            bundle = app / BUNDLE_REL
            (bundle / "Contents/MacOS").mkdir(parents=True)
            info = INFO_TEMPLATE.read_text().replace("@VERSION@", "0.0.0-test")
            (bundle / "Contents/Info.plist").write_text(info)
            if bundle_id is not None:
                info_path = bundle / "Contents/Info.plist"
                with info_path.open("rb") as handle:
                    data = plistlib.load(handle)
                data["CFBundleIdentifier"] = bundle_id
                with info_path.open("wb") as handle:
                    plistlib.dump(data, handle)
            (bundle / "Contents/PkgInfo").write_text("APPL????")
            if with_binary:
                self.write_executable(bundle / "Contents/MacOS/ah-background", binary_source)
                if relink:
                    # Rewrite its load commands with the real install_name_tool.
                    self.run_tool(
                        ["/usr/bin/install_name_tool", *relink, str(bundle / "Contents/MacOS/ah-background")]
                    )
        if sign:
            self.sign(app, entitlements)
        return app

    def write_executable(self, path: Path, source: Path | None = None) -> None:
        """Write a fixture executable that carries no signature of its own.

        `/usr/bin/true` is signed by Apple; left as is, an "unsigned" fixture
        would still have a readable signature.
        """
        path.write_bytes(source.read_bytes() if source else _executable_bytes())
        path.chmod(0o755)
        if ON_MACOS:
            self.run_tool(["/usr/bin/codesign", "--remove-signature", str(path)])

    def sign(self, app: Path, entitlements: Path | None) -> None:
        """Sign inside out, ad hoc: the nested bundle, then the host."""
        bundle = app / BUNDLE_REL
        if bundle.exists():
            args = ["/usr/bin/codesign", "--force", "--sign", "-", "--options", "runtime"]
            if entitlements is not None:
                args += ["--entitlements", str(entitlements)]
            self.run_tool(args + [str(bundle)])
        self.run_tool(["/usr/bin/codesign", "--force", "--sign", "-", str(app)])

    def write_entitlements(self, entries: dict) -> Path:
        path = self.tmp / "entitlements.plist"
        with path.open("wb") as handle:
            plistlib.dump(entries, handle)
        return path

    def make_dmg(self, app: Path) -> Path:
        """A UDZO image of `app`, made as release.yml's "Create DMG" step does."""
        dmg = self.tmp / "AgentHarbor-test.dmg"
        self.run_tool([
            "/usr/bin/hdiutil", "create", "-volname", "AgentHarbor", "-srcfolder", str(app),
            "-ov", "-format", "UDZO", str(dmg),
        ])
        return dmg


class LayoutTests(TestCase):
    """Failures the check finds without reading a signature (any host)."""

    def test_missing_bundle_fails(self) -> None:
        app = self.make_app(with_bundle=False)
        result = self.run_check(app)
        self.assert_fails_with(result, r"Background Process bundle missing: Contents/Library/LoginItems/Agent Harbor Background Process\.app not found")

    def test_missing_binary_fails(self) -> None:
        app = self.make_app(with_binary=False)
        result = self.run_check(app)
        self.assert_fails_with(result, r"Background Process executable missing: .*Contents/MacOS/ah-background")

    def test_non_executable_binary_fails(self) -> None:
        app = self.make_app()
        (app / BUNDLE_REL / "Contents/MacOS/ah-background").chmod(0o644)
        result = self.run_check(app)
        self.assert_fails_with(result, r"Background Process executable is not executable: ")

    def test_wrong_bundle_id_fails(self) -> None:
        app = self.make_app(bundle_id="com.agentharbor.AgentHarbor.Launcher")
        result = self.run_check(app)
        self.assert_fails_with(
            result,
            r"Background Process bundle id is 'com\.agentharbor\.AgentHarbor\.Launcher', "
            r"expected 'com\.agentharbor\.AgentHarbor\.BackgroundProcess'",
        )

    def test_unreadable_info_plist_fails(self) -> None:
        app = self.make_app()
        (app / BUNDLE_REL / "Contents/Info.plist").write_text("not a property list")
        result = self.run_check(app)
        self.assert_fails_with(result, r"Background Process Info\.plist unreadable")

    def test_missing_app_fails(self) -> None:
        result = self.run_check(self.tmp / "Nowhere.app")
        self.assert_fails_with(result, r"app bundle not found: .*Nowhere\.app")

    def test_layout_failure_skips_signature_checks(self) -> None:
        # An unsigned app with a layout defect reports only the layout defect:
        # the signature of a wrong layout would just add noise.
        app = self.make_app(with_binary=False)
        result = self.run_check(app)
        self.assert_fails_with(result, r"executable missing")
        self.assertNotIn("codesign", result.stderr)
        self.assertNotIn("entitlement", result.stderr)

    def test_usage_error_without_arguments(self) -> None:
        result = self.run_check()
        self.assertEqual(result.returncode, 2, f"log: {self.log_path}")
        self.assertIn("usage:", result.stderr)

    def test_template_has_the_checked_bundle_id(self) -> None:
        # The good fixtures below are built from the real template; this pins
        # the one value the check and the template must agree on.
        info = plistlib.loads(INFO_TEMPLATE.read_text().replace("@VERSION@", "0").encode())
        self.assertEqual(info["CFBundleIdentifier"], "com.agentharbor.AgentHarbor.BackgroundProcess")
        self.assertEqual(info["CFBundleExecutable"], "ah-background")


@unittest.skipUnless(ON_MACOS, NEEDS_MACOS)
class SignatureTests(TestCase):
    """The checks that read real (ad-hoc) code signatures."""

    def test_good_layout_passes(self) -> None:
        app = self.make_app(sign=True)
        result = self.run_check(app)
        self.assertEqual(result.returncode, 0, f"log: {self.log_path}")
        self.assertIn(f"entitlement {AUDIO_INPUT}", result.stdout)
        self.assertIn("ah-background links only system libraries", result.stdout)
        self.assertIn("codesign --verify --deep --strict Agent Harbor.app", result.stdout)

    def test_onnxruntime_dependency_fails(self) -> None:
        # The defect BPP-M1 found in the DMG build: ah-background built in one
        # cargo invocation with ah-cli linked @rpath/libonnxruntime.
        app = self.make_app(
            relink=["-change", "/usr/lib/libSystem.B.dylib", "@rpath/libonnxruntime.1.24.4.dylib"],
            sign=True,
        )
        result = self.run_check(app)
        self.assert_fails_with(
            result,
            r"ah-background links non-system libraries \['@rpath/libonnxruntime\.1\.24\.4\.dylib'\]",
        )

    def test_nix_store_rpath_fails(self) -> None:
        # /usr/bin/true has no header room for another load command, so this
        # fixture is linked by the real compiler with the rpath the dev shell's
        # RUSTFLAGS bake into a cargo build.
        store_lib = "/nix/store/ql0l5r4pah2jci1g9i5q4wygm3piq95w-onnxruntime-1.24.4/lib"
        compiled = self.tmp / "with-rpath"
        self.run_tool([
            "/usr/bin/cc", "-x", "c", "-o", str(compiled), f"-Wl,-rpath,{store_lib}",
            str(self._main_source()),
        ])
        app = self.make_app(binary_source=compiled, sign=True)
        result = self.run_check(app)
        self.assert_fails_with(result, rf"ah-background has LC_RPATH entries into /nix/store \['{re.escape(store_lib)}'\]")

    def _main_source(self) -> Path:
        source = self.tmp / "main.c"
        source.write_text("int main(void) { return 0; }\n")
        return source

    def test_missing_entitlement_fails(self) -> None:
        app = self.make_app(entitlements=None, sign=True)
        result = self.run_check(app)
        self.assert_fails_with(result, rf"Background Process signature lacks entitlement {re.escape(AUDIO_INPUT)} \(signed entitlements: none\)")

    def test_other_entitlements_only_fails(self) -> None:
        # The host's entitlements on the nested bundle (what a re-sign that
        # does not scope entitlements per bundle would give it) are not enough.
        other = self.write_entitlements({"com.apple.security.cs.allow-jit": True})
        app = self.make_app(entitlements=other, sign=True)
        result = self.run_check(app)
        self.assert_fails_with(result, rf"lacks entitlement {re.escape(AUDIO_INPUT)} \(signed entitlements: \['com\.apple\.security\.cs\.allow-jit'\]\)")

    def test_false_entitlement_fails(self) -> None:
        denied = self.write_entitlements({AUDIO_INPUT: False})
        app = self.make_app(entitlements=denied, sign=True)
        result = self.run_check(app)
        self.assert_fails_with(result, rf"lacks entitlement {re.escape(AUDIO_INPUT)}")

    def test_unsigned_bundle_fails(self) -> None:
        app = self.make_app()
        result = self.run_check(app)
        self.assert_fails_with(result, r"cannot read the Background Process signature \(.*not signed")

    def test_modified_bundle_fails_verification(self) -> None:
        # A file added to the nested bundle after signing breaks its sealed
        # resources, so its signature (and the host's) no longer verifies.
        app = self.make_app(sign=True)
        resources = app / BUNDLE_REL / "Contents/Resources"
        resources.mkdir()
        (resources / "added-after-signing.txt").write_text("tampered\n")
        result = self.run_check(app)
        self.assert_fails_with(result, r"codesign --verify --deep --strict failed \(.*\): .*Agent Harbor Background Process\.app")

    def test_good_dmg_passes(self) -> None:
        dmg = self.make_dmg(self.make_app(sign=True))
        result = self.run_check(dmg)
        self.assertEqual(result.returncode, 0, f"log: {self.log_path}")
        self.assertIn("Agent Harbor.app found in the image", result.stdout)
        self.assertIn(f"entitlement {AUDIO_INPUT}", result.stdout)

    def test_dmg_without_bundle_fails(self) -> None:
        dmg = self.make_dmg(self.make_app(with_bundle=False, sign=True))
        result = self.run_check(dmg)
        self.assert_fails_with(result, r"FAILED: .*\.dmg[\s\S]*Background Process bundle missing")

    def test_each_target_is_reported(self) -> None:
        good = self.make_app(sign=True)
        bad_dir = self.tmp / "bad"
        bad_dir.mkdir()
        bad = bad_dir / "Agent Harbor.app"
        shutil.copytree(good, bad, symlinks=True)
        shutil.rmtree(bad / BUNDLE_REL)
        result = self.run_check(good, bad)
        self.assert_fails_with(result, r"FAILED: .*bad/Agent Harbor\.app")
        self.assertIn(f"OK: {good}", result.stdout)


@unittest.skipUnless(ON_MACOS, NEEDS_MACOS)
class StagingTests(TestCase):
    """`stage-darwin-cli-binaries.sh` leaves ah-background loadable off Nix.

    The dev shell's RUSTFLAGS give every binary an LC_RPATH into the Nix
    onnxruntime (nix/devshell.nix). ah-background, built on its own, loads
    nothing through @rpath, so staging deletes that rpath; `ah` does load
    ONNX Runtime through @rpath and keeps its rpath for afterPack.cjs to
    replace. The binaries are compiled here by the real compiler with exactly
    those load commands, and the staging script runs unmodified from a copy of
    the scripts directory, so it writes its staging tree under the scratch
    directory instead of the repository's target/.
    """

    TRIPLE = "aarch64-apple-darwin"
    STORE_LIB = "/nix/store/ql0l5r4pah2jci1g9i5q4wygm3piq95w-onnxruntime-1.24.4/lib"

    def _compile(self, output: Path, *extra: str) -> None:
        source = self.tmp / "main.c"
        source.write_text("int main(void) { return 0; }\n")
        self.run_tool(["/usr/bin/cc", "-x", "c", "-o", str(output), *extra, str(source)])

    def _rpaths(self, binary: Path) -> list[str]:
        output = self.run_tool(["/usr/bin/otool", "-l", str(binary)]).stdout.splitlines()
        return [
            line.split()[1]
            for index, line in enumerate(output)
            if line.strip().startswith("path ") and "LC_RPATH" in "".join(output[max(0, index - 2):index])
        ]

    def test_staging_drops_unused_store_rpath_only(self) -> None:
        repo = self.tmp / "repo"
        shutil.copytree(SCRIPTS, repo / "scripts", ignore=shutil.ignore_patterns("__pycache__"))
        cargo_out = self.tmp / "cargo-target" / self.TRIPLE / "release"
        cargo_out.mkdir(parents=True)

        # A stand-in ONNX Runtime with the install name the real one has.
        dylib_source = self.tmp / "ort.c"
        dylib_source.write_text("int ort_marker(void) { return 1; }\n")
        self.run_tool([
            "/usr/bin/cc", "-dynamiclib", "-o", str(cargo_out / "libonnxruntime.1.24.4.dylib"),
            "-install_name", "@rpath/libonnxruntime.1.24.4.dylib", str(dylib_source),
        ])
        rpath = f"-Wl,-rpath,{self.STORE_LIB}"
        uses_ort = ["-L", str(cargo_out), "-lonnxruntime.1.24.4", rpath]
        self._compile(cargo_out / "ah", *uses_ort)
        for name in ("ah-background", "ah-fs-snapshots-daemon", "llm-api-proxy"):
            self._compile(cargo_out / name, rpath)

        env_args = ["env", f"CARGO_TARGET_DIR={self.tmp / 'cargo-target'}"]
        self.run_tool([*env_args, "bash", str(repo / "scripts/stage-darwin-cli-binaries.sh"), self.TRIPLE])

        staged = repo / "target" / self.TRIPLE / "release"
        self.assertEqual(self._rpaths(staged / "ah-background"), [], f"log: {self.log_path}")
        self.assertEqual(self._rpaths(staged / "ah"), [self.STORE_LIB], f"log: {self.log_path}")
        # The rewritten binary is re-signed, so it still verifies.
        self.run_tool(["/usr/bin/codesign", "--verify", "--strict", str(staged / "ah-background")])
        # And the release check's linkage test accepts it.
        app = self.make_app(binary_source=staged / "ah-background", sign=True)
        result = self.run_check(app)
        self.assertEqual(result.returncode, 0, f"log: {self.log_path}")


class ReleaseWorkflowTests(TestCase):
    """release.yml runs the check after the final re-sign and on the DMG."""

    @staticmethod
    def _step_lines() -> list[tuple[int, str]]:
        steps = []
        for number, line in enumerate(RELEASE_WORKFLOW.read_text().splitlines()):
            match = re.match(r"\s*- name: (.+)$", line)
            if match:
                steps.append((number, match.group(1).strip()))
        return steps

    def _index(self, name: str) -> int:
        names = [step for _, step in self._step_lines()]
        self.assertIn(name, names, f"release.yml has no step {name!r}")
        return names.index(name)

    def _run_block(self, name: str) -> str:
        steps = self._step_lines()
        index = self._index(name)
        start = steps[index][0]
        end = steps[index + 1][0] if index + 1 < len(steps) else None
        return "\n".join(RELEASE_WORKFLOW.read_text().splitlines()[start:end])

    def test_app_is_checked_after_the_re_sign(self) -> None:
        check = self._index("Check Background Process bundle (app)")
        # The checks run once the signing key is gone. A new step before them has
        # to be judged here: it must not change the signed app.
        steps = [step for _, step in self._step_lines()]
        self.assertEqual(
            steps[self._index("Sign App Bundle") + 1 : check],
            ["Create DMG", "Remove the signing credentials", "Check that no signing key is on the runner after signing"],
        )
        self.assertIn("scripts/check-macos-background-process.py", self._run_block("Check Background Process bundle (app)"))

    def test_dmg_is_checked_after_it_is_made(self) -> None:
        check = self._index("Check Background Process bundle (DMG)")
        self.assertLess(self._index("Create DMG"), check)
        self.assertLess(check, self._index("Notarize"))
        self.assertLess(check, self._index("Upload macOS artifact"))
        for _, step in self._step_lines()[self._index("Create DMG") + 1 : check]:
            self.assertNotRegex(self._run_block(step), r"rcodesign sign|codesign .*--sign|hdiutil (create|convert)", step)
        block = self._run_block("Check Background Process bundle (DMG)")
        self.assertIn("scripts/check-macos-background-process.py", block)
        self.assertIn("DMG_FILENAME", block)

    def test_re_sign_gives_the_bundle_its_entitlements(self) -> None:
        block = self._run_block("Sign App Bundle")
        self.assertIn(
            '--entitlements-xml-file "Contents/Library/LoginItems/Agent Harbor Background Process.app:'
            'crates/ah-background/macos/entitlements.plist"',
            block,
        )


if __name__ == "__main__":
    unittest.main()
