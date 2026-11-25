#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Tests for the scripts that build `Agent Harbor.app` in Nix (nix/macos-app.nix).

Two scripts are covered, and both normally run only inside a macOS Nix build:

* `assemble-macos-app.py`, which rebrands an upstream Electron.app the way
  electron-builder does, and
* `bundle-macos-dylib-closure.sh`, which makes the bundled CLI relocatable.

Why fakes are used (the repository asks for every mock to be justified):

* The assembly tests run against a synthetic Electron.app. The real one is a
  ~110 MB download whose layout (helper apps, framework symlinks, Info.plist
  keys) is what matters here, and the fixture reproduces exactly that layout.
  The script only moves files and edits property lists with `plistlib`, so a
  fixture exercises the same code paths as the real archive.
* The same-build CLI tests compute the cdhash of synthetic Mach-O files built
  byte by byte below, because no Apple-signed binary exists on a Linux host
  and the code under test is a parser of the signature layout, which the
  synthetic files reproduce field for field. One test cross-checks the
  parser against `rcodesign`, an independent implementation of Apple code
  signing, on a file `rcodesign` itself signed; it is skipped when
  `rcodesign` is not on PATH, unless AH_REQUIRE_RCODESIGN=1 (set by the
  `macos-app-scripts` flake check) makes that a failure.
* The closure tests replace `otool`, `install_name_tool` and `file` with a
  small stub that models Mach-O load commands (dependencies, install name,
  LC_RPATH) in JSON files. The real tools exist only on macOS, and the logic
  under test is the walk over those load commands — resolving `@rpath`,
  copying to a fixpoint, rewriting references — which the stub models
  faithfully. A test cannot create files under the real /nix/store, so
  `NIX_STORE` points the scripts at a scratch store directory.

