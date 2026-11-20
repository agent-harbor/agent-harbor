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
and the RPM header (rpm -qp). Each config is also built with its conflict
entries removed, and that build must carry no conflict, so the checks cannot
pass vacuously. The apk's other dependencies must equal the .deb's, so the
copied list cannot drift from the default one.

Mock justification: the payload binaries, the ah-lib tree, the Appium tree
and the Electron app are small stand-in files. The metadata under test does
not depend on what the payloads contain, and the real payloads are checked by
the release packaging jobs. The launchers, systemd units, OpenRC service, polkit policy,
desktop entry and maintainer scripts are the repository's real files.
"""

from __future__ import annotations

import re
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
CONFIGS = ("agent-harbor", "agent-harbor-cli")
PACKAGERS = ("apk", "archlinux", "deb", "rpm")
VERSION = "0.6.17"
VARIABLE = re.compile(r"\$\{([A-Z_]+)\}")
# The conflict entries under `overrides:`: Arch's `conflicts:` block and the
# apk's negated dependency. Removing them gives the negative control (an
# emptied override list would make nfpm panic, so the Arch list becomes `[]`).
ARCH_CONFLICTS = "    conflicts:\n      - oq\n"
APK_CONFLICT = "      - '!oq'\n"


def stage(work: Path) -> dict[str, str]:
    """Stand-in payload directories plus the repository's own packaging files.

    The keys are the variables scripts/build-lightweight-packages.sh expands.
    """
    bindir, libdir = work / "bin", work / "lib"
    for directory in (bindir, libdir / "appium", work / "ah-lib", work / "electron"):
        directory.mkdir(parents=True)
    for directory, names in ((bindir, ("ah", "ah-fs-snapshots-daemon", "llm-api-proxy", "oq", "ah-mcp-connector",
                                       "agentharborfs-fuse", "agentharborfs-daemon", "appium")),
                             (libdir, ("libagentharborfs_interpose_shim.so",)),
                             (libdir / "appium", ("package.json",)),
                             (work / "ah-lib", ("README.md",)),
                             (work / "electron", ("agent-harbor",))):
        for name in names:
            (directory / name).write_text(f"stand-in {name}\n")
    return {
        "VERSION": VERSION,
        "ARCH": "amd64",
        "BINDIR": str(bindir),
        "LIBDIR": str(libdir),
        "SCRIPTS_DIR": str(ROOT / "packaging/nfpm/scripts"),
        "LAUNCHER_DIR": str(ROOT / "packaging/nfpm/launchers"),
        "SYSTEMD_DIR": str(ROOT / "packaging/systemd"),
        "POLKIT_DIR": str(ROOT / "packaging/linux/polkit"),
        "OPENRC_DIR": str(ROOT / "packaging/openrc"),
        "AHLIB_DIR": str(work / "ah-lib"),
        "ELECTRON_DIR": str(work / "electron"),
        "DESKTOP_DIR": str(ROOT / "packaging/nfpm/desktop"),
    }


def expand(text: str, variables: dict[str, str]) -> str:
    """Expand `${NAME}` as build-lightweight-packages.sh does, refusing unknown names."""
    unknown = sorted(set(VARIABLE.findall(text)) - set(variables))
    if unknown:
        raise AssertionError(f"nfpm config uses variables this test does not stage: {unknown}")
    return VARIABLE.sub(lambda match: variables[match.group(1)], text)


def build(config_text: str, packager: str, output: Path) -> Path:
    output.mkdir(parents=True)
    config = output / "nfpm.yaml"
    config.write_text(config_text)
    result = subprocess.run(["nfpm", "package", "--config", str(config), "--packager", packager,
                             "--target", f"{output}/"], capture_output=True, text=True)
    if result.returncode:
        raise AssertionError(f"nfpm {packager} failed: {result.stderr}")
    (package,) = [path for path in output.iterdir() if path != config]
    return package


def run(*command: str) -> str:
    return subprocess.run(command, capture_output=True, text=True, check=True).stdout


def pkginfo(package: Path) -> list[tuple[str, str]]:
    """The `key = value` lines of an apk or Arch package's `.PKGINFO`."""
    info = run("bsdtar", "-xOf", str(package), ".PKGINFO")
    return [(key.strip(), value.strip()) for key, _, value in
            (line.partition("=") for line in info.splitlines() if " = " in line)]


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
        for tool in ("nfpm", "bsdtar", "dpkg-deb", "rpm"):
            if not shutil.which(tool):
                raise AssertionError(f"{tool} is not on PATH: run inside the dev shell")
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
                    expected = ["oq"] if packager in ("apk", "archlinux") else []
                    self.assertEqual(conflicts(packager, package), expected)
            with self.subTest(config=name, check="apk depends equal deb depends"):
                apk_depends = depends("apk", packages["apk"])
                self.assertTrue(apk_depends, "vacuity guard: the apk declares dependencies")
                self.assertEqual(apk_depends, depends("deb", packages["deb"]))

    def test_without_the_override_no_package_declares_the_conflict(self) -> None:
        # Negative control: the same configs with the conflict entries
        # removed must build packages the reader finds no conflict in.
        for name in CONFIGS:
            text = self.config_text(name).replace(ARCH_CONFLICTS, "    conflicts: []\n").replace(APK_CONFLICT, "")
            for packager in ("apk", "archlinux"):
                with self.subTest(config=name, packager=packager):
                    package = build(text, packager, self.work / f"{name}-without" / packager)
                    self.assertTrue(contains_usr_bin_oq(packager, package), package)
                    self.assertEqual(conflicts(packager, package), [])


if __name__ == "__main__":
    unittest.main()
