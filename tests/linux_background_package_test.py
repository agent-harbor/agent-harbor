#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Exercise portable bundling/staging through real ELF and filesystem boundaries.

A small compiled GTK/fontconfig program is the fixture, since compiling the
entire application is a separate artifact acceptance check. The compiler,
loader, libraries, bundler, verifier, and staging code are all real. The fixture
must run inside a namespace with no Nix store, so a host-only dependency cannot
make the test pass. No mock compiler, copied implementation, or ignored cases.

Target-planning checks use the real builder parser/normalizer/planner with the
actual YAML options in a minimal data-only packager context. The planner needs
no archive builders, so this boundary avoids launching other architectures just
to verify selection; actual installer production has a separate artifact gate.
"""

from __future__ import annotations

import hashlib
import json
import os
from pathlib import Path
import shlex
import shutil
import subprocess
import sys
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[1]
VERIFY = ROOT / "scripts/linux-background-package.py"
DISPATCHER = ROOT / "electron-app/build-resources/linux-dispatcher.sh"
LOG_DIR = Path(os.environ.get("AH_TEST_LOG_DIR", ROOT / ".result/test-logs"))
ARCH = {"x86_64": "x64", "aarch64": "arm64"}[os.uname().machine]


class LinuxBackgroundPackaging(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls.scratch = tempfile.TemporaryDirectory(prefix="linux background fixture ")
        cls.addClassCleanup(cls.scratch.cleanup)
        cls.base = Path(cls.scratch.name)
        cls.package = cls.base / "portable"
        with tempfile.NamedTemporaryFile(
            mode="w", prefix="linux-background-compile.", suffix=".log", dir=LOG_DIR, delete=False
        ) as log:
            cls.build_log = Path(log.name)

            def output(command: list[str]) -> str:
                result = subprocess.run(command, text=True, capture_output=True)
                log.write(f"command: {shlex.join(command)}\n{result.stdout}{result.stderr}\n")
                log.flush()
                result.check_returncode()
                return result.stdout

            source = cls.base / "fixture.c"
            source.write_text('''#include <gtk/gtk.h>
#include <fontconfig/fontconfig.h>
#include <xkbcommon/xkbcommon.h>
#include <stdio.h>
int main(int argc, char **argv) {
    if (gtk_get_major_version() != 3 || !FcInit()) return 1;
    FcPattern *pattern = FcNameParse((const FcChar8 *)"sans");
    FcConfigSubstitute(NULL, pattern, FcMatchPattern);
    FcDefaultSubstitute(pattern);
    FcResult result;
    FcPattern *font = FcFontMatch(NULL, pattern, &result);
    if (!font) return 2;
    FcPatternDestroy(font);
    FcPatternDestroy(pattern);
    struct xkb_context *context = xkb_context_new(XKB_CONTEXT_NO_FLAGS);
    if (!context) return 3;
    struct xkb_keymap *keymap = xkb_keymap_new_from_names(context, NULL, XKB_KEYMAP_COMPILE_NO_FLAGS);
    if (!keymap) return 4;
    xkb_keymap_unref(keymap);
    xkb_context_unref(context);
    puts("GTK and fontconfig runtime passed");
    for (int i = 1; i < argc; i++) printf("argument: %s\\n", argv[i]);
    return 0;
}
''')
            flags = output(["pkg-config", "--cflags", "--libs", "gtk+-3.0", "fontconfig", "xkbcommon"])
            binary = cls.base / "fixture"
            subprocess.run(["cc", str(source), "-o", str(binary), *shlex.split(flags)],
                           check=True, stdout=log, stderr=subprocess.STDOUT)
            font = output(["fc-match", "--format=%{file}", "sans"])
            xkb_root = output(["pkg-config", "--variable=xkb_base", "xkeyboard-config"]).strip()
            subprocess.run([sys.executable, str(ROOT / "scripts/bundle-linux-background.py"),
                            "--binary", str(binary), "--output", str(cls.package), "--font", font,
                            "--xkb-root", xkb_root],
                           check=True, stdout=log, stderr=subprocess.STDOUT)

    def setUp(self) -> None:
        self.scratch_case = tempfile.TemporaryDirectory(prefix="linux background case ")
        self.addCleanup(self.scratch_case.cleanup)
        self.work = Path(self.scratch_case.name)
        self.payload = self.work / "payload"
        shutil.copytree(self.package, self.payload)
        # Pinned XKB directories retain the store's read-only mode. These are
        # disposable copies used for negative controls, never the store itself.
        for directory, _, _ in os.walk(self.payload):
            Path(directory).chmod(0o755)
        self.log = tempfile.NamedTemporaryFile(
            mode="w", prefix=f"{self._testMethodName}.", suffix=".log", dir=LOG_DIR, delete=False
        )
        self.addCleanup(self.log.close)

    def run_command(self, command: list[str], *, env=None) -> subprocess.CompletedProcess[str]:
        self.log.write(f"command: {shlex.join(command)}\n")
        result = subprocess.run(command, text=True, capture_output=True, env=env)
        self.log.write(f"exit: {result.returncode}\n{result.stdout}{result.stderr}\n")
        self.log.flush()
        return result

    def verify(self, *extra: str) -> subprocess.CompletedProcess[str]:
        return self.run_command([sys.executable, str(VERIFY), "verify", "--package", str(self.payload),
                                 "--arch", ARCH, *extra])

    def update_manifest_hash(self, filename: str) -> None:
        runtime = self.payload / "lib/ah-background"
        manifest_path = runtime / "runtime.json"
        manifest = json.loads(manifest_path.read_text())
        with (runtime / filename).open("rb") as stream:
            manifest["files"][filename] = hashlib.file_digest(stream, "sha256").hexdigest()
        manifest_path.write_text(json.dumps(manifest))

    def run_without_host_libraries(self) -> subprocess.CompletedProcess[str]:
        shell = shutil.which("busybox")
        self.assertIsNotNone(shell, "the dev shell must provide static BusyBox")
        interpreter = subprocess.run(["patchelf", "--print-interpreter", shell], capture_output=True)
        self.assertNotEqual(interpreter.returncode, 0, "BusyBox must be static for the empty-root check")
        return self.run_command([
            "bwrap", "--unshare-all", "--die-with-parent", "--ro-bind", str(self.payload), "/payload",
            "--ro-bind", shell, "/bin/sh", "--symlink", "/bin/sh", "/bin/dirname",
            "--proc", "/proc", "--dev", "/dev", "--tmpfs", "/tmp",
            "--chdir", "/tmp", "--clearenv", "--setenv", "XDG_CACHE_HOME", "/tmp/cache",
            "--setenv", "PATH", "/bin", "--", "/payload/bin/ah-background",
        ])

    def test_portable_runtime_runs_without_a_nix_store_or_host_libraries(self) -> None:
        self.assertEqual(self.verify().returncode, 0)
        result = self.run_without_host_libraries()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("GTK and fontconfig runtime passed", result.stdout)

    def test_helper_stage_rejects_empty_or_invalid_channels_before_any_build(self) -> None:
        for architecture, mode in (("x64", ()), ("arm64", ()), ("x64", ("--background-only",))):
            for channel in ("", "invalid-channel"):
                with self.subTest(architecture=architecture, mode=mode, channel=channel):
                    environment = {**os.environ, "AH_BUILD_CHANNEL": channel,
                                   "CARGO_TARGET_DIR": str(self.work / "missing Cargo outputs")}
                    result = self.run_command(["bash", str(ROOT / "scripts/stage-linux-cli-binaries.sh"),
                                               architecture, *mode], env=environment)
                    self.assertEqual(result.returncode, 2)
                    self.assertIn("Unsupported AH_BUILD_CHANNEL:", result.stderr)
                    self.assertNotIn("Missing executable Cargo output:", result.stderr)

    def test_keyboard_data_and_launcher_environment_are_required_at_runtime(self) -> None:
        launcher = self.payload / "bin/ah-background"
        original = launcher.read_text()
        launcher.write_text(original.replace('export XKB_CONFIG_ROOT="$runtime/xkb"\n', ''))
        self.assertNotEqual(launcher.read_text(), original)
        result = self.run_without_host_libraries()
        self.assertEqual(result.returncode, 4, result.stderr)
        launcher.write_text(original)
        (self.payload / "lib/ah-background/xkb/rules/evdev").unlink()
        result = self.run_without_host_libraries()
        self.assertEqual(result.returncode, 4, result.stderr)

    def test_staging_replaces_stale_output_and_preserves_full_runtime(self) -> None:
        destination = self.work / "staged output with spaces"
        destination.mkdir()
        (destination / "stale").write_text("previous build")
        result = self.run_command([sys.executable, str(VERIFY), "stage", "--package", str(self.payload),
                                  "--arch", ARCH, "--destination", str(destination)])
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertFalse((destination / "stale").exists())
        for path in self.payload.rglob("*"):
            if path.is_file():
                self.assertEqual(path.read_bytes(), (destination / path.relative_to(self.payload)).read_bytes())
        self.assertEqual(self.run_command([str(destination / "bin/ah-background")]).returncode, 0)

    def test_missing_helper_or_runtime_fails_before_replacing_stale_stage(self) -> None:
        destination = self.work / "old stage"
        destination.mkdir()
        sentinel = destination / "old"
        sentinel.write_text("preserved")
        for relative in ("bin/ah-background", "lib/ah-background/ah-background",
                         "lib/ah-background/libgtk-3.so.0", "lib/ah-background/libfontconfig.so.1",
                         "lib/ah-background/ld.so"):
            with self.subTest(missing=relative):
                file = self.payload / relative
                saved = file.read_bytes()
                file.unlink()
                result = self.run_command([sys.executable, str(VERIFY), "stage", "--package", str(self.payload),
                                          "--arch", ARCH, "--destination", str(destination)])
                self.assertNotEqual(result.returncode, 0)
                self.assertEqual(sentinel.read_text(), "preserved")
                file.write_bytes(saved)
                file.chmod(0o755)

    def test_nix_rpath_is_rejected_even_with_a_matching_manifest(self) -> None:
        binary = self.payload / "lib/ah-background/ah-background"
        subprocess.run(["patchelf", "--set-rpath", "/nix/store/forbidden/lib", str(binary)], check=True)
        self.update_manifest_hash("ah-background")
        result = self.verify()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("Nix store rpath", result.stderr)

    def test_unbundled_dependency_is_rejected_even_with_a_matching_manifest(self) -> None:
        binary = self.payload / "lib/ah-background/ah-background"
        subprocess.run(["patchelf", "--add-needed", "lib-unbundled.so", str(binary)], check=True)
        self.update_manifest_hash("ah-background")
        result = self.verify()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("unbundled dependency", result.stderr)

    def test_wrong_architecture_is_rejected(self) -> None:
        other = "arm64" if ARCH == "x64" else "x64"
        result = self.verify("--arch", other)
        self.assertNotEqual(result.returncode, 0)
        manifest_path = self.payload / "lib/ah-background/runtime.json"
        manifest = json.loads(manifest_path.read_text())
        manifest["architecture"] = other
        manifest_path.write_text(json.dumps(manifest))
        result = self.verify("--arch", other)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("wrong ELF architecture", result.stderr)

    def test_runtime_directory_cannot_be_a_link_to_the_build_host(self) -> None:
        runtime = self.payload / "lib/ah-background"
        moved = self.work / "host-runtime"
        runtime.rename(moved)
        runtime.symlink_to(moved, target_is_directory=True)
        result = self.verify()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("runtime directory is a symlink", result.stderr)

    def test_login_registration_uses_launcher_instead_of_elf_loader(self) -> None:
        launcher = self.payload / "bin/ah-background"
        result = self.run_command([str(launcher), "install"])
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn(f"argument: install\nargument: --binary\nargument: {launcher}\n", result.stdout)
        result = self.run_command([str(launcher), "install", "--binary", "/explicit/launcher"])
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("argument: install\nargument: --binary\nargument: /explicit/launcher\n", result.stdout)
        self.assertNotIn(f"argument: {launcher}", result.stdout)

    def test_electron_resource_layout_is_verified_and_launcher_runs(self) -> None:
        (self.payload / "bin").rename(self.payload / "cli")
        self.assertEqual(self.verify("--launcher-directory", "cli").returncode, 0)
        result = self.run_command([str(self.payload / "cli/ah-background")])
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("GTK and fontconfig runtime passed", result.stdout)

    def test_actual_afterpack_hook_rejects_missing_runtime(self) -> None:
        # Use the real pinned Electron image: the hook must still flip its
        # fuses, then invoke the verifier against the assembled resources.
        app = self.work / "app"
        app.mkdir()
        shutil.copyfile(ROOT / "node_modules/electron/dist/electron", app / "agent-harbor")
        # electron-builder ships it executable; the renamed file keeps the mode.
        (app / "agent-harbor").chmod(0o755)
        resources = app / "resources"
        shutil.copytree(self.payload, resources)
        (resources / "bin").rename(resources / "cli")
        script = '''const hook = require(process.argv[1]);
hook.default({electronPlatformName: 'linux', arch: Number(process.argv[4]),
  appOutDir: process.argv[2], packager: {projectDir: process.argv[3],
    executableName: 'agent-harbor', appInfo: {productFilename: 'Agent Harbor'}}
}).catch(error => { console.error(error); process.exitCode = 1; });'''
        command = ["node", "-e", script, str(ROOT / "electron-app/build-resources/afterPack.cjs"),
                   str(app), str(ROOT / "electron-app"), "1" if ARCH == "x64" else "3"]
        self.assertEqual(self.run_command(command).returncode, 0)
        (resources / "lib/ah-background/libgtk-3.so.0").unlink()
        result = self.run_command(command)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("libgtk-3.so.0", result.stderr)

    def run_afterpack(self, app: Path, executable: str) -> subprocess.CompletedProcess[str]:
        script = '''const hook = require(process.argv[1]);
hook.default({electronPlatformName: 'linux', arch: Number(process.argv[4]),
  appOutDir: process.argv[2], packager: {projectDir: process.argv[3],
    executableName: process.argv[5], appInfo: {productFilename: 'Agent Harbor'}}
}).catch(error => { console.error(error); process.exitCode = 1; });'''
        return self.run_command(["node", "-e", script, str(ROOT / "electron-app/build-resources/afterPack.cjs"),
                                 str(app), str(ROOT / "electron-app"), "1" if ARCH == "x64" else "3", executable])

    def electron_layout(self) -> Path:
        """A linux-unpacked tree: the real pinned Electron and the fixture runtime."""
        app = self.work / "Agent Harbor"
        app.mkdir()
        shutil.copyfile(ROOT / "node_modules/electron/dist/electron", app / "agent-harbor-gui")
        (app / "agent-harbor-gui").chmod(0o755)
        resources = app / "resources"
        shutil.copytree(self.payload, resources)
        (resources / "bin").rename(resources / "cli")
        return app

    def hardened_fuse_wire(self) -> str:
        # The hook's own source of truth, mapped onto the wire indices by the
        # installed @electron/fuses, exactly as the hook passes it to verify.
        result = self.run_command(["node", "-e", "console.log(JSON.stringify(require(process.argv[1]).hardenedFuseWire()))",
                                   str(ROOT / "electron-app/build-resources/flip-fuses.cjs")])
        self.assertEqual(result.returncode, 0, result.stderr)
        return result.stdout.strip()

    def verify_app(self, app: Path, executable: str = "agent-harbor-gui") -> subprocess.CompletedProcess[str]:
        return self.verify("--launcher-directory", "cli", "--app-directory", str(app), "--executable", executable,
                           "--dispatcher", str(DISPATCHER), "--electron-fuses", self.hardened_fuse_wire())

    def test_afterpack_installs_the_appimage_dispatcher_beside_the_fused_electron(self) -> None:
        # specs/Agent-Harbor-GUI.md § "Background Process Login Start From an
        # AppImage", Option 1: AppRun execs agent-harbor-gui, which must be the
        # dispatcher, with the fused Electron renamed beside it.
        app = self.electron_layout()
        original = (ROOT / "node_modules/electron/dist/electron").read_bytes()
        self.payload = app / "resources"
        result = self.run_afterpack(app, "agent-harbor-gui")
        self.assertEqual(result.returncode, 0, result.stderr)
        dispatcher, electron = app / "agent-harbor-gui", app / "agent-harbor-gui.bin"
        self.assertEqual(dispatcher.read_bytes(), DISPATCHER.read_bytes())
        self.assertTrue(os.access(dispatcher, os.X_OK))
        self.assertTrue(os.access(electron, os.X_OK))
        fused = electron.read_bytes()
        self.assertEqual(fused[:4], b"\x7fELF")
        # Same size, and only the fuse wire differs: the rename came after the flip.
        self.assertEqual(len(fused), len(original))
        self.assertNotEqual(fused, original)
        self.assertEqual(self.verify_app(app).returncode, 0)
        # A second run (electron-builder never does one, the tests below do)
        # leaves the same files.
        self.assertEqual(self.run_afterpack(app, "agent-harbor-gui").returncode, 0)
        self.assertEqual(dispatcher.read_bytes(), DISPATCHER.read_bytes())
        self.assertEqual(electron.read_bytes(), fused)

        # The real dispatcher then starts the real bundled launcher from the
        # same tree, with the image's own ah, and no Electron.
        environment = {**os.environ, "APPIMAGE": str(self.work / "Agent Harbor-0.6.17.AppImage"),
                       "APPIMAGELAUNCHER_DISABLE": "1"}
        result = self.run_command([str(dispatcher), "--background-process", "probe argument"], env=environment)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("GTK and fontconfig runtime passed", result.stdout)
        self.assertIn("argument: probe argument\n", result.stdout)
        self.assertNotIn("argument: --background-process", result.stdout)

    def test_verify_rejects_a_tree_without_the_dispatcher_or_with_unflipped_fuses(self) -> None:
        app = self.electron_layout()
        self.payload = app / "resources"
        self.assertEqual(self.run_afterpack(app, "agent-harbor-gui").returncode, 0)
        dispatcher, electron = app / "agent-harbor-gui", app / "agent-harbor-gui.bin"
        script, fused = dispatcher.read_bytes(), electron.read_bytes()

        # Today's tree: the Electron ELF under the name AppRun execs.
        electron.rename(dispatcher)
        result = self.verify_app(app)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("dispatcher", result.stderr)

        dispatcher.write_bytes(script)
        dispatcher.chmod(0o755)
        electron.write_bytes((ROOT / "node_modules/electron/dist/electron").read_bytes())
        electron.chmod(0o755)
        result = self.verify_app(app)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("fuse", result.stderr)

        electron.write_bytes(fused)
        dispatcher.write_text(script.decode().replace("--background-process", "--background"))
        result = self.verify_app(app)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("dispatcher", result.stderr)

        dispatcher.write_bytes(script)
        dispatcher.chmod(0o644)
        result = self.verify_app(app)
        self.assertNotEqual(result.returncode, 0)

    def test_existing_electron_fuse_contract(self) -> None:
        result = self.run_command(["node", str(ROOT / "electron-app/build-resources/fuses.config.check.cjs")])
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("8 checks passed", result.stdout)

    def test_static_test_shell_does_not_shadow_real_debian_packaging_tools(self) -> None:
        # The static shell is only for the empty-root runtime test. Publishing
        # BusyBox's other applets on PATH replaces dpkg-deb with an extractor
        # that cannot build the installers electron-builder asks it to create.
        package = self.work / "deb source"
        control = package / "DEBIAN/control"
        control.parent.mkdir(parents=True)
        control.write_text("Package: bpp-runtime-test\nVersion: 1\nArchitecture: all\n"
                           "Maintainer: BPP Test <test@example.invalid>\n"
                           "Description: Private packaging-tool regression fixture\n")
        payload = package / "usr/share/bpp-runtime-test/payload"
        payload.parent.mkdir(parents=True)
        payload.write_text("real dpkg build and extraction\n")
        archive = self.work / "fixture.deb"
        result = self.run_command(["dpkg-deb", "--root-owner-group", "--build", str(package), str(archive)])
        self.assertEqual(result.returncode, 0, result.stderr)
        extracted = self.work / "extracted deb"
        result = self.run_command(["dpkg-deb", "--extract", str(archive), str(extracted)])
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual((extracted / "usr/share/bpp-runtime-test/payload").read_bytes(), payload.read_bytes())

    def test_both_release_recipes_stage_the_architecture_specific_runtime(self) -> None:
        config = self.run_command([
            "node", "-e",
            "const fs = require('fs'); const yaml = require('yaml'); "
            "console.log(JSON.stringify(yaml.parse(fs.readFileSync(process.argv[1], 'utf8')).linux.extraResources));",
            str(ROOT / "electron-app/electron-builder.yml"),
        ])
        self.assertEqual(config.returncode, 0, config.stderr)
        resources = json.loads(config.stdout)
        for destination in ("cli/ah-background", "lib/ah-background"):
            entries = [entry for entry in resources if entry["to"] == destination]
            self.assertEqual(len(entries), 1)
            self.assertIn("/electron-linux/${arch}/ah-background/", entries[0]["from"])
        for arch in ("x64", "arm64"):
            with self.subTest(arch=arch):
                result = self.run_command(["just", "--justfile", str(ROOT / "Justfile"),
                                           "--working-directory", str(ROOT), "--dry-run",
                                           f"build-electron-linux-{arch}"])
                self.assertEqual(result.returncode, 0, result.stderr)
                lines = result.stderr.splitlines()
                cargo = [i for i, line in enumerate(lines) if "cargo build --release" in line]
                stage = next(i for i, line in enumerate(lines) if "scripts/stage-linux-cli-binaries.sh" in line)
                package = next(i for i, line in enumerate(lines) if "yarn electron-builder" in line)
                if arch == "x64":
                    # BPP-M2m deliverable 7: the x64 recipe stages the portable
                    # musl CLI over every glibc Cargo output, so it builds none
                    # and stages the Background Process alone.
                    self.assertEqual(cargo, [])
                    self.assertEqual(shlex.split(lines[stage]),
                                     ["bash", str(ROOT / "scripts/stage-linux-cli-binaries.sh"), arch,
                                      "--background-only"])
                else:
                    self.assertEqual(len(cargo), 1)
                    self.assertEqual(shlex.split(lines[stage]),
                                     ["bash", str(ROOT / "scripts/stage-linux-cli-binaries.sh"), arch])
                    self.assertLess(cargo[0], stage)
                self.assertLess(stage, package)
                words = shlex.split(lines[package])
                planned = self.planned_electron_targets(words[words.index("electron-builder") + 1:])
                self.assertEqual(set(planned), {arch}, "an arch-specific recipe must not expand the other YAML arch")
                # BPP-M2p (PKG-AREQ10): the AppImage is electron-builder's only
                # Linux output; the nFPM agent-harbor package carries the app.
                self.assertEqual({name.lower() for name in planned[arch]}, {"appimage"})

    def planned_electron_targets(self, arguments: list[str]) -> dict[str, list[str]]:
        # Run the installed builder's actual CLI parser, normalizer and target
        # planner with the repository's YAML data. No target-selection logic is
        # copied into this test, and no artifact producer is replaced.
        script = '''const fs = require('fs');
const yaml = require('yaml');
const yargs = require('yargs/yargs');
const {configureBuildCommand, normalizeOptions} = require('electron-builder/out/builder');
const {computeArchToTargetNamesMap} = require('app-builder-lib/out/targets/targetFactory');
const {Platform} = require('app-builder-lib');
const {Arch} = require('builder-util');
const config = yaml.parse(fs.readFileSync(process.argv[1], 'utf8'));
const parser = yargs(JSON.parse(process.argv[2])).parserConfiguration({'camel-case-expansion': false});
const raw = normalizeOptions(configureBuildCommand(parser).exitProcess(false).parse()).targets.get(Platform.LINUX);
const planned = computeArchToTargetNamesMap(raw, {platformSpecificBuildOptions: config.linux}, Platform.LINUX);
console.log(JSON.stringify(Object.fromEntries([...planned].map(([arch, formats]) => [Arch[arch], formats]))));'''
        result = self.run_command(["node", "-e", script, str(ROOT / "electron-app/electron-builder.yml"),
                                   json.dumps(arguments)])
        self.assertEqual(result.returncode, 0, result.stderr)
        return json.loads(result.stdout)

    def desktop_entry(self, target: str) -> dict[str, str]:
        # The installed builder's own .desktop rendering (AppImageTarget's
        # entry), fed the
        # repository's YAML through a data-only packager: the fields below are
        # the ones computeDesktopEntry reads. Nothing of the rendering is copied.
        script = '''const fs = require('fs');
const yaml = require('yaml');
const {deepAssign} = require('builder-util-runtime');
const {LinuxTargetHelper} = require('app-builder-lib/out/targets/LinuxTargetHelper');
const AppImageTarget = require('app-builder-lib/out/targets/appimage/AppImageTarget').default;
const config = yaml.parse(fs.readFileSync(process.argv[1], 'utf8'));
const packager = {
  config,
  platformSpecificBuildOptions: config.linux,
  executableName: 'agent-harbor-gui',
  appInfo: {productName: config.productName, sanitizedProductName: config.productName, buildVersion: '0.6.17',
            description: ''},
  info: {metadata: {}},
  fileAssociations: [],
};
const helper = new LinuxTargetHelper(packager);
const entry = process.argv[2] === 'appImage'
  ? new AppImageTarget(null, packager, helper, '/nonexistent').desktopEntry.value
  : helper.computeDesktopEntry(deepAssign({}, config.linux, config[process.argv[2]]));
entry.then(text => console.log('DESKTOP-ENTRY ' + JSON.stringify(text)));'''
        result = self.run_command(["node", "-e", script, str(ROOT / "electron-app/electron-builder.yml"), target],
                                  env={**os.environ, "NODE_PATH": str(ROOT / "node_modules")})
        self.assertEqual(result.returncode, 0, result.stderr)
        # The builder logs its warnings (desktopName unset) on stdout too.
        line = next(line for line in result.stdout.splitlines() if line.startswith("DESKTOP-ENTRY "))
        text = json.loads(line.removeprefix("DESKTOP-ENTRY "))
        lines = text.splitlines()
        self.assertEqual(lines[0], "[Desktop Entry]")
        return dict(line.split("=", 1) for line in lines[1:] if line)

    def test_desktop_entry_keeps_the_keys_electron_builder_25_wrote(self) -> None:
        # electron-builder 26 reads the [Desktop Entry] keys from
        # linux.desktop.entry (spec D5). The protocol handler depends on
        # MimeType. The expected values are those of the 0.6.17 AppImage's
        # .desktop, built by 25.1.8 (Comment aside: 26 escapes its newlines).
        common = {
            "Name": "Agent Harbor",
            "Terminal": "false",
            "Type": "Application",
            "Icon": "agent-harbor-gui",
            "StartupWMClass": "agent-harbor",
            "MimeType": "x-scheme-handler/agent-harbor;",
            "Categories": "Development;",
            "Keywords": "agent;harbor;ai;workspace;sandbox;",
        }
        # electron-builder builds no .deb since BPP-M2p; the nFPM package's
        # entry is packaging/nfpm/desktop/agent-harbor.desktop.
        for target, exec_line in (("appImage", "AppRun --no-sandbox %U"),):
            with self.subTest(target=target):
                entry = self.desktop_entry(target)
                for key, value in common.items():
                    self.assertEqual(entry.get(key), value, key)
                self.assertEqual(entry.get("Exec"), exec_line)
                self.assertTrue(entry.get("Comment", "").startswith("Agent Harbor is a desktop application"))

    def test_generic_linux_recipe_keeps_both_configured_architectures(self) -> None:
        result = self.run_command(["just", "--justfile", str(ROOT / "Justfile"),
                                   "--working-directory", str(ROOT), "--dry-run", "build-electron-linux"])
        self.assertEqual(result.returncode, 0, result.stderr)
        line = next(line for line in result.stderr.splitlines() if "yarn electron-builder" in line)
        words = shlex.split(line)
        planned = self.planned_electron_targets(words[words.index("electron-builder") + 1:])
        self.assertEqual(set(planned), {"x64", "arm64"})
        for formats in planned.values():
            self.assertEqual({name.lower() for name in formats}, {"appimage"})


if __name__ == "__main__":
    LOG_DIR.mkdir(parents=True, exist_ok=True)
    with tempfile.NamedTemporaryFile(mode="w", prefix="linux-background-packaging.", suffix=".log",
                                     dir=LOG_DIR, delete=False) as log:
        result = unittest.TextTestRunner(stream=log, verbosity=2).run(
            unittest.defaultTestLoader.loadTestsFromTestCase(LinuxBackgroundPackaging))
        log.flush()
        print(f"Linux background packaging: {'passed' if result.wasSuccessful() else 'FAILED'}; "
              f"{result.testsRun} tests; log: {log.name} ({Path(log.name).stat().st_size} bytes)")
        if not result.wasSuccessful():
            print(f"Fixture build log: {LinuxBackgroundPackaging.build_log}")
            for test, _ in result.errors + result.failures:
                case = getattr(test, "test_case", test)
                if hasattr(case, "log"):
                    path = Path(case.log.name)
                    print(f"  {path} ({path.stat().st_size} bytes)")
        sys.exit(0 if result.wasSuccessful() else 1)
