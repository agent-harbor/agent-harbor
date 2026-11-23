#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""agent-harbor on a headless host without the desktop stack (BPP-M2p).

specs/Packaging.md § Package Hierarchy (last paragraph) and § System
Dependencies (approved by Zahary Karadjov, 2026-11-21,
bpp-answers-2026-11-21d.md): the Electron runtime libraries are hard
dependencies of `agent-harbor`, the desktop-automation stack (sway, ffmpeg,
tesseract) and chromium are only recommended, and `ah` starts without them.
A command that needs the automation host fails with a message that names what
is missing: the app, a library, or `sway` on a host without a display.
`ah health` lists the same.

In debian:12 (apt, `--no-install-recommends`) and fedora:41 (dnf,
`install_weak_deps=False`) this test installs the three nFPM packages built
from the repository's configs and checks that:

- sway, ffmpeg, tesseract and chromium are absent;
- `ah --version` and `oq --version` work, and `ah daemon status` reports that
  no daemon is running;
- `ah browser eval` fails with exit 1 and a message naming `sway` (no
  DISPLAY, no WAYLAND_DISPLAY), and `ah health --checks automation-host`
  names it too;
- with one Electron library deleted, `ah browser eval` names that library,
  and `ah health` lists both the library and `sway`.

Opt-in: AH_NATIVE_LINUX_HEADLESS_TEST=1, with docker and network access (the
package managers resolve the hard dependencies from the distributions'
repositories). Without it the test is skipped. Containers are created by this
test and removed by their IDs.

Mock justification:
- `ah` is this checkout's debug build (`cargo build -p ah-cli --bin ah`,
  AH_HEADLESS_AH_BIN), linked against the Nix store, so the container mounts
  /nix/store read-only. Nothing on the container's PATH comes from the store:
  `ldd`, the libraries it resolves and the absence of sway are the
  distribution's. A release `ah` is static and would need no mount; what is
  under test is the package's dependency tiers and `ah`'s diagnosis inside
  a distribution that lacks the desktop stack, not how `ah` is linked.
- The Electron app is the real Electron runtime from node_modules/electron/dist
  (AH_HEADLESS_ELECTRON_DIR) with its executable renamed `agent-harbor-gui`,
  as electron-builder names it. It is never started: the loader listing reads
  its real NEEDED entries against the distribution's libraries.
- `oq` is the dev shell's (also from the store). The other payload binaries
  are tests/lib/nfpm_packages.py's stand-ins; no step runs them.
"""

from __future__ import annotations

import os
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "tests/lib"))
from nfpm_packages import build, config_text, require_tools, stage  # noqa: E402

ENABLED = os.environ.get("AH_NATIVE_LINUX_HEADLESS_TEST") == "1"
NAMES = ("agent-harbor", "agent-harbor-fs", "agent-harbor-ai-tools")
# The library the second half deletes: a NEEDED entry of every Electron build,
# from a package the hard tier installs (libasound2 / alsa-lib).
DELETED_LIBRARY = "libasound.so.2"
APP = "/var/lib/agent-harbor/current/opt/agent-harbor/electron/agent-harbor-gui"

IMAGES = {
    "deb": ("debian:12",
            "apt-get update -qq && DEBIAN_FRONTEND=noninteractive apt-get install -y -qq "
            "--no-install-recommends /pkgs/*.deb"),
    "rpm": ("fedora:41",
            "dnf install -y -q --setopt=install_weak_deps=False /pkgs/*.rpm"),
}

# Run as a headless login (an ssh session) would: no display, the
# distribution's PATH, and the per-user runtime directory systemd-logind
# creates (`ah browser` keeps its automation sessions there).
CHECKS = r"""
set +e
unset DISPLAY WAYLAND_DISPLAY
export HOME=/root XDG_RUNTIME_DIR=/run/user/0
mkdir -p -m 0700 "$XDG_RUNTIME_DIR"
for tool in sway ffmpeg tesseract chromium chromium-browser; do
  if command -v "$tool" >/dev/null 2>&1; then echo "PRESENT $tool"; fi
