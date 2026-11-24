#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""The nFPM agent-harbor package installs the GUI's desktop integration (BPP-M2p).

specs/Packaging.md § Package Hierarchy (PKG-AREQ10; approved by Zahary
Karadjov, 2026-11-21, bpp-answers-2026-11-21d.md): electron-builder builds no
Linux .deb or .rpm, so `agent-harbor` installs the desktop integration that
electron-builder's packages did (their after-install.tpl and
after-remove.tpl, node_modules/app-builder-lib/templates/linux/):

- the desktop entry and its icons (hicolor, `Icon=agent-harbor`);
- `/usr/bin/agent-harbor-gui`, a launcher of the activated payload's app;
- a `chrome-sandbox` mode that suits the host: setuid root (4755) only where
  unprivileged user namespaces do not work, else 0755 (electron-builder's rule,
  https://github.com/electron/electron/issues/17972);
- the desktop and MIME databases (update-desktop-database,
  update-mime-database, where installed);
- an AppArmor profile where AppArmor is enabled and accepts it (Ubuntu
  24.04's kernel.apparmor_restrict_unprivileged_userns,
  https://ubuntu.com/blog/ubuntu-23-10-restricted-unprivileged-user-namespaces),
  removed on the final removal; electron-builder's stale
  /etc/apparmor.d/agent-harbor-gui for /opt/Agent Harbor/ is removed;
- on RPM, a %posttrans that restores /usr/bin/agent-harbor-gui: an upgrade from
  electron-builder's agent-harbor runs that package's %postun after this
  package's %post, and it removes the link.

The static cases build the real configs in all four formats and read them
back. With AH_NFPM_DESKTOP_CONTAINER_TEST=1 and docker, the packages are
installed with the real apt/dpkg (debian:12) and dnf/rpm (rockylinux:9) in
containers without network, created and removed by ID by this test.

Mock justification: the payloads are tests/lib/nfpm_packages.py's stand-ins;
the Electron executable is a shell script that prints how it was started,
because what is under test is the package's files and maintainer scripts, not
Electron (scripts/verify-electron-linux.sh starts the real app in the release).
In the containers, apparmor_status, apparmor_parser, update-desktop-database
and update-mime-database are logging stand-ins on PATH: a container cannot
load an AppArmor profile, and the images have no desktop-file-utils. The
electron-builder package the RPM upgrade starts from is built with nFPM from
electron-builder's own templates of this checkout, rendered as electron-builder
renders them, because its real package is only in an internal release.
"""

from __future__ import annotations

import os
import re
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent / "lib"))
from nfpm_packages import (PACKAGERS, ROOT, VERSION, Container, build, config_text, expand, files,  # noqa: E402
                           keep_only_own_depends, member, require_tools, stage)

ICON_SIZES = ("16x16", "24x24", "32x32", "48x48", "64x64", "128x128", "256x256", "512x512", "1024x1024")
ICONS = [f"usr/share/icons/hicolor/{size}/apps/agent-harbor.png" for size in ICON_SIZES]
GUI_LAUNCHER = "usr/bin/agent-harbor-gui"
DESKTOP_ENTRY = "usr/share/applications/agent-harbor.desktop"
APPARMOR_SOURCE = f"usr/lib/agent-harbor/pkg/{VERSION}/share/agent-harbor/apparmor/agent-harbor"
TEMPLATES = ROOT / "node_modules/app-builder-lib/templates/linux"
NAMES = ("agent-harbor", "agent-harbor-fs", "agent-harbor-ai-tools")


def rpm_scripts(package: Path) -> str:
    return subprocess.run(["rpm", "-qp", "--scripts", str(package)], capture_output=True, text=True,
                          check=True).stdout


class DesktopIntegrationStaticTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        require_tools("nfpm", "bsdtar", "dpkg-deb", "rpm")
        cls.work = Path(tempfile.mkdtemp(prefix="nfpm-desktop-"))
        variables = stage(cls.work / "stage")
        cls.packages = {packager: build(config_text("agent-harbor", variables), packager, cls.work / packager)
                        for packager in PACKAGERS}

    @classmethod
    def tearDownClass(cls) -> None:
        shutil.rmtree(cls.work, ignore_errors=True)

    def test_icons_launcher_desktop_entry_and_profile_in_every_format(self) -> None:
        for packager, package in self.packages.items():
            with self.subTest(packager=packager):
                listing = files(packager, package)
                for path in ICONS + [GUI_LAUNCHER, DESKTOP_ENTRY, APPARMOR_SOURCE]:
                    self.assertIn(path, listing)
                self.assertTrue(listing[GUI_LAUNCHER].endswith("rwxr-xr-x"), listing[GUI_LAUNCHER])
                # The icons are the app's own (electron-app/assets/icons), not stand-ins.
                self.assertEqual(member(packager, package, ICONS[-1]),
                                 (ROOT / "electron-app/assets/icons/1024x1024.png").read_bytes())

    def test_the_desktop_entry_starts_the_launcher_and_names_the_icon(self) -> None:
        entry = dict(line.split("=", 1) for line in
                     (ROOT / "packaging/nfpm/desktop/agent-harbor.desktop").read_text().splitlines() if "=" in line)
        self.assertEqual(entry["Icon"], "agent-harbor")
        self.assertEqual(entry["Exec"], "/usr/bin/agent-harbor-gui %U")
        self.assertIn("x-scheme-handler/agent-harbor", entry["MimeType"].split(";"))

    def test_the_profile_lets_the_payload_s_electron_create_user_namespaces(self) -> None:
        profile = (ROOT / "packaging/nfpm/desktop/apparmor/agent-harbor").read_text()
        self.assertIn("abi <abi/4.0>,", profile)
        self.assertRegex(profile, r'profile agent-harbor "?/\{var/lib/agent-harbor/versions,usr/lib/agent-harbor/pkg\}'
                                  r'/\*/opt/agent-harbor/electron/agent-harbor-gui\{,\.bin\}"? flags=\(unconfined\)')
        self.assertRegex(profile, r"\n\s*userns,\n")

    def test_only_the_rpm_has_the_posttrans_restore(self) -> None:
        scripts = rpm_scripts(self.packages["rpm"])
        self.assertIn("posttrans scriptlet", scripts)
        posttrans = scripts.split("posttrans scriptlet", 1)[1]
        self.assertIn("/usr/bin/agent-harbor-gui", posttrans)
        self.assertIn("ah-fs-snapshots-daemon.socket", posttrans)


def electron_builder_script(template: str) -> str:
    """electron-builder's Linux maintainer script, rendered for v0.6.17's app."""
    text = (TEMPLATES / template).read_text()
    return text.replace("${executable}", "agent-harbor-gui").replace("${sanitizedProductName}", "Agent Harbor")


ELECTRON_BUILDER_RPM = """\
name: agent-harbor
arch: amd64
version: 0.6.17
maintainer: 'stand-in <stand-in@example.invalid>'
description: electron-builder's agent-harbor, as its maintainer scripts go
contents:
  - src: {gui}
    dst: /opt/Agent Harbor/agent-harbor-gui
    file_info:
      mode: 0755
  - src: {gui}
    dst: /opt/Agent Harbor/chrome-sandbox
    file_info:
      mode: 0755
scripts:
  postinstall: {after_install}
  postremove: {after_remove}
"""

# The stand-in Electron executable: reports the path it was started from.
STUB_GUI = '#!/bin/sh\necho "stand-in electron $0 $*"\n'
# The payload `ah` postinstall.sh runs: `daemon activate-installed-version`
# records the version as current, as the real one does (current.json's root
# and version, which the stable launcher reads), and nothing else.
ACTIVATING_AH = """#!/bin/sh
while [ $# -gt 0 ]; do
  case "$1" in
  --installed-version-dir) dir="$2"; shift ;;
  --version-id) version="$2"; shift ;;
  --activation-store) store="$2"; shift ;;
  esac
  shift
