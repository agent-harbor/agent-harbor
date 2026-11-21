#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""The native Linux packages' stance on the distributions' unrelated `oq`.

`agent-harbor` and `agent-harbor-cli` install `/usr/bin/oq`, the launcher of
the bundled Org query CLI. Alpine (community) and the AUR ship an unrelated
package named `oq` (a jq wrapper for YAML/XML) that owns the same path. The
operator decided on 2026-11-19 to keep `/usr/bin/oq` and to have the apk and
Arch packages declare a conflict with `oq`, so the package manager names the
clash; deb and rpm stay unchanged (specs/Packaging.md § Package Components).
Arch takes nfpm's `conflicts:`; nfpm writes no `conflicts:` into an apk, so
the apk override lists the negated dependency `!oq`, apk's own form of a
conflict, after a copy of the default `depends:` list.

These cases build real packages with nfpm (the tool
scripts/build-lightweight-packages.sh uses) from the real
packaging/nfpm/*.yaml configs, expanded the way that script expands them, and
read the metadata back the way each package manager does: `.PKGINFO` from the
apk and Arch packages (bsdtar), the control fields from the .deb (dpkg-deb)
and the RPM header (rpm -qp). Each config is also built with its `oq`
conflict entries removed, and that build must carry no `oq` conflict, so the
checks cannot pass vacuously. The apk's other dependencies must equal the
.deb's, so the copied list cannot drift from the default one. The conflicts
between agent-harbor and agent-harbor-cli themselves (IS-M9) are
tests/nfpm_package_relations_test.py's.

Mock justification: the payload binaries, the ah-lib tree, the Appium tree
and the Electron app are small stand-in files. The metadata under test does
not depend on what the payloads contain, and the real payloads are checked by
the release packaging jobs. The launchers, systemd units, OpenRC service, polkit policy,
desktop entry and maintainer scripts are the repository's real files.
"""

from __future__ import annotations

import shutil
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent / "lib"))
# The staging, expansion, build and readback helpers live in
# tests/lib/nfpm_packages.py, shared by every nFPM package test; they are
# re-exported here for the tests that import them from this module.
from nfpm_packages import ROOT, VERSION, build, expand, pkginfo, require_tools, run, stage  # noqa: E402,F401

CONFIGS = ("agent-harbor", "agent-harbor-cli")
PACKAGERS = ("apk", "archlinux", "deb", "rpm")
# The `oq` entries under `overrides:`: the first item of Arch's `conflicts:`
# list and the apk's negated dependency. Removing them gives the negative
# control. The lists keep their other entries, the conflicts between
# agent-harbor and agent-harbor-cli (IS-M9, tests/nfpm_package_relations_test.py),
# which this test does not check.
ARCH_CONFLICTS = "    conflicts:\n      - oq\n"
ARCH_CONFLICT_OQ = "      - oq\n"
APK_CONFLICT = "      - '!oq'\n"


def depends(packager: str, package: Path) -> list[str]:
    """The plain (not negated) dependencies of an apk or a .deb, in order."""
    if packager == "apk":
        return [value for key, value in pkginfo(package) if key == "depend" and not value.startswith("!")]
    if packager == "deb":
        field = run("dpkg-deb", "-f", str(package), "Depends").strip()
        return [name.strip() for name in field.split(",") if name.strip()]
    raise AssertionError(packager)


def conflicts(packager: str, package: Path) -> list[str]:
    """The conflicts a package declares, read the way its package manager reads them."""
    if packager == "archlinux":
        # .PKGINFO: one `conflict = <name>` line per conflict
        # (https://wiki.archlinux.org/title/.PKGINFO).
        return [value for key, value in pkginfo(package) if key == "conflict"]
    if packager == "apk":
        # apk records a conflict as a negated dependency, `depend = !<name>`
        # (https://wiki.alpinelinux.org/wiki/Apk_spec#PKGINFO_Format).
        return [value[1:] for key, value in pkginfo(package) if key == "depend" and value.startswith("!")]
    if packager == "deb":
        field = run("dpkg-deb", "-f", str(package), "Conflicts").strip()
        return [name.strip() for name in field.split(",") if name.strip()]
    if packager == "rpm":
        return [line.split()[0] for line in run("rpm", "-qp", "--conflicts", str(package)).splitlines() if line]
    raise AssertionError(packager)


def contains_usr_bin_oq(packager: str, package: Path) -> bool:
    """Vacuity guard: the package really installs the file the conflict is about."""
    if packager == "deb":
        listing = run("dpkg-deb", "-c", str(package))
        return any(line.endswith("./usr/bin/oq") for line in listing.splitlines())
    if packager == "rpm":
        return "/usr/bin/oq" in run("rpm", "-qpl", str(package)).splitlines()
    return "usr/bin/oq" in run("bsdtar", "-tf", str(package)).splitlines()


class OqConflictTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        require_tools()
        cls.work = Path(tempfile.mkdtemp(prefix="nfpm-oq-conflict-"))
        cls.variables = stage(cls.work / "stage")

    @classmethod
    def tearDownClass(cls) -> None:
        shutil.rmtree(cls.work, ignore_errors=True)

    def config_text(self, name: str) -> str:
        return expand((ROOT / f"packaging/nfpm/{name}.yaml").read_text(), self.variables)

    def test_apk_and_arch_conflict_with_oq_and_deb_rpm_do_not(self) -> None:
        for name in CONFIGS:
            text = self.config_text(name)
            # Exactly the Arch and apk overrides carry the conflict.
            self.assertEqual((text.count(ARCH_CONFLICTS), text.count(APK_CONFLICT)), (1, 1), name)
            packages = {}
            for packager in PACKAGERS:
                with self.subTest(config=name, packager=packager):
                    package = packages[packager] = build(text, packager, self.work / name / packager)
                    self.assertTrue(contains_usr_bin_oq(packager, package), package)
                    expected = packager in ("apk", "archlinux")
                    self.assertEqual("oq" in conflicts(packager, package), expected)
            with self.subTest(config=name, check="apk depends equal deb depends"):
                apk_depends = depends("apk", packages["apk"])
                self.assertTrue(apk_depends, "vacuity guard: the apk declares dependencies")
                self.assertEqual(apk_depends, depends("deb", packages["deb"]))

    def test_without_the_override_no_package_declares_the_conflict(self) -> None:
        # Negative control: the same configs with the conflict entries
        # removed must build packages the reader finds no conflict in.
        for name in CONFIGS:
            text = self.config_text(name).replace(ARCH_CONFLICTS, "    conflicts:\n").replace(APK_CONFLICT, "")
            self.assertNotIn(ARCH_CONFLICT_OQ, text, "vacuity guard: the oq entries are removed")
            for packager in ("apk", "archlinux"):
                with self.subTest(config=name, packager=packager):
                    package = build(text, packager, self.work / f"{name}-without" / packager)
                    self.assertTrue(contains_usr_bin_oq(packager, package), package)
                    self.assertTrue(conflicts(packager, package), "vacuity guard: the reader sees the other conflicts")
                    self.assertNotIn("oq", conflicts(packager, package))


if __name__ == "__main__":
    unittest.main()