Run with `python3 -m unittest scripts.test_assemble_macos_app` from the
repository root, or through the `macos-app-scripts` flake check. Each test
writes its full output to a log file and prints the path only on failure.
"""

from __future__ import annotations

import importlib.util
import json
import os
import plistlib
import hashlib
import re
import shutil
import stat
import struct
import subprocess
import sys
import tempfile
import textwrap
import unittest
from pathlib import Path

SCRIPTS = Path(__file__).resolve().parent
ASSEMBLE_PATH = SCRIPTS / "assemble-macos-app.py"
CLOSURE_SCRIPT = SCRIPTS / "bundle-macos-dylib-closure.sh"

SPEC = importlib.util.spec_from_file_location("assemble_macos_app", ASSEMBLE_PATH)
assert SPEC is not None and SPEC.loader is not None
assemble_macos_app = importlib.util.module_from_spec(SPEC)
sys.modules["assemble_macos_app"] = assemble_macos_app
SPEC.loader.exec_module(assemble_macos_app)

HELPER_SUFFIXES = ["", " (GPU)", " (Plugin)", " (Renderer)"]


def _write_plist(path: Path, data: dict) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    with path.open("wb") as handle:
        plistlib.dump(data, handle)


def _read_plist(path: Path) -> dict:
    with path.open("rb") as handle:
        return plistlib.load(handle)


def _make_read_only(root: Path) -> None:
    """Mimic a Nix store path: nothing in it is writable."""
    for dirpath, dirnames, filenames in os.walk(root):
        for name in filenames + dirnames:
            path = Path(dirpath) / name
            if not path.is_symlink():
                path.chmod(path.stat().st_mode & ~0o222)
    root.chmod(root.stat().st_mode & ~0o222)


def _make_writable(root: Path) -> None:
    for dirpath, dirnames, filenames in os.walk(root):
        for name in filenames + dirnames:
            path = Path(dirpath) / name
            if not path.is_symlink():
                path.chmod(path.stat().st_mode | 0o200)
    if root.exists():
        root.chmod(root.stat().st_mode | 0o200)


def make_fake_electron_app(root: Path) -> Path:
    """Create a minimal Electron.app with the layout of the upstream archive."""
    app = root / "Electron.app"
    contents = app / "Contents"
    (contents / "MacOS").mkdir(parents=True)
    (contents / "MacOS" / "Electron").write_text("main-exe")
    (contents / "MacOS" / "Electron").chmod(0o755)
    (contents / "Resources").mkdir()
    (contents / "Resources" / "electron.icns").write_text("electron-icon")
    (contents / "Resources" / "default_app.asar").write_text("default-app")
    (contents / "Resources" / "en.lproj").mkdir()
    _write_plist(
        contents / "Info.plist",
        {
            "CFBundleExecutable": "Electron",
            "CFBundleIdentifier": "com.github.Electron",
            "CFBundleName": "Electron",
            "CFBundleDisplayName": "Electron",
            "CFBundleIconFile": "electron.icns",
            "CFBundleShortVersionString": "33.4.11",
            "CFBundleVersion": "33.4.11",
            "ElectronAsarIntegrity": {"Resources/default_app.asar": {"hash": "x"}},
            "NSHighResolutionCapable": True,
        },
    )
    frameworks = contents / "Frameworks"
    framework = frameworks / "Electron Framework.framework"
    (framework / "Versions" / "A").mkdir(parents=True)
    (framework / "Versions" / "A" / "Electron Framework").write_text("framework")
    (framework / "Versions" / "Current").symlink_to("A")
    (framework / "Electron Framework").symlink_to("Versions/Current/Electron Framework")
    for suffix in HELPER_SUFFIXES:
        helper = frameworks / f"Electron Helper{suffix}.app"
        (helper / "Contents" / "MacOS").mkdir(parents=True)
        exe = helper / "Contents" / "MacOS" / f"Electron Helper{suffix}"
        exe.write_text("helper-exe")
        exe.chmod(0o755)
        _write_plist(
            helper / "Contents" / "Info.plist",
            {
                "CFBundleExecutable": f"Electron Helper{suffix}",
                "CFBundleIdentifier": "com.github.Electron.helper",
                "CFBundleName": f"Electron Helper{suffix}",
            },
        )
    _make_read_only(app)
    return app


class TestCase(unittest.TestCase):
    """Common scratch-directory and log-file handling."""

    def setUp(self) -> None:
        self.tmp = Path(tempfile.mkdtemp(prefix=f"{self.id().rsplit('.', 1)[-1]}-"))
        self.log_path = self.tmp / "test.log"
        self.log = self.log_path.open("w")

    def _failed(self) -> bool:
        # Python 3.11+ reports a test-method failure to the result before
        # tearDown runs, so the result already lists this test if it failed.
        result = getattr(self._outcome, "result", None)
        if result is None:
            return False
        return any(test is self for test, _ in result.failures + result.errors)

    def tearDown(self) -> None:
        self.log.close()
        if self._failed():
            size = self.log_path.stat().st_size
            print(f"\n{self.id()} failed; log: {self.log_path} ({size} bytes)", file=sys.stderr)
            return
        _make_writable(self.tmp)
        shutil.rmtree(self.tmp, ignore_errors=True)


class AssembleMacosAppTests(TestCase):
    def setUp(self) -> None:
        super().setUp()
        self.electron = make_fake_electron_app(self.tmp / "electron")
        self.payload = self.tmp / "payload"
        (self.payload / "dist-electron").mkdir(parents=True)
        (self.payload / "package.json").write_text('{"main": "dist-electron/index.js"}')
        (self.payload / "dist-electron" / "index.js").write_text("// main")
        self.icon = self.tmp / "icon.icns"
        self.icon.write_text("agent-harbor-icon")
        self.cli = self.tmp / "cli"
        (self.cli / "lib").mkdir(parents=True)
        (self.cli / "ah").write_text("ah-binary")
        (self.cli / "ah").chmod(0o555)
        (self.cli / "lib" / "libssl.3.dylib").write_text("ssl")
        self.launcher = self.tmp / "ah-launcher.sh"
        self.launcher.write_text("#!/bin/sh\n")
        self.launcher.chmod(0o555)
        self.daemon_plist = self.tmp / "daemon.plist"
        self.daemon_plist.write_text("<plist/>")
        self.output = self.tmp / "out" / "Applications" / "Agent Harbor.app"
        self.same_build_cli = self.tmp.resolve() / "store" / "bin" / ".ah-wrapped"
        self.same_build_cli.parent.mkdir(parents=True)
        self.same_build_cli.write_bytes(signed_macho([(0, code_directory(2))]))
        _make_read_only(self.cli)

    def spec(self) -> "assemble_macos_app.AppSpec":
        return assemble_macos_app.AppSpec(
            product_name="Agent Harbor",
            bundle_id="com.agentharbor.AgentHarbor",
            version="0.6.15",
            icon=self.icon,
            category="public.app-category.developer-tools",
            copyright="Copyright © 2025 Schelling Point Labs Inc",
            url_schemes=[("agent-harbor", ["agent-harbor"])],
            extend_info={"NSSystemExtensionUsageDescription": "fs extension"},
        )

    def run_assemble(self, **overrides) -> Path:
        kwargs = dict(
            electron_app=self.electron,
            output=self.output,
            spec=self.spec(),
            app_dir=self.payload,
            resources=[(self.cli, "cli"), (self.launcher, "cli/ah-launcher")],
            contents_files=[(self.daemon_plist, "Resources/daemons/com.agentharbor.daemon.plist")],
        )
        kwargs.update(overrides)
        return assemble_macos_app.assemble(**kwargs)

    def test_bundle_layout_matches_electron_builder(self) -> None:
        app = self.run_assemble()
        contents = app / "Contents"
        self.assertTrue((contents / "MacOS" / "Agent Harbor").is_file())
        self.assertFalse((contents / "MacOS" / "Electron").exists())
        self.assertEqual((contents / "Resources" / "app" / "package.json").read_text()[:1], "{")
        self.assertTrue((contents / "Resources" / "app" / "dist-electron" / "index.js").is_file())
        self.assertEqual((contents / "Resources" / "cli" / "ah").read_text(), "ah-binary")
        self.assertTrue(os.access(contents / "Resources" / "cli" / "ah", os.X_OK))
        self.assertTrue((contents / "Resources" / "cli" / "lib" / "libssl.3.dylib").is_file())
        self.assertTrue(os.access(contents / "Resources" / "cli" / "ah-launcher", os.X_OK))
        self.assertTrue(
            (contents / "Resources" / "daemons" / "com.agentharbor.daemon.plist").is_file()
        )
        self.assertFalse((contents / "Resources" / "default_app.asar").exists())
        self.assertFalse((contents / "Resources" / "electron.icns").exists())
        self.assertEqual((contents / "Resources" / "icon.icns").read_text(), "agent-harbor-icon")
        # Framework symlinks survive the copy as symlinks.
        current = contents / "Frameworks" / "Electron Framework.framework" / "Versions" / "Current"
        self.assertTrue(current.is_symlink())
        self.assertEqual(os.readlink(current), "A")
        # Everything in the result is writable by the owner, so Nix can sign it.
        self.assertTrue(os.access(contents / "Info.plist", os.W_OK))

    def test_main_info_plist(self) -> None:
        app = self.run_assemble()
        plist = _read_plist(app / "Contents" / "Info.plist")
        self.assertEqual(plist["CFBundleExecutable"], "Agent Harbor")
        self.assertEqual(plist["CFBundleName"], "Agent Harbor")
        self.assertEqual(plist["CFBundleDisplayName"], "Agent Harbor")
        self.assertEqual(plist["CFBundleIdentifier"], "com.agentharbor.AgentHarbor")
        self.assertEqual(plist["CFBundleShortVersionString"], "0.6.15")
        self.assertEqual(plist["CFBundleVersion"], "0.6.15")
        self.assertEqual(plist["CFBundleIconFile"], "icon.icns")
        self.assertEqual(plist["LSApplicationCategoryType"], "public.app-category.developer-tools")
        self.assertEqual(plist["NSHumanReadableCopyright"], "Copyright © 2025 Schelling Point Labs Inc")
        self.assertEqual(
            plist["CFBundleURLTypes"],
            [{"CFBundleURLName": "agent-harbor", "CFBundleURLSchemes": ["agent-harbor"]}],
        )
        self.assertEqual(plist["NSSystemExtensionUsageDescription"], "fs extension")
        self.assertNotIn("ElectronAsarIntegrity", plist)
        self.assertTrue(plist["NSHighResolutionCapable"])

    def test_helpers_are_rebranded(self) -> None:
        app = self.run_assemble()
        frameworks = app / "Contents" / "Frameworks"
        expected_ids = {
            "": "com.agentharbor.AgentHarbor.helper",
            " (GPU)": "com.agentharbor.AgentHarbor.helper.gpu",
            " (Plugin)": "com.agentharbor.AgentHarbor.helper.plugin",
            " (Renderer)": "com.agentharbor.AgentHarbor.helper.renderer",
        }
        for suffix, bundle_id in expected_ids.items():
            name = f"Agent Harbor Helper{suffix}"
            helper = frameworks / f"{name}.app"
            self.assertTrue((helper / "Contents" / "MacOS" / name).is_file(), name)
            plist = _read_plist(helper / "Contents" / "Info.plist")
            self.assertEqual(plist["CFBundleExecutable"], name)
            self.assertEqual(plist["CFBundleName"], name)
            self.assertEqual(plist["CFBundleIdentifier"], bundle_id)
            self.assertFalse((frameworks / f"Electron Helper{suffix}.app").exists())

    def test_source_revision_is_stamped_into_the_packaged_package_json(self) -> None:
        # specs/Packaging.md § "Version and revision stamp": the app reads
        # agentHarbor.revision from Resources/app/package.json. The payload
        # is a read-only store path in the Nix build, so it stays unchanged.
        _make_read_only(self.payload)
        app = self.run_assemble(source_revision="0123456789abcdef0123456789abcdef01234567")
        packaged = json.loads((app / "Contents/Resources/app/package.json").read_text())
        self.assertEqual(packaged, {"main": "dist-electron/index.js", "agentHarbor": {"revision": "0123456789ab"}})
        self.assertEqual(json.loads((self.payload / "package.json").read_text()), {"main": "dist-electron/index.js"})

    def test_without_a_source_revision_the_payload_is_copied_as_is(self) -> None:
        app = self.run_assemble()
        packaged = json.loads((app / "Contents/Resources/app/package.json").read_text())
        self.assertEqual(packaged, {"main": "dist-electron/index.js"})

    def test_a_source_revision_that_is_not_a_commit_is_rejected(self) -> None:
        for revision in ("unknown", "0123456", "0123456789abcdef0123456789abcdef01234567-dirty"):
            with self.subTest(revision=revision):
                with self.assertRaisesRegex(assemble_macos_app.AssemblyError, "source revision"):
                    self.run_assemble(source_revision=revision)
                self.assertFalse(self.output.exists())

    def test_missing_resource_is_an_error(self) -> None:
        with self.assertRaisesRegex(assemble_macos_app.AssemblyError, "does not exist"):
            self.run_assemble(resources=[(self.tmp / "absent", "cli/ah")])

    def test_destination_escaping_the_bundle_is_rejected(self) -> None:
        for index, dest in enumerate(("../escape", "/abs/path", "")):
            output = self.tmp / f"out-{index}" / "Agent Harbor.app"
            with self.assertRaisesRegex(assemble_macos_app.AssemblyError, "relative path"):
                self.run_assemble(output=output, resources=[(self.launcher, dest)])
            # Rejected before anything is written.
            self.assertFalse(output.exists())

    def test_existing_output_is_not_overwritten(self) -> None:
        self.output.mkdir(parents=True)
        with self.assertRaisesRegex(assemble_macos_app.AssemblyError, "already exists"):
            self.run_assemble()

    def test_unknown_helper_is_rejected(self) -> None:
        _make_writable(self.electron)
        odd = self.electron / "Contents" / "Frameworks" / "Electron Helper (Odd).app"
        (odd / "Contents" / "MacOS").mkdir(parents=True)
        with self.assertRaisesRegex(assemble_macos_app.AssemblyError, "unrecognised"):
            self.run_assemble()

    def test_cli_reports_errors_without_traceback(self) -> None:
        argv = [
            sys.executable,
            str(ASSEMBLE_PATH),
            "--electron-app",
            str(self.tmp / "missing.app"),
            "--output",
            str(self.output),
            "--product-name",
            "Agent Harbor",
            "--bundle-id",
            "com.agentharbor.AgentHarbor",
            "--version",
            "1.0.0",
            "--app-dir",
            str(self.payload),
        ]
        result = subprocess.run(argv, capture_output=True, text=True, check=False)
        self.log.write(result.stdout + result.stderr)
        self.assertEqual(result.returncode, 1)
        self.assertIn("not an Electron.app bundle", result.stderr)
        self.assertNotIn("Traceback", result.stderr)

    def test_cli_end_to_end(self) -> None:
        argv = [
            sys.executable,
            str(ASSEMBLE_PATH),
            "--electron-app",
            str(self.electron),
            "--output",
            str(self.output),
            "--product-name",
            "Agent Harbor",
            "--bundle-id",
            "com.agentharbor.AgentHarbor",
            "--version",
            "1.2.3",
            "--icon",
            str(self.icon),
            "--url-scheme",
            "agent-harbor=agent-harbor",
            "--info",
            "AgentHarborSourceRevision=abc123",
            "--app-dir",
            str(self.payload),
            "--resource",
            f"{self.cli}=cli",
            "--contents-file",
            f"{self.daemon_plist}=Resources/daemons/d.plist",
            "--same-build-cli",
            str(self.same_build_cli),
        ]
        result = subprocess.run(argv, capture_output=True, text=True, check=False)
        self.log.write(result.stdout + result.stderr)
        self.assertEqual(result.returncode, 0, result.stderr)
        plist = _read_plist(self.output / "Contents" / "Info.plist")
        self.assertEqual(plist["CFBundleShortVersionString"], "1.2.3")
        self.assertEqual(plist["AgentHarborSourceRevision"], "abc123")
        self.assertTrue((self.output / "Contents" / "Resources" / "daemons" / "d.plist").is_file())
        record = (self.output / "Contents" / "Resources" / "cli" / "same-build-cli").read_text()
        self.assertIn(f"\nexecutable={self.same_build_cli}\n", record)


# A stand-in for otool, install_name_tool and file. A "Mach-O" is a JSON file
# {"fake_macho": {"id": str|null, "deps": [str], "rpaths": [str]}}; the tool
# name is the first argument. Output formats follow the real tools closely
# enough for scripts/lib/macos-binary-utils.sh to parse them.
STUB_TOOL = textwrap.dedent(
    """
    import json, sys

    def load(path):
        try:
            with open(path) as handle:
                return json.load(handle)
        except (OSError, ValueError):
            return None

    def save(path, data):
        with open(path, "w") as handle:
            json.dump(data, handle)

    tool, args = sys.argv[1], sys.argv[2:]
    if tool == "file":
        path = args[-1]
        data = load(path)
        print("Mach-O 64-bit dynamically linked shared library arm64"
              if isinstance(data, dict) and "fake_macho" in data else "data")
    elif tool == "otool":
        flag, path = args[0], args[1]
        macho = load(path)["fake_macho"]
        print(f"{path}:")
        if flag == "-D":
            if macho["id"]:
                print(macho["id"])
        elif flag == "-L":
            for dep in ([macho["id"]] if macho["id"] else []) + macho["deps"]:
                print(f"\\t{dep} (compatibility version 1.0.0, current version 1.0.0)")
        elif flag == "-l":
            for index, rpath in enumerate(macho["rpaths"]):
                print(f"Load command {index}")
                print("          cmd LC_RPATH")
                print("      cmdsize 32")
                print(f"         path {rpath} (offset 12)")
    elif tool == "install_name_tool":
        flag, path = args[0], args[-1]
        data = load(path)
        macho = data["fake_macho"]
        if flag == "-change":
            macho["deps"] = [args[2] if dep == args[1] else dep for dep in macho["deps"]]
        elif flag == "-id":
            macho["id"] = args[1]
        elif flag == "-delete_rpath":
            if args[1] not in macho["rpaths"]:
                sys.exit(f"install_name_tool: no LC_RPATH load command with path: {args[1]}")
            macho["rpaths"].remove(args[1])
        elif flag == "-add_rpath":
            macho["rpaths"].append(args[1])
        save(path, data)
    else:
        sys.exit(f"unknown stub tool {tool}")
    """
)


class BundleDylibClosureTests(TestCase):
    def setUp(self) -> None:
        super().setUp()
        self.store = self.tmp / "store"
        self.cli = self.tmp / "app" / "cli"
        self.cli.mkdir(parents=True)
        self.bin_dir = self.tmp / "stub-bin"
        self.bin_dir.mkdir()
        stub = self.tmp / "stub_tool.py"
        stub.write_text(STUB_TOOL)
        for tool in ("file", "otool", "install_name_tool"):
            wrapper = self.bin_dir / tool
            wrapper.write_text(f'#!/bin/sh\nexec "{sys.executable}" -I "{stub}" {tool} "$@"\n')
            wrapper.chmod(0o755)

    def macho(self, path: Path, *, id=None, deps=(), rpaths=()) -> Path:
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(
            json.dumps({"fake_macho": {"id": id, "deps": list(deps), "rpaths": list(rpaths)}})
        )
        path.chmod(0o555)
        return path

    def store_lib(self, package: str, name: str, **kwargs) -> str:
        path = self.store / package / "lib" / name
        kwargs.setdefault("id", str(path))
        self.macho(path, **kwargs)
        return str(path)

    def load(self, path: Path) -> dict:
        return json.loads(path.read_text())["fake_macho"]

    def run_closure(self, *extra: str, cli: Path | None = None) -> subprocess.CompletedProcess:
        env = dict(os.environ)
        env["PATH"] = f"{self.bin_dir}{os.pathsep}{env.get('PATH', '')}"
        env["NIX_STORE"] = str(self.store)
        env.pop("AH_MACOS_DYLIB_LISTER", None)
        result = subprocess.run(
            ["bash", str(CLOSURE_SCRIPT), str(cli or self.cli), *extra],
            env=env,
            capture_output=True,
            text=True,
            check=False,
        )
        self.log.write(result.stdout + result.stderr)
        self.log.flush()
        return result

    def test_closure_is_bundled_and_relocated(self) -> None:
        system = "/usr/lib/libSystem.B.dylib"
        iconv = self.store_lib("aa-libiconv", "libiconv.2.dylib", deps=[system])
        crypto = self.store_lib("bb-openssl", "libcrypto.3.dylib", deps=[iconv, system])
        ssl = self.store_lib("bb-openssl", "libssl.3.dylib", deps=[crypto, system])
        ort_dir = self.store / "cc-onnxruntime" / "lib"
        self.store_lib(
            "cc-onnxruntime",
            "libabsl_base.dylib",
            id="@rpath/libabsl_base.dylib",
            deps=[system],
        )
        self.store_lib(
            "cc-onnxruntime",
            "libonnxruntime.1.24.4.dylib",
            id="@rpath/libonnxruntime.1.24.4.dylib",
            deps=["@rpath/libabsl_base.dylib", system],
            rpaths=["@loader_path"],
        )
        self.macho(
            self.cli / "ah",
            deps=[ssl, "@rpath/libonnxruntime.1.24.4.dylib", system],
            rpaths=[str(ort_dir), str(ort_dir)],
        )
        self.macho(self.cli / "llm-api-proxy", deps=[ssl, system])
        self.macho(
            self.cli / "libah_command_trace_shim.dylib",
            id=str(self.store / "dd-shim" / "lib" / "libah_command_trace_shim.dylib"),
            deps=[system],
        )
        (self.cli / "README").write_text("not a binary")

        result = self.run_closure()
        self.assertEqual(result.returncode, 0, f"log: {self.log_path}")

        lib = self.cli / "lib"
        self.assertEqual(
            sorted(p.name for p in lib.iterdir()),
            ["libabsl_base.dylib", "libcrypto.3.dylib", "libonnxruntime.1.24.4.dylib", "libssl.3.dylib"],
        )
        ah = self.load(self.cli / "ah")
        self.assertEqual(
            ah["deps"],
            ["@loader_path/lib/libssl.3.dylib", "@loader_path/lib/libonnxruntime.1.24.4.dylib", system],
        )
        # The two store rpaths are gone; `ah` loaded through `@rpath`, so it
        # gets the bundle's own rpath instead.
        self.assertEqual(ah["rpaths"], ["@loader_path/lib"])
        proxy = self.load(self.cli / "llm-api-proxy")
        self.assertEqual(proxy["deps"][0], "@loader_path/lib/libssl.3.dylib")
        # Nothing loaded through `@rpath`, so no rpath is added.
        self.assertEqual(proxy["rpaths"], [])
        self.assertEqual(
            self.load(self.cli / "libah_command_trace_shim.dylib")["id"],
            "@loader_path/libah_command_trace_shim.dylib",
        )
        crypto_bundled = self.load(lib / "libcrypto.3.dylib")
        self.assertEqual(crypto_bundled["id"], "@loader_path/libcrypto.3.dylib")
        self.assertEqual(crypto_bundled["deps"], ["/usr/lib/libiconv.2.dylib", system])
        self.assertEqual(self.load(lib / "libssl.3.dylib")["deps"][0], "@loader_path/libcrypto.3.dylib")
        ort = self.load(lib / "libonnxruntime.1.24.4.dylib")
        self.assertEqual(ort["id"], "@loader_path/libonnxruntime.1.24.4.dylib")
        self.assertEqual(ort["deps"], ["@loader_path/libabsl_base.dylib", system])
        self.assertEqual(ort["rpaths"], ["@loader_path"])
        self.assertFalse((self.cli / "lib" / "README").exists())

    def test_lib_subpath_puts_the_closure_beside_bin(self) -> None:
        # The fleet's standalone `ah` (PKG-AREQ9 item 5): executables in bin/,
        # the closure and the command-trace shim in lib/ beside it.
        system = "/usr/lib/libSystem.B.dylib"
        crypto = self.store_lib("bb-openssl", "libcrypto.3.dylib", deps=[system])
        ssl = self.store_lib("bb-openssl", "libssl.3.dylib", deps=[crypto, system])
        root = self.tmp / "ah-0123456789ab-arm64"
        bin_dir = root / "bin"
        self.macho(bin_dir / ".ah-wrapped", deps=[ssl, system])
        (bin_dir / "ah").write_text("#!/bin/bash\nexec true\n")
        self.macho(
            root / "lib" / "libah_command_trace_shim.dylib",
            id=str(self.store / "dd-shim" / "lib" / "libah_command_trace_shim.dylib"),
            deps=[system],
        )

        result = self.run_closure("--lib-subpath", "../lib", cli=bin_dir)
        self.assertEqual(result.returncode, 0, f"log: {self.log_path}")

        self.assertFalse((bin_dir / "lib").exists())
        self.assertEqual(
            sorted(p.name for p in (root / "lib").iterdir()),
            ["libah_command_trace_shim.dylib", "libcrypto.3.dylib", "libssl.3.dylib"],
        )
        self.assertEqual(
            self.load(bin_dir / ".ah-wrapped")["deps"], ["@loader_path/../lib/libssl.3.dylib", system]
        )
        self.assertEqual(
            self.load(root / "lib" / "libssl.3.dylib")["deps"][0], "@loader_path/libcrypto.3.dylib"
        )
        self.assertEqual(
            self.load(root / "lib" / "libah_command_trace_shim.dylib")["id"],
            "@loader_path/libah_command_trace_shim.dylib",
        )

    def test_lib_subpath_must_stay_below_or_beside_the_cli_dir(self) -> None:
        self.macho(self.cli / "ah", deps=["/usr/lib/libSystem.B.dylib"])
        for bad in ("/abs/lib", "../../lib", "lib/../..", "./lib", "", "..", "lib/"):
            with self.subTest(subpath=bad):
                result = self.run_closure("--lib-subpath", bad)
                self.assertEqual(result.returncode, 2, f"log: {self.log_path}")
                self.assertIn("--lib-subpath", result.stderr)

    def test_unresolvable_rpath_dependency_fails(self) -> None:
        self.macho(self.cli / "ah", deps=["@rpath/libmissing.dylib"], rpaths=["/nowhere"])
        result = self.run_closure()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("cannot be resolved", result.stderr)

    def onnxruntime_in_store(self) -> Path:
        """The Nix onnxruntime: install name `@rpath/...`, as the `ort` crate sees it."""
        self.store_lib(
            "cc-onnxruntime",
            "libonnxruntime.1.24.4.dylib",
            id="@rpath/libonnxruntime.1.24.4.dylib",
            deps=["/usr/lib/libc++.1.dylib"],
        )
        return self.store / "cc-onnxruntime" / "lib"

    def test_onnxruntime_rpath_dependency_resolved_through_lc_rpath(self) -> None:
        # The darwin `ah` as the flake now links it: ONNX Runtime by
        # `@rpath/<name>` and an LC_RPATH to the Nix onnxruntime lib dir,
        # after a non-store rpath that does not hold the library.
        ort_dir = self.onnxruntime_in_store()
        dep = "@rpath/libonnxruntime.1.24.4.dylib"
        self.macho(
            self.cli / "ah",
            deps=[dep, "/usr/lib/libSystem.B.dylib"],
            rpaths=["@loader_path/../elsewhere", str(ort_dir)],
        )

        result = self.run_closure()
        self.assertEqual(result.returncode, 0, f"log: {self.log_path}")

        bundled = self.cli / "lib" / "libonnxruntime.1.24.4.dylib"
        self.assertTrue(bundled.is_file())
        self.assertEqual(self.load(bundled)["id"], "@loader_path/libonnxruntime.1.24.4.dylib")
        ah = self.load(self.cli / "ah")
        self.assertEqual(
            ah["deps"], ["@loader_path/lib/libonnxruntime.1.24.4.dylib", "/usr/lib/libSystem.B.dylib"]
        )
        # The store rpath is replaced by the bundle's; the loader-relative one
        # is not a store reference and is left alone.
        self.assertEqual(ah["rpaths"], ["@loader_path/../elsewhere", "@loader_path/lib"])
        self.assertNotIn(str(self.store), (self.cli / "ah").read_text())

    def test_rpath_dependency_resolved_through_loader_relative_lc_rpath(self) -> None:
        vendor = self.cli / "vendor"
        self.macho(vendor / "libvendored.dylib", id="@rpath/libvendored.dylib")
        self.macho(
            self.cli / "ah",
            deps=["@rpath/libvendored.dylib"],
            rpaths=["@executable_path/vendor", "@loader_path/lib"],
        )

        result = self.run_closure()
        self.assertEqual(result.returncode, 0, f"log: {self.log_path}")

        self.assertTrue((self.cli / "lib" / "libvendored.dylib").is_file())
        ah = self.load(self.cli / "ah")
        self.assertEqual(ah["deps"], ["@loader_path/lib/libvendored.dylib"])
        # Already present: not added a second time.
        self.assertEqual(ah["rpaths"], ["@executable_path/vendor", "@loader_path/lib"])

    def test_onnxruntime_without_lc_rpath_fails_loudly(self) -> None:
        # The darwin `ah` as it was linked before the flake added the rpath:
        # the library exists in the store, but nothing in the binary leads
        # dyld to it. Guessing a directory would hide a binary that cannot
        # load outside the bundle, so the script must refuse.
        ort_dir = self.onnxruntime_in_store()
        dep = "@rpath/libonnxruntime.1.24.4.dylib"
        for case, rpaths in (("none", []), ("wrong-dir", [str(ort_dir.parent)])):
            with self.subTest(case=case):
                shutil.rmtree(self.cli)
                self.macho(self.cli / "ah", deps=[dep], rpaths=rpaths)

                result = self.run_closure()

                self.assertNotEqual(result.returncode, 0)
                self.assertIn(f"{self.cli / 'ah'} depends on {dep}, which cannot be resolved", result.stderr)
                self.assertIn(
                    f"LC_RPATH entries searched: {' '.join(rpaths) or '<none>'}", result.stderr
                )
                self.assertFalse((self.cli / "lib" / "libonnxruntime.1.24.4.dylib").exists())
                # Failed before touching the binary.
                self.assertEqual(self.load(self.cli / "ah")["deps"], [dep])

    def test_conflicting_library_names_fail(self) -> None:
        first = self.store_lib("ee-one", "libfoo.dylib", deps=["/usr/lib/libSystem.B.dylib"])
        second = self.store_lib("ff-two", "libfoo.dylib", deps=["/usr/lib/libc++.1.dylib"])
        self.macho(self.cli / "a", deps=[first])
        self.macho(self.cli / "b", deps=[second])
        result = self.run_closure()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("conflicting libraries named libfoo.dylib", result.stderr)

    def test_system_only_binary_leaves_no_lib_directory(self) -> None:
        # `ah-background` links only system libraries and frameworks; its
        # bundle must not carry an empty lib/ directory.
        self.macho(
            self.cli / "ah-background",
            deps=["/usr/lib/libSystem.B.dylib", "/System/Library/Frameworks/AppKit.framework/AppKit"],
        )
        result = self.run_closure()
        self.assertEqual(result.returncode, 0, f"log: {self.log_path}")
        self.assertIn("Bundled 0 dylibs", result.stdout)
        self.assertFalse((self.cli / "lib").exists())

    def test_directory_without_binaries_fails(self) -> None:
        (self.cli / "README").write_text("text")
        result = self.run_closure()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("no Mach-O files", result.stderr)


# ---- Synthetic Mach-O files for the same-build CLI record -----------------
# Layouts from xnu's EXTERNAL_HEADERS/mach-o/loader.h (mach_header_64,
# segment_command_64, section_64, linkedit_data_command) and
# osfmk/kern/cs_blobs.h (CS_SuperBlob, CS_CodeDirectory).


def code_directory(hash_type: int, filler: bytes = b"code-page-hashes") -> bytes:
    """A CS_CodeDirectory blob; only the fields the parser reads are real."""
    head = struct.pack(">IIIIIIIIIBB", 0xFADE0C02, 0, 0x20400, 0, 0, 0, 0, 0, 0, 32, hash_type)
    blob = head + bytes(6) + filler
    return blob[:4] + struct.pack(">I", len(blob)) + blob[8:]


def signed_macho(directories: list[tuple[int, bytes]], filetype: int = 2) -> bytes:
    """A thin arm64 Mach-O whose LC_CODE_SIGNATURE holds `directories`
    (slot, blob) plus an empty requirements blob."""
    blobs = list(directories) + [(2, struct.pack(">III", 0xFADE0C01, 12, 0))]
    index_size = 12 + 8 * len(blobs)
    offsets, payload = [], b""
    for _, blob in blobs:
        offsets.append(index_size + len(payload))
        payload += blob
    superblob = struct.pack(">III", 0xFADE0CC0, index_size + len(payload), len(blobs))
    for (slot, _), offset in zip(blobs, offsets):
        superblob += struct.pack(">II", slot, offset)
    superblob += payload
    sig_off = 0x1000
    lc = struct.pack("<IIII", 0x1D, 16, sig_off, len(superblob))
    header = struct.pack("<IiiIIIII", 0xFEEDFACF, 0x0100000C, 0, filetype, 1, len(lc), 0, 0)
    return (header + lc).ljust(sig_off, b"\0") + superblob


def unsigned_executable() -> bytes:
    """A minimal unsigned arm64 executable that `rcodesign sign` accepts:
    __PAGEZERO, a __TEXT segment with one __text section, __LINKEDIT and an
    empty LC_SYMTAB."""
    page = 0x4000

    def segment(name, vmaddr, vmsize, fileoff, filesize, prot, sections=b"", nsects=0):
        return struct.pack(
            "<II16sQQQQiiII", 0x19, 72 + len(sections), name.encode().ljust(16, b"\0"),
            vmaddr, vmsize, fileoff, filesize, prot, prot, nsects, 0,
        ) + sections

    text = struct.pack(
        "<16s16sQQIIIIIIII", b"__text", b"__TEXT", 0x100001000, 0x10, 0x1000, 2, 0, 0,
        0x80000400, 0, 0, 0,
    )
    commands = (
        segment("__PAGEZERO", 0, 0x100000000, 0, 0, 0)
        + segment("__TEXT", 0x100000000, page, 0, page, 5, text, 1)
        + segment("__LINKEDIT", 0x100000000 + page, page, page, 0x10, 1)
        + struct.pack("<IIIIII", 0x2, 24, page, 0, page, 0x10)
    )
    header = struct.pack("<IiiIIIII", 0xFEEDFACF, 0x0100000C, 0, 2, 4, len(commands), 0x85, 0)
    body = (header + commands).ljust(0x1000, b"\0") + b"\x1f\x20\x03\xd5" * 4
    return body.ljust(page, b"\0") + bytes(0x10)


class SameBuildCliTests(TestCase):
    """The cdhash parser and the `same-build-cli` record the app carries."""

    def write(self, rel: str, data: bytes) -> Path:
        path = self.tmp / rel
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(data)
        return path

    def test_linker_signed_sha256_directory(self) -> None:
        cd = code_directory(2)
        path = self.write("ah", signed_macho([(0, cd)]))
        self.assertEqual(assemble_macos_app.macho_cdhash(path), hashlib.sha256(cd).digest()[:20])

    def test_strongest_directory_identifies_the_code(self) -> None:
        sha1, sha256, sha384 = code_directory(1), code_directory(2), code_directory(4)
        both = self.write("both", signed_macho([(0, sha1), (0x1000, sha256)]))
        self.assertEqual(
            assemble_macos_app.macho_cdhash(both), hashlib.sha256(sha256).digest()[:20]
        )
        three = self.write("three", signed_macho([(0, sha1), (0x1000, sha256), (0x1001, sha384)]))
        self.assertEqual(
            assemble_macos_app.macho_cdhash(three), hashlib.sha384(sha384).digest()[:20]
        )
        only_sha1 = self.write("sha1", signed_macho([(0, sha1)]))
        self.assertEqual(assemble_macos_app.macho_cdhash(only_sha1), hashlib.sha1(sha1).digest())

    def test_a_modified_binary_has_another_cdhash(self) -> None:
        original = self.write("a", signed_macho([(0, code_directory(2, b"pages-A"))]))
        modified = self.write("b", signed_macho([(0, code_directory(2, b"pages-B"))]))
        self.assertNotEqual(
            assemble_macos_app.macho_cdhash(original), assemble_macos_app.macho_cdhash(modified)
        )

    def test_unusable_binaries_are_errors(self) -> None:
        cases = {
            "dylib": (signed_macho([(0, code_directory(2))], filetype=6), "not a Mach-O executable"),
            "fat": (struct.pack(">II", 0xCAFEBABE, 2) + bytes(64), "universal"),
            "elf": (b"\x7fELF" + bytes(64), "not a little-endian 64-bit Mach-O"),
            "truncated": (signed_macho([(0, code_directory(2))])[:-40], "truncated"),
            "unknown hash": (signed_macho([(0, code_directory(9))]), "no code directory"),
        }
        # A Mach-O without a signature: zeroing ncmds drops its
        # LC_CODE_SIGNATURE.
        unsigned = bytearray(signed_macho([(0, code_directory(2))]))
        unsigned[16:20] = struct.pack("<I", 0)
        cases["unsigned"] = (bytes(unsigned), "no LC_CODE_SIGNATURE")
        for name, (data, message) in cases.items():
            with self.subTest(name):
                path = self.write(name.replace(" ", "-"), data)
                with self.assertRaises(assemble_macos_app.AssemblyError) as caught:
                    assemble_macos_app.macho_cdhash(path)
                self.assertIn(message, str(caught.exception))

    def test_cdhash_matches_rcodesign(self) -> None:
        rcodesign = shutil.which("rcodesign")
        if rcodesign is None:
            if os.environ.get("AH_REQUIRE_RCODESIGN") == "1":
                self.fail("AH_REQUIRE_RCODESIGN=1 but rcodesign is not on PATH")
            self.skipTest("rcodesign is not on PATH")
        unsigned = self.write("unsigned", unsigned_executable())
        signed = self.tmp / "signed"
        result = subprocess.run(
            [rcodesign, "sign", str(unsigned), str(signed)], capture_output=True, text=True
        )
        self.log.write(result.stdout + result.stderr)
        self.assertEqual(result.returncode, 0, "rcodesign sign failed; see log")
        info = subprocess.run(
            [rcodesign, "print-signature-info", str(signed)], capture_output=True, text=True
        )
        self.log.write(info.stdout + info.stderr)
        self.assertEqual(info.returncode, 0, "rcodesign print-signature-info failed; see log")
        # `- slot: <name>` ... `sha256: <digest of that blob>`, per blob.
        digests: dict[str, str] = {}
        slot = None
        for line in info.stdout.splitlines():
            match = re.match(r"\s*- slot: '?(.*?)'?$", line)
            if match:
                slot = match.group(1)
                continue
            match = re.match(r"\s*sha256: ([0-9a-f]{64})$", line)
            if match and slot is not None and slot not in digests:
                digests[slot] = match.group(1)
        self.log.write(f"digests: {digests}\n")
        sha256_cd = next(
            (digest for name, digest in digests.items() if name.startswith("CodeDirectory Alternate")),
            digests.get("CodeDirectory (0)"),
        )
        self.assertIsNotNone(sha256_cd, "rcodesign listed no code directory; see log")
        # rcodesign 0.29 writes a SHA-1 primary and a SHA-256 alternate
        # directory; the SHA-256 one identifies the code.
        self.assertEqual(assemble_macos_app.macho_cdhash(signed).hex(), sha256_cd[:40])

    def assemble_with_cli(self, same_build_cli: Path, with_cli_resource: bool = True) -> Path:
        electron = make_fake_electron_app(self.tmp / "electron")
        payload = self.tmp / "payload"
        payload.mkdir()
        (payload / "package.json").write_text("{}")
        cli = self.tmp / "cli-dir"
        cli.mkdir()
        (cli / "ah").write_text("ah-binary")
        output = self.tmp / "out" / "Agent Harbor.app"
        return assemble_macos_app.assemble(
            electron_app=electron,
            output=output,
            spec=assemble_macos_app.AppSpec(
                product_name="Agent Harbor", bundle_id="com.agentharbor.AgentHarbor", version="1"
            ),
            app_dir=payload,
            resources=[(cli, "cli")] if with_cli_resource else [],
            contents_files=[],
            same_build_cli=same_build_cli,
        )

    def test_the_record_names_the_same_build_cli(self) -> None:
        cd = code_directory(2)
        store = self.tmp.resolve() / "store" / "abc-agent-harbor-cli-1.2.3" / "bin"
        executable = self.write(str(store / ".ah-wrapped"), signed_macho([(0, cd)]))
        app = self.assemble_with_cli(executable)
        record = app / "Contents" / "Resources" / "cli" / "same-build-cli"
        lines = [
            line for line in record.read_text().splitlines() if line and not line.startswith("#")
        ]
        self.assertEqual(
            lines,
            [
                "format=1",
                f"executable={executable}",
                f"cdhash={hashlib.sha256(cd).hexdigest()[:40]}",
            ],
        )
        # Writable by neither group nor others: the daemon refuses otherwise.
        self.assertEqual(stat.S_IMODE(record.stat().st_mode), 0o444)

    def test_the_record_requires_an_exact_path(self) -> None:
        executable = self.write("real/.ah-wrapped", signed_macho([(0, code_directory(2))]))
        link = self.tmp / "link"
        link.symlink_to(executable.resolve())
        for candidate, message in [
            (link, "canonical"),
            (Path("real/.ah-wrapped"), "canonical"),
            (self.tmp.resolve() / "missing", "not a file"),
        ]:
            with self.subTest(str(candidate)):
                with self.assertRaises(assemble_macos_app.AssemblyError) as caught:
                    assemble_macos_app.same_build_cli_record(candidate)
                self.assertIn(message, str(caught.exception))

    def test_the_record_needs_the_bundled_cli(self) -> None:
        executable = self.write("real/.ah-wrapped", signed_macho([(0, code_directory(2))]))
        with self.assertRaises(assemble_macos_app.AssemblyError) as caught:
            self.assemble_with_cli(executable.resolve(), with_cli_resource=False)
        self.assertIn("needs the bundled CLI", str(caught.exception))

    def test_an_unsigned_cli_fails_before_anything_is_written(self) -> None:
        executable = self.write("real/.ah-wrapped", b"#!/bin/sh\n")
        with self.assertRaises(assemble_macos_app.AssemblyError):
            self.assemble_with_cli(executable.resolve())
        self.assertFalse((self.tmp / "out").exists())


if __name__ == "__main__":
    unittest.main()