done
printf '{"root": "%s", "version": "%s"}\\n' "$dir" "$version" > "$store/current.json"
"""
# Logging stand-ins for the tools a container cannot run for real.
STUB_TOOLS = {
    "apparmor_status": "exit 0",
    "apparmor_parser": 'echo "apparmor_parser $*" >> /tmp/tool-calls.log; exit 0',
    "update-desktop-database": 'echo "update-desktop-database $*" >> /tmp/tool-calls.log',
    "update-mime-database": 'echo "update-mime-database $*" >> /tmp/tool-calls.log',
    # No socket is enabled: `is-enabled` fails, everything else succeeds.
    "systemctl": 'echo "systemctl $*" >> /tmp/tool-calls.log; [ "$1" != is-enabled ]',
}


@unittest.skipUnless(os.environ.get("AH_NFPM_DESKTOP_CONTAINER_TEST") == "1",
                     "set AH_NFPM_DESKTOP_CONTAINER_TEST=1 to install with the real package managers")
class DesktopIntegrationContainerTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        require_tools("nfpm", "docker")
        cls.work = Path(tempfile.mkdtemp(prefix="nfpm-desktop-container-"))
        variables = dict(stage(cls.work / "stage", ah_script=ACTIVATING_AH), VERSION="0.6.18")
        electron = Path(variables["ELECTRON_DIR"])
        (electron / "agent-harbor-gui").write_text(STUB_GUI)
        (electron / "chrome-sandbox").write_text("stand-in chrome-sandbox\n")
        for path in electron.iterdir():
            path.chmod(0o755)
        for packager in ("deb", "rpm"):
            for name in NAMES:
                build(keep_only_own_depends(config_text(name, variables)), packager, cls.work / packager / "new" / name)
        # Negative control: the same agent-harbor without its RPM %posttrans.
        without = re.sub(r"\n  scripts:\n    posttrans: .*\n", "\n", config_text("agent-harbor", variables))
        assert without != config_text("agent-harbor", variables), "the rpm posttrans entry was not found"
        build(keep_only_own_depends(without), "rpm", cls.work / "rpm" / "no-posttrans" / "agent-harbor")
        # electron-builder's agent-harbor 0.6.17, as YUM served it.
        scripts = cls.work / "electron-builder-scripts"
        scripts.mkdir()
        for template in ("after-install.tpl", "after-remove.tpl"):
            (scripts / template).write_text(electron_builder_script(template))
        gui = cls.work / "electron-builder-gui"
        gui.write_text(STUB_GUI)
        build(ELECTRON_BUILDER_RPM.format(gui=gui, after_install=scripts / "after-install.tpl",
                                          after_remove=scripts / "after-remove.tpl"),
              "rpm", cls.work / "rpm" / "electron-builder" / "agent-harbor")
        tools = cls.work / "tools"
        tools.mkdir()
        for tool, body in STUB_TOOLS.items():
            (tools / tool).write_text(f"#!/bin/sh\n{body}\n")
            (tools / tool).chmod(0o755)

    @classmethod
    def tearDownClass(cls) -> None:
        shutil.rmtree(cls.work, ignore_errors=True)

    def container(self, image: str, packager: str, options: tuple[str, ...] = ()) -> Container:
        return Container(image, {self.work / packager: "/p", self.work / "tools": "/stand-in-tools"},
                         options=options)

    @staticmethod
    def with_tools(container: Container) -> None:
        # /usr/sbin, not /usr/local/sbin: rpm runs scriptlets with
        # PATH=/sbin:/bin:/usr/sbin:/usr/bin. Neither image has these tools.
        container.sh("for tool in /stand-in-tools/*; do if [ ! -e /usr/sbin/${tool##*/} ] && [ ! -e /usr/bin/${tool##*/} ];"
                     " then cp $tool /usr/sbin/; fi; done")

    def assert_desktop_integration(self, container: Container, sandbox_mode: str) -> None:
        sandbox = "/var/lib/agent-harbor/versions/0.6.18/opt/agent-harbor/electron/chrome-sandbox"
        self.assertEqual(container.sh(f"stat -c '%a %U' {sandbox}").stdout.split(), [sandbox_mode, "root"])
        started = container.sh("/usr/bin/agent-harbor-gui --version").stdout
        self.assertIn("stand-in electron /var/lib/agent-harbor/versions/0.6.18/opt/agent-harbor/electron/"
                      "agent-harbor-gui --version", started)
        for icon in ICONS:
            container.sh(f"test -s /{icon}")
        calls = container.sh("cat /tmp/tool-calls.log").stdout
        self.assertIn("update-desktop-database /usr/share/applications", calls)
        self.assertIn("update-mime-database /usr/share/mime", calls)
        self.assertIn("apparmor_parser --replace --write-cache --skip-read-cache /etc/apparmor.d/agent-harbor", calls)
        container.sh("grep -q 'userns,' /etc/apparmor.d/agent-harbor")

    def test_deb_install_integrates_and_removal_cleans_up(self) -> None:
        for options, mode, label in (((), "4755", "default seccomp: no user namespaces"),
                                     (("--security-opt", "seccomp=unconfined"), "755", "user namespaces work")):
            with self.subTest(label), self.container("debian:12", "deb", options) as container:
                self.with_tools(container)
                userns = container.sh("unshare --user true", check=False).returncode == 0
                self.assertEqual(userns, mode == "755", f"the container's user namespaces are not as expected: {label}")
                # electron-builder's profile, left behind by its package.
                container.sh("mkdir -p /etc/apparmor.d && printf 'profile \"agent-harbor-gui\" "
                             "\"/opt/Agent Harbor/agent-harbor-gui\" flags=(unconfined) {\\n  userns,\\n}\\n'"
                             " > /etc/apparmor.d/agent-harbor-gui")
                files_ = " ".join(f"/p/new/{name}/*.deb" for name in NAMES)
                container.sh(f"apt-get install -y {files_}")
                self.assert_desktop_integration(container, mode)
                container.sh("test ! -e /etc/apparmor.d/agent-harbor-gui")
                container.sh("apt-get remove -y agent-harbor")
                container.sh("test ! -e /etc/apparmor.d/agent-harbor")
                self.assertIn("apparmor_parser --remove /etc/apparmor.d/agent-harbor",
                              container.sh("cat /tmp/tool-calls.log").stdout)

    def upgrade_from_electron_builder(self, agent_harbor: str, alternatives: bool) -> tuple[Container, str]:
        """A host with electron-builder's agent-harbor 0.6.17, upgraded to 0.6.18 in one transaction.

        Without `alternatives`, update-alternatives is taken off the host first,
        so electron-builder's scripts take their other branch: after-install
        links /usr/bin/agent-harbor-gui with ln -sf, and after-remove deletes
        it with rm -f.
        """
        container = self.container("rockylinux:9", "rpm")
        self.with_tools(container)
        # As on a host running systemd, so %posttrans looks at the socket.
        container.sh("mkdir -p /run/systemd/system")
        if not alternatives:
            container.sh("mv /usr/sbin/update-alternatives /usr/sbin/update-alternatives.off")
        container.sh("dnf -y --disablerepo='*' install /p/electron-builder/agent-harbor/*.rpm")
        container.sh("test -e /usr/bin/agent-harbor-gui")
        files_ = " ".join([f"/p/{agent_harbor}/agent-harbor/*.rpm"] +
                          [f"/p/new/{name}/*.rpm" for name in NAMES[1:]])
        result = container.sh(f"dnf -y --disablerepo='*' install {files_}")
        return container, result.stdout + result.stderr

    def test_rpm_upgrade_from_electron_builder_keeps_the_launcher(self) -> None:
        for alternatives in (True, False):
            with self.subTest(alternatives=alternatives):
                container, output = self.upgrade_from_electron_builder("new", alternatives)
                with container:
                    self.assert_desktop_integration(container, "4755")
                    container.sh("test ! -e '/opt/Agent Harbor/agent-harbor-gui'")
                    # The container's stand-in systemctl reports no enabled
                    # socket: %posttrans names the enable command.
                    self.assertIn("The ah-fs-snapshots-daemon socket is not enabled", output)

    def test_without_the_posttrans_the_upgrade_loses_the_launcher(self) -> None:
        # Negative control. With update-alternatives, electron-builder's
        # %postun leaves this package's regular file alone (alternatives
        # removes only its own link); without it, the rm -f branch deletes it
        # after this package's %post, and only %posttrans restores it.
        container, _ = self.upgrade_from_electron_builder("no-posttrans", alternatives=False)
        with container:
            self.assertNotEqual(container.sh("test -e /usr/bin/agent-harbor-gui", check=False).returncode, 0,
                                "negative control: electron-builder's %postun no longer removes the launcher")
        container, _ = self.upgrade_from_electron_builder("no-posttrans", alternatives=True)
        with container:
            container.sh("test -x /usr/bin/agent-harbor-gui")


if __name__ == "__main__":
    unittest.main()