done
ah --version >/tmp/version.out 2>&1; echo "VERSION_EXIT $?"
ah daemon status >/tmp/daemon.out 2>&1; echo "DAEMON_EXIT $?"
oq --version >/tmp/oq.out 2>&1; echo "OQ_EXIT $?"
echo "--- daemon"; cat /tmp/daemon.out
timeout 120 ah browser eval --url about:blank --js 1 >/tmp/browser.out 2>&1; echo "BROWSER_EXIT $?"
echo "--- browser"; cat /tmp/browser.out
ah health --checks automation-host --json >/tmp/health.out 2>/tmp/health.err; echo "HEALTH_EXIT $?"
echo "--- health"; cat /tmp/health.out
"""


def container_run(image: str, mounts: dict[Path, str], script: str) -> subprocess.CompletedProcess[str]:
    volumes = [arg for source, target in mounts.items() for arg in ("-v", f"{source}:{target}:ro")]
    created = subprocess.run(["docker", "create", *volumes, image, "sleep", "3600"],
                             capture_output=True, text=True)
    if created.returncode:
        raise AssertionError(f"docker create {image} failed: {created.stderr}")
    container = created.stdout.strip()
    try:
        subprocess.run(["docker", "start", container], capture_output=True, text=True, check=True)
        return subprocess.run(["docker", "exec", container, "sh", "-c", script], capture_output=True,
                              text=True, timeout=1800)
    finally:
        subprocess.run(["docker", "rm", "-f", container], capture_output=True, check=False)


def electron_tree(work: Path) -> Path:
    source = Path(os.environ.get("AH_HEADLESS_ELECTRON_DIR", ROOT / "node_modules/electron/dist"))
    if not (source / "electron").is_file():
        raise AssertionError(f"no Electron runtime at {source}: set AH_HEADLESS_ELECTRON_DIR")
    tree = work / "electron-tree"
    shutil.copytree(source, tree, symlinks=True)
    (tree / "electron").rename(tree / "agent-harbor-gui")
    return tree


def real_binary(variable: str, program: str) -> Path:
    value = os.environ.get(variable) or shutil.which(program)
    if not value or not Path(value).is_file():
        raise AssertionError(f"set {variable} to a built {program}")
    return Path(value).resolve()


@unittest.skipUnless(ENABLED, "set AH_NATIVE_LINUX_HEADLESS_TEST=1 (needs docker and network)")
class HeadlessPackageTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        require_tools("nfpm", "docker")
        cls.work = Path(tempfile.mkdtemp(prefix="ah-headless-"))
        variables = stage(cls.work / "payload")
        bindir = Path(variables["BINDIR"])
        for name, variable in (("ah", "AH_HEADLESS_AH_BIN"), ("oq", "AH_HEADLESS_OQ_BIN")):
            (bindir / name).unlink()
            shutil.copy2(real_binary(variable, name), bindir / name)
            (bindir / name).chmod(0o755)
        variables["ELECTRON_DIR"] = str(electron_tree(cls.work))
        cls.packages: dict[str, Path] = {}
        for packager in IMAGES:
            directory = cls.work / packager
            directory.mkdir()
            for name in NAMES:
                # gzip instead of the release's xz: the Electron tree makes an
                # xz build take minutes, and the compression is not under test.
                text = config_text(name, variables).replace("compression: xz", "compression: gzip")
                package = build(text, packager, cls.work / f"{packager}-{name}")
                shutil.move(str(package), directory / package.name)
            cls.packages[packager] = directory

    @classmethod
    def tearDownClass(cls) -> None:
        shutil.rmtree(cls.work, ignore_errors=True)

    def run_case(self, packager: str) -> None:
        image, install = IMAGES[packager]
        mounts = {self.packages[packager]: "/pkgs", Path("/nix/store"): "/nix/store"}
        deleted = (f'lib=$(ldd {APP} | awk \'$1 == "{DELETED_LIBRARY}" {{print $3}}\'); '
                   f'[ -n "$lib" ] && rm -f "$(readlink -f "$lib")" "$lib" && echo "DELETED $lib"\n')
        script = (f"{install} >/tmp/install.log 2>&1 || {{ cat /tmp/install.log; exit 3; }}\n"
                  f"echo '=== intact'\n{CHECKS}\necho '=== deleted'\n{deleted}{CHECKS}")
        result = container_run(image, mounts, script)
        output = result.stdout + result.stderr
        self.assertEqual(result.returncode, 0, output)
        intact, deleted_part = output.split("=== deleted", 1)

        for part in (intact, deleted_part):
            self.assertNotIn("PRESENT ", part, f"the desktop stack was installed:\n{part}")
            for marker in ("VERSION_EXIT 0", "OQ_EXIT 0", "HEALTH_EXIT 0", "BROWSER_EXIT 1"):
                self.assertIn(marker, part, part)
            # No daemon runs in the container: `ah daemon status` answers so
            # (exit 1), rather than failing to start.
            self.assertIn("DAEMON_EXIT 1", part, part)
            self.assertIn("not running", part.split("--- daemon", 1)[1], part)

        browser_intact = intact.split("--- browser", 1)[1].split("HEALTH_EXIT", 1)[0]
        self.assertIn("`sway`", browser_intact, intact)
        health_intact = intact.split("--- health", 1)[1]
        self.assertIn("automation-host.sway-missing", health_intact, intact)
        self.assertNotIn("automation-host.library-missing", health_intact, intact)
        self.assertNotIn("automation-host.app-missing", health_intact, intact)

        self.assertIn("DELETED ", deleted_part, f"{DELETED_LIBRARY} was not resolved before:\n{deleted_part}")
        browser_deleted = deleted_part.split("--- browser", 1)[1].split("HEALTH_EXIT", 1)[0]
        self.assertIn(DELETED_LIBRARY, browser_deleted, deleted_part)
        health_deleted = deleted_part.split("--- health", 1)[1]
        self.assertIn("automation-host.library-missing", health_deleted, deleted_part)
        self.assertIn(DELETED_LIBRARY, health_deleted, deleted_part)
        self.assertIn("automation-host.sway-missing", health_deleted, deleted_part)

    def test_debian_without_recommends(self) -> None:
        self.run_case("deb")

    def test_fedora_without_weak_dependencies(self) -> None:
        self.run_case("rpm")


if __name__ == "__main__":
    unittest.main()
