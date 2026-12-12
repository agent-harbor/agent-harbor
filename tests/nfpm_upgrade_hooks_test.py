#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""An Arch or Alpine upgrade of an nFPM package activates the new version (IS-M9, G2).

A .deb's postinst and an .rpm's %post run on an upgrade as well as on a first
install, so APT and DNF upgrades run packaging/nfpm/scripts/postinstall.sh,
which stages /usr/lib/agent-harbor/pkg/<version>/ into the activation store
and runs `ah daemon activate-installed-version`. pacman and apk do not:
pacman calls `post_upgrade()` of the package's `.INSTALL`, not
`post_install()` (https://man.archlinux.org/man/PKGBUILD.5#INSTALL/UPGRADE/REMOVE_SCRIPTING),
and apk runs `.post-upgrade`, not `.post-install`
(https://wiki.alpinelinux.org/wiki/APKBUILD_Reference#install). nFPM writes
those only from `archlinux.scripts.postupgrade` and `apk.scripts.postupgrade`
(https://nfpm.goreleaser.com/docs/configuration/). specs/Packaging.md
§ "Package Script Rules": "nFPM configs must use format-specific upgrade
hooks where the package format exposes them, especially APK and Arch."

Issue (resolved, in git history): issues/2026-11-19-arch-and-alpine-upgrades-of-the-unified-agent-harbor-package-never-activate-the-new-version.org.

Checked here, on real nFPM packages built from every packaging/nfpm config:

- every Arch package whose `.INSTALL` has a `post_install()` also has a
  `post_upgrade()` with the same body, and every apk with a `.post-install`
  has a `.post-upgrade` with the same content;
- the install hook of agent-harbor and agent-harbor-ai-tools is
  postinstall.sh (the vacuity guard: the hooks
  compared are the activation);
- agent-harbor-fs has no install hook, so it needs no upgrade hook.

With AH_NFPM_UPGRADE_CONTAINER_TEST=1 and docker, agent-harbor and its two
components are also installed at one version and upgraded to the next
by the real pacman (archlinux:latest) and apk (alpine:latest), in containers
this test creates without network and removes by their IDs. The upgrade must
stage the new version in /var/lib/agent-harbor/versions/<new>/ and run the
payload's `ah daemon activate-installed-version --version-id <new>`.

Mock justification: the payloads are tests/lib/nfpm_packages.py's stand-ins.
In the container case the payload `ah` is a shell script that records its
arguments, because the real one needs the multi-hour Nix build of the static
CLI; what is under test is whether the package manager runs the activation
on an upgrade, with which version. The real activation command is exercised
on a pacman and apk upgrade by
tests/native-linux-package-upgrade/run-{pacman,apk}-upgrade-test.sh. The
dependencies on distribution packages are dropped for the container case
(keep_only_own_depends), since the containers have no network.
"""

from __future__ import annotations

import os
import shutil
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent / "lib"))
from nfpm_packages import (CONFIGS, FORMATS, ROOT, Container, apk_hooks, arch_hooks, build, config_text,  # noqa: E402
                           keep_only_own_depends, require_tools, stage)

POSTINSTALL = ROOT / "packaging/nfpm/scripts/postinstall.sh"
ACTIVATING_CONFIGS = ("agent-harbor", "agent-harbor-ai-tools")


class UpgradeHookTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        require_tools("nfpm", "bsdtar")
        cls.work = Path(tempfile.mkdtemp(prefix="nfpm-upgrade-hooks-"))
        cls.variables = stage(cls.work / "stage")

    @classmethod
    def tearDownClass(cls) -> None:
        shutil.rmtree(cls.work, ignore_errors=True)

    def test_arch_upgrade_runs_the_install_hook(self) -> None:
        for name in (config for config in CONFIGS if "archlinux" in FORMATS[config]):
            with self.subTest(config=name):
                hooks = arch_hooks(build(config_text(name, self.variables), "archlinux", self.work / name / "arch"))
                if name in ACTIVATING_CONFIGS:
                    self.assertEqual(hooks.get("post_install", "").strip(), POSTINSTALL.read_text().strip(),
                                     "vacuity guard: post_install() is the activation")
                if "post_install" in hooks:
                    self.assertIn("post_upgrade", sorted(hooks), f"{name}: .INSTALL has post_install() but no post_upgrade()")
                    self.assertEqual(hooks["post_upgrade"], hooks["post_install"])

    def test_apk_upgrade_runs_the_install_hook(self) -> None:
        for name in (config for config in CONFIGS if "apk" in FORMATS[config]):
            with self.subTest(config=name):
                hooks = apk_hooks(build(config_text(name, self.variables), "apk", self.work / name / "apk"))
                if name in ACTIVATING_CONFIGS:
                    self.assertEqual(hooks.get(".post-install"), POSTINSTALL.read_text(),
                                     "vacuity guard: .post-install is the activation")
                if ".post-install" in hooks:
                    self.assertIn(".post-upgrade", sorted(hooks), f"{name}: the apk has .post-install but no .post-upgrade")
                    self.assertEqual(hooks[".post-upgrade"], hooks[".post-install"])


# The payload `ah` of the container case: it records each call, so the test
# sees which version the maintainer script activated.
RECORDING_AH = """#!/bin/sh
printf '%s\\n' "$*" >>/var/log/ah-stand-in-calls
"""


@unittest.skipUnless(os.environ.get("AH_NFPM_UPGRADE_CONTAINER_TEST") == "1",
                     "set AH_NFPM_UPGRADE_CONTAINER_TEST=1 to upgrade with the real pacman and apk in containers")
class UpgradeContainerTest(unittest.TestCase):
    OLD, NEW = "0.6.17", "0.6.18"
    # The packages each config's own dependencies need beside it.
    COMPANIONS = {"agent-harbor": ("agent-harbor-fs", "agent-harbor-ai-tools")}
    MANAGERS = {
        "archlinux": ("archlinux:latest", "pkg.tar.zst", "pacman -U --noconfirm {files}"),
        "apk": ("alpine:latest", "apk", "apk add --allow-untrusted --no-network {files}"),
    }

    @classmethod
    def setUpClass(cls) -> None:
        require_tools("nfpm", "docker")
        cls.work = Path(tempfile.mkdtemp(prefix="nfpm-upgrade-container-"))
        cls.variables = stage(cls.work / "stage", ah_script=RECORDING_AH)

    @classmethod
    def tearDownClass(cls) -> None:
        shutil.rmtree(cls.work, ignore_errors=True)

    def packages(self, packager: str, version: str, names: tuple[str, ...]) -> Path:
        directory = self.work / packager / version
        for name in names:
            text = keep_only_own_depends(config_text(name, {**self.variables, "VERSION": version}))
            build(text, packager, directory / name)
        return directory

    def test_a_package_manager_upgrade_activates_the_new_version(self) -> None:
        for packager, (image, extension, install) in self.MANAGERS.items():
            for name, companions in self.COMPANIONS.items():
                with self.subTest(packager=packager, config=name):
                    names = (name, *companions)
                    old = self.packages(packager, self.OLD, names)
                    new = self.packages(packager, self.NEW, names)
                    with Container(image, {old: "/old", new: "/new"}) as container:
                        container.sh(install.format(files=" ".join(f"/old/{n}/*.{extension}" for n in names)))
                        container.sh(f"grep -q -- '--version-id {self.OLD} ' /var/log/ah-stand-in-calls")
                        upgrade = container.sh(install.format(files=" ".join(f"/new/{n}/*.{extension}" for n in names)))
                        calls = container.sh("cat /var/log/ah-stand-in-calls").stdout
                        self.assertIn(f"--version-id {self.NEW} ", calls,
                                      f"the upgrade did not activate {self.NEW}:\n{upgrade.stdout}{upgrade.stderr}")
                        self.assertIn("daemon activate-installed-version", calls)
                        container.sh(f"test -x /var/lib/agent-harbor/versions/{self.NEW}/bin/oq")
                        container.sh(f"test ! -e /usr/lib/agent-harbor/pkg/{self.OLD}/bin/ah")


if __name__ == "__main__":
    unittest.main()
