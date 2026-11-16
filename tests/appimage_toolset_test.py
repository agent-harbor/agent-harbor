#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The AppImage toolset check, beforePack's refusals and the post-build check.

specs/Agent-Harbor-GUI.md § "Our own AppImage runtime (design D)", Tests,
"Toolset check"; specs/Packaging.md § "The AppImage runtime and the
electron-builder toolset".

Everything runs against the real Nix-built toolset (``--toolset``, from
``nix build .#appimage-toolset``), the real stock runtime of electron-builder's
``appimage@1.0.3`` asset (``--stock-asset``, the tarball the toolset is built
from), the real ``scripts/appimage-toolset.py`` and the real
``electron-app/build-resources/appimage-toolset.cjs`` that beforePack.cjs
calls, under the real ``node``. The negative cases are copies of the toolset
with one property broken (a changed byte, a non-zero reserved section, a
dynamically linked executable in place of the runtime, the other
architecture's runtime), each with the manifest updated to match where the
point is to reach the ELF checks. Nothing is mocked.

beforePack.cjs itself is not called: it first runs check-build-outputs.mjs,
which needs a built Electron tree. It passes ``process.env``, the Arch value
and ``toolsets.appimage`` to ``checkAppImageToolset`` unchanged, and the real
build's log shows the line it prints ("AppImage runtime: ...").

Each run writes its log under ``.result/test-logs/appimage-toolset.*.log``.
"""

from __future__ import annotations

import argparse
import hashlib
import importlib.util
import json
import os
import shutil
import subprocess
import sys
import tarfile
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
SCRIPT = ROOT / "scripts/appimage-toolset.py"
CHECK_MODULE = ROOT / "electron-app/build-resources/appimage-toolset.cjs"
LOG_DIR = Path(os.environ.get("AH_TEST_LOG_DIR", ROOT / ".result/test-logs"))
ARCH_VALUES = {"x64": 1, "arm64": 3}

spec = importlib.util.spec_from_file_location("appimage_toolset", SCRIPT)
toolset_lib = importlib.util.module_from_spec(spec)
assert spec.loader is not None
sys.modules["appimage_toolset"] = toolset_lib
spec.loader.exec_module(toolset_lib)

TOOLSET: Path
STOCK_ASSET: Path
LOG = None


def log(text: str) -> None:
    assert LOG is not None
    LOG.write(text + "\n")
    LOG.flush()


class ToolsetTest(unittest.TestCase):
    def setUp(self) -> None:
        self.work = Path(tempfile.mkdtemp(prefix="appimage-toolset-test-"))
        self.addCleanup(shutil.rmtree, self.work, True)

    # -- helpers -----------------------------------------------------------

    def copy_toolset(self) -> Path:
        """A writable copy (symlinks to mksquashfs and the validator kept)."""
        copy = self.work / "toolset"
        shutil.copytree(TOOLSET, copy, symlinks=True)
        for directory, _, files in os.walk(copy):
            os.chmod(directory, 0o755)
            for name in files:
                path = Path(directory) / name
                if not path.is_symlink():
                    path.chmod(0o755)
        return copy

    def rewrite_runtime(self, toolset: Path, arch: str, data: bytes) -> None:
        runtime = toolset / "runtimes" / f"runtime-{arch}"
        runtime.write_bytes(data)
        manifest_path = toolset / "agent-harbor-toolset.json"
        manifest = json.loads(manifest_path.read_text())
        manifest["runtimes"][arch] = {"sha256": hashlib.sha256(data).hexdigest(), "size": len(data)}
        manifest_path.write_text(json.dumps(manifest))

    def section_offset(self, data: bytes, name: str) -> int:
        return toolset_lib.parse_elf(data).sections[name].offset

    def assert_refused(self, toolset: Path, *fragments: str) -> None:
        with self.assertRaises(toolset_lib.ToolsetError) as caught:
            toolset_lib.verify_toolset(toolset)
        message = str(caught.exception)
        log(f"{self.id()}: refused: {message}")
        for fragment in fragments:
            self.assertIn(fragment, message)

    def stock_runtime(self, arch: str) -> bytes:
        with tarfile.open(STOCK_ASSET) as archive:
            member = archive.extractfile(f"./runtimes/runtime-{arch}")
            assert member is not None
            return member.read()

    def squashfs(self) -> bytes:
        content = self.work / "AppDir"
        content.mkdir(exist_ok=True)
        (content / "AppRun").write_text("#!/bin/sh\n")
        image = self.work / "payload.squashfs"
        subprocess.run([str(TOOLSET / "mksquashfs"), str(content), str(image), "-noappend", "-quiet",
                        "-comp", "gzip"], check=True, stdout=subprocess.DEVNULL)
        return image.read_bytes()

    def run_check_module(self, env: dict[str, str], arch: str = "x64", appimage: str | None = "1.0.3"):
        script = (
            "const {checkAppImageToolset} = require(process.argv[1]);"
            "try { const r = checkAppImageToolset({env: JSON.parse(process.argv[2]), arch: Number(process.argv[3]),"
            " appimageToolset: JSON.parse(process.argv[4])}); console.log(JSON.stringify(r)); }"
            " catch (e) { console.error(e.message); process.exit(1); }"
        )
        result = subprocess.run(
            ["node", "-e", script, str(CHECK_MODULE), json.dumps(env), str(ARCH_VALUES[arch]), json.dumps(appimage)],
            capture_output=True,
            text=True,
            check=False,
        )
        log(f"{self.id()}: beforePack check exit {result.returncode}: {result.stdout}{result.stderr}")
        return result

    # -- the toolset -------------------------------------------------------

    def test_the_nix_toolset_meets_the_contract(self) -> None:
        manifest = toolset_lib.verify_toolset(TOOLSET, run_version=True)
        self.assertEqual(manifest["electronBuilderToolset"], "1.0.3")
        self.assertEqual(manifest["appimageAsset"]["sha256"], hashlib.sha256(STOCK_ASSET.read_bytes()).hexdigest())
        self.assertIn("/commit/" + manifest["runtimeSource"]["commit"], manifest["runtimeSource"]["commitUrl"])
        for arch in ("x64", "arm64"):
            # lib/<arch> is the asset's, unchanged.
            with tarfile.open(STOCK_ASSET) as archive:
                names = {Path(m.name).name for m in archive.getmembers() if m.name.startswith(f"./lib/{arch}/")}
            self.assertEqual(names - {""}, {p.name for p in (TOOLSET / "lib" / arch).iterdir()})

    def test_a_relative_toolset_path_is_refused(self) -> None:
        with self.assertRaises(toolset_lib.ToolsetError):
            toolset_lib.verify_toolset(Path(os.path.relpath(TOOLSET)))

    def test_a_runtime_that_differs_from_the_manifest_is_refused(self) -> None:
        toolset = self.copy_toolset()
        runtime = toolset / "runtimes/runtime-x64"
        data = bytearray(runtime.read_bytes())
        data[-1] ^= 0xFF
        runtime.write_bytes(bytes(data))
        self.assert_refused(toolset, "runtime-x64: SHA-256 does not match the manifest")

    def test_a_filled_reserved_section_is_refused(self) -> None:
        toolset = self.copy_toolset()
        data = bytearray((toolset / "runtimes/runtime-x64").read_bytes())
        data[self.section_offset(bytes(data), ".upd_info")] = 0x7A
        self.rewrite_runtime(toolset, "x64", bytes(data))
        self.assert_refused(toolset, ".upd_info is not zero-filled")

    def test_a_runtime_without_the_magic_bytes_is_refused(self) -> None:
        toolset = self.copy_toolset()
        data = bytearray((toolset / "runtimes/runtime-arm64").read_bytes())
        data[8:11] = b"\0\0\0"
        self.rewrite_runtime(toolset, "arm64", bytes(data))
        self.assert_refused(toolset, "no AI\\x02 at offset 8")

    def test_a_dynamically_linked_executable_is_refused(self) -> None:
        toolset = self.copy_toolset()
        dynamic = Path(shutil.which("python3") or sys.executable).resolve().read_bytes()
        self.rewrite_runtime(toolset, "x64", dynamic)
        self.assert_refused(toolset, "has PT_INTERP", "has DT_NEEDED")

    def test_the_other_architectures_runtime_is_refused(self) -> None:
        toolset = self.copy_toolset()
        self.rewrite_runtime(toolset, "x64", (toolset / "runtimes/runtime-arm64").read_bytes())
        self.assert_refused(toolset, "runtime-x64: ELF machine 183, expected 62")

    def test_the_stock_runtime_is_refused_as_ours(self) -> None:
        toolset = self.copy_toolset()
        self.rewrite_runtime(toolset, "x64", self.stock_runtime("x64"))
        self.assert_refused(toolset, "does not carry the version")

    # -- beforePack's check ------------------------------------------------

    def test_before_pack_accepts_the_toolset_for_both_architectures(self) -> None:
        for arch in ("x64", "arm64"):
            with self.subTest(arch=arch):
                result = self.run_check_module({"APPIMAGE_TOOLS_PATH": str(TOOLSET)}, arch)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(json.loads(result.stdout)["runtime"], str(TOOLSET / "runtimes" / f"runtime-{arch}"))

    def test_before_pack_refuses_an_unset_toolset(self) -> None:
        for env in ({}, {"APPIMAGE_TOOLS_PATH": ""}, {"APPIMAGE_TOOLS_PATH": "  "}):
            with self.subTest(env=env):
                result = self.run_check_module(env)
                self.assertEqual(result.returncode, 1)
                self.assertIn("APPIMAGE_TOOLS_PATH is unset", result.stderr)

    def test_before_pack_refuses_a_relative_toolset(self) -> None:
        result = self.run_check_module({"APPIMAGE_TOOLS_PATH": os.path.relpath(TOOLSET)})
        self.assertEqual(result.returncode, 1)
        self.assertIn("must be an absolute path", result.stderr)

    def test_before_pack_refuses_a_runtime_that_differs_from_the_manifest(self) -> None:
        toolset = self.copy_toolset()
        (toolset / "runtimes/runtime-x64").write_bytes(self.stock_runtime("x64"))
        result = self.run_check_module({"APPIMAGE_TOOLS_PATH": str(toolset)})
        self.assertEqual(result.returncode, 1)
        self.assertIn("does not match the toolset manifest", result.stderr)

    def test_before_pack_refuses_a_directory_that_is_not_our_toolset(self) -> None:
        stock = self.work / "stock"
        stock.mkdir()
        with tarfile.open(STOCK_ASSET) as archive:
            archive.extractall(stock, filter="data")
        result = self.run_check_module({"APPIMAGE_TOOLS_PATH": str(stock)})
        self.assertEqual(result.returncode, 1)
        self.assertIn("is not our toolset", result.stderr)

    def test_before_pack_refuses_another_toolset_layout(self) -> None:
        for appimage in (None, "0.0.0", "1.0.2"):
            with self.subTest(appimage=appimage):
                result = self.run_check_module({"APPIMAGE_TOOLS_PATH": str(TOOLSET)}, appimage=appimage)
                self.assertEqual(result.returncode, 1)
                self.assertIn('toolsets.appimage to "1.0.3"', result.stderr)

    # -- the post-build check ----------------------------------------------

    def test_an_image_built_with_our_runtime_passes(self) -> None:
        image = self.work / "ours.AppImage"
        image.write_bytes((TOOLSET / "runtimes/runtime-x64").read_bytes() + self.squashfs())
        toolset_lib.verify_image(image, TOOLSET, "x64")

    def test_an_image_built_with_the_stock_runtime_is_refused(self) -> None:
        image = self.work / "stock.AppImage"
        image.write_bytes(self.stock_runtime("x64") + self.squashfs())
        with self.assertRaises(toolset_lib.ToolsetError) as caught:
            toolset_lib.verify_image(image, TOOLSET, "x64")
        self.assertIn("built with another runtime", str(caught.exception))
        result = subprocess.run([sys.executable, "-I", str(SCRIPT), "verify-image", str(image),
                                 "--toolset", str(TOOLSET), "--arch", "x64"], capture_output=True, text=True)
        self.assertEqual(result.returncode, 1)

    def test_an_image_without_a_squashfs_after_the_runtime_is_refused(self) -> None:
        image = self.work / "truncated.AppImage"
        image.write_bytes((TOOLSET / "runtimes/runtime-x64").read_bytes() + b"\0" * 64)
        with self.assertRaises(toolset_lib.ToolsetError) as caught:
            toolset_lib.verify_image(image, TOOLSET, "x64")
        self.assertIn("no squashfs right after the runtime", str(caught.exception))

    def test_the_release_check_takes_each_architectures_image(self) -> None:
        release = self.work / "release"
        release.mkdir()
        payload = self.squashfs()
        (release / "Agent Harbor-1.2.3.AppImage").write_bytes(
            (TOOLSET / "runtimes/runtime-x64").read_bytes() + payload)
        (release / "Agent Harbor-1.2.3-arm64.AppImage").write_bytes(
            (TOOLSET / "runtimes/runtime-arm64").read_bytes() + payload)
        self.assertEqual([p.name for p in toolset_lib.verify_release(release, TOOLSET, "x64")],
                         ["Agent Harbor-1.2.3.AppImage"])
        self.assertEqual([p.name for p in toolset_lib.verify_release(release, TOOLSET, "arm64")],
                         ["Agent Harbor-1.2.3-arm64.AppImage"])
        (release / "Agent Harbor-1.2.3-arm64.AppImage").write_bytes(self.stock_runtime("arm64") + payload)
        with self.assertRaises(toolset_lib.ToolsetError):
            toolset_lib.verify_release(release, TOOLSET, "arm64")
        (release / "Agent Harbor-1.2.3.AppImage").unlink()
        with self.assertRaises(toolset_lib.ToolsetError) as caught:
            toolset_lib.verify_release(release, TOOLSET, "x64")
        self.assertIn("expected one x64 AppImage", str(caught.exception))


def main() -> int:
    global TOOLSET, STOCK_ASSET, LOG
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--toolset", type=Path, required=True)
    parser.add_argument("--stock-asset", type=Path, required=True)
    args = parser.parse_args()
    TOOLSET = args.toolset.resolve()
    STOCK_ASSET = args.stock_asset.resolve()
    LOG_DIR.mkdir(parents=True, exist_ok=True)
    with tempfile.NamedTemporaryFile(mode="w", prefix="appimage-toolset.", suffix=".log", dir=LOG_DIR,
                                     delete=False) as log_file:
        LOG = log_file
        result = unittest.TextTestRunner(stream=log_file, verbosity=2).run(
            unittest.defaultTestLoader.loadTestsFromTestCase(ToolsetTest))
    status = "passed" if result.wasSuccessful() else "FAILED"
    print(f"AppImage toolset: {status} ({result.testsRun} tests); log {log_file.name} "
          f"({Path(log_file.name).stat().st_size} bytes)")
    return 0 if result.wasSuccessful() else 1


if __name__ == "__main__":
    sys.exit(main())
