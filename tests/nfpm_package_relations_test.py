#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""agent-harbor and agent-harbor-cli cannot be installed together (IS-M9, overlap).

Both nFPM packages install /usr/bin/ah, ah-fs-snapshots-daemon,
llm-api-proxy and oq, the same payload paths under
usr/lib/agent-harbor/pkg/<version>/, both systemd units and the polkit
action, and agent-harbor also carries the five AgentHarborFS files of
agent-harbor-cli's dependency agent-harbor-fs. They declared no relation,
so:

- RPM installed both side by side at one version (it accepts a path that two
  packages own when the bytes are identical), and removing either one ran
  its final-removal preremove (stopping and disabling the snapshot daemon,
  deleting the user's login units) while the other was still installed;
- dpkg, pacman and apk refused the second package only on the overlapping
  files, and once a conflict between the two variants is declared, dpkg and
  apk need a file takeover from agent-harbor-fs or a switch between the
  variants stops half-way, on agentharborfs-fuse.

The relations, per format (Debian Policy § 7.6.2, "Replacing whole packages,
forcing their removal", https://www.debian.org/doc/debian-policy/ch-relationships.html#s-replaces;
RPM `Conflicts:`, https://rpm-software-management.github.io/rpm/manual/dependencies.html;
.PKGINFO `conflict`, https://wiki.archlinux.org/title/.PKGINFO; apk's
negated dependency `!name` and `replaces`, https://wiki.alpinelinux.org/wiki/Apk_spec):

| | agent-harbor | agent-harbor-cli |
| deb | Conflicts and Replaces agent-harbor-cli; Replaces agent-harbor-fs | Conflicts and Replaces agent-harbor |
| rpm | Conflicts agent-harbor-cli | Conflicts agent-harbor |
| Arch | conflict agent-harbor-cli, agent-harbor-fs | conflict agent-harbor |
| apk | !agent-harbor-cli; replaces agent-harbor-fs | !agent-harbor |

Deliberately absent: RPM `Obsoletes` (what nFPM writes for `replaces:`)
and Arch `replaces`, either of which makes `dnf upgrade` or `pacman -Syu`
swap one variant for the other on its own. A Conflicts on agent-harbor-fs in
deb, rpm or apk would make adding the full package to an fs-only host a
removal; dpkg and apk take the files over instead, and RPM shares the
identical files. These relations are all a future combined package (G1,
~/.local/state/voice-mgr/bpp-g1-combined-package-proposal.md, not approved)
would replace; none is versioned against a release it would have to keep.

Issue (resolved, in git history): issues/2026-11-21-the-agent-harbor-and-agent-harbor-cli-packages-own-the-same-usr-bin-files-but-declare-no-conflict.org.

The static cases build real nFPM packages from the configs and read the
relations back the way each package manager does. With
AH_NFPM_RELATIONS_CONTAINER_TEST=1 and docker, the real apt/dpkg
(debian:12), dnf/rpm (rockylinux:9), pacman (archlinux:latest) and apk
(alpine:latest) switch from one variant to the other and back, and a
low-level install of the second variant must never leave both installed,
in containers this test creates without network and removes by their IDs.
The commands the installer issues for the switch (install/lib/common.sh
plan_replace_conflicting_variants: `dnf swap`, `pacman -R` then the install,
`apk del` then the install; APT none) are run there too, and must leave
only the requested variant.

Mock justification: the payloads are tests/lib/nfpm_packages.py's stand-ins,
and the payload `ah` that the maintainer scripts run is a no-op script; what
is under test is the package managers' handling of the declared relations
and file ownership. The dependencies on distribution packages are dropped
for the container case (keep_only_own_depends), since the containers have no
network.
"""

from __future__ import annotations

import os
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent / "lib"))
from nfpm_packages import (PACKAGERS, Container, build, config_text, files, keep_only_own_depends,  # noqa: E402
                           pkginfo, require_tools, run, stage)

FULL, CLI, FS, AI_TOOLS = "agent-harbor", "agent-harbor-cli", "agent-harbor-fs", "agent-harbor-ai-tools"
# The unrelated distribution package `oq` (operator decision 2026-11-19,
# tests/nfpm_oq_conflict_test.py) is part of the conflicts read back.
EXPECTED = {
    FULL: {
        "deb": {"conflicts": [CLI], "replaces": [CLI, FS]},
        "rpm": {"conflicts": [CLI], "obsoletes": []},
        "archlinux": {"conflicts": ["oq", CLI, FS], "replaces": []},
        "apk": {"conflicts": ["oq", CLI], "replaces": [FS]},
    },
    CLI: {
        "deb": {"conflicts": [FULL], "replaces": [FULL]},
        "rpm": {"conflicts": [FULL], "obsoletes": []},
        "archlinux": {"conflicts": ["oq", FULL], "replaces": []},
        "apk": {"conflicts": ["oq", FULL], "replaces": []},
    },
}


def deb_field(package: Path, field: str) -> list[str]:
    value = run("dpkg-deb", "-f", str(package), field).strip()
    return [name.strip().split(" ")[0] for name in value.split(",") if name.strip()]


def rpm_tag(package: Path, query: str) -> list[str]:
    # rpm reads the package header alone; it may warn about a missing host
    # database, which does not affect -qp.
    result = subprocess.run(["rpm", "-qp", query, str(package)], capture_output=True, text=True, check=True)
    return [line.split()[0] for line in result.stdout.splitlines() if line.strip()]


def relations(packager: str, package: Path) -> dict[str, list[str]]:
    """The relations of one package, read the way its package manager reads them."""
    if packager == "deb":
        return {"conflicts": deb_field(package, "Conflicts"), "replaces": deb_field(package, "Replaces")}
    if packager == "rpm":
        return {"conflicts": rpm_tag(package, "--conflicts"), "obsoletes": rpm_tag(package, "--obsoletes")}
    info = pkginfo(package)
    if packager == "archlinux":
        return {"conflicts": [v for k, v in info if k == "conflict"], "replaces": [v for k, v in info if k == "replaces"]}
    return {"conflicts": [v[1:] for k, v in info if k == "depend" and v.startswith("!")],
            "replaces": [v for k, v in info if k == "replaces"]}


class PackageRelationsTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        require_tools("nfpm", "bsdtar", "dpkg-deb", "rpm")
        cls.work = Path(tempfile.mkdtemp(prefix="nfpm-relations-"))
        cls.variables = stage(cls.work / "stage")
        cls.packages = {(name, packager): build(config_text(name, cls.variables), packager, cls.work / name / packager)
                        for name in (FULL, CLI, FS) for packager in PACKAGERS}

    @classmethod
    def tearDownClass(cls) -> None:
        shutil.rmtree(cls.work, ignore_errors=True)

    def test_the_overlap_the_relations_are_about(self) -> None:
        # Vacuity guard: the two variants do share /usr/bin/ah and oq, and
        # agent-harbor shares agentharborfs-fuse with agent-harbor-fs.
        for packager in PACKAGERS:
            full, cli, fs = (set(files(packager, self.packages[(name, packager)])) for name in (FULL, CLI, FS))
            self.assertTrue({"usr/bin/ah", "usr/bin/oq"} <= full & cli, packager)
            self.assertIn("usr/bin/agentharborfs-fuse", full & fs, packager)
            self.assertEqual(cli & fs, set(), f"{packager}: agent-harbor-cli and its dependency share no file")

    def test_each_variant_declares_the_other(self) -> None:
        for name, by_format in EXPECTED.items():
            for packager, expected in by_format.items():
                with self.subTest(config=name, packager=packager):
                    actual = relations(packager, self.packages[(name, packager)])
                    self.assertEqual({key: sorted(value) for key, value in actual.items()},
                                     {key: sorted(value) for key, value in expected.items()})


# A payload `ah` that does nothing: the maintainer scripts run it.
NO_OP_AH = "#!/bin/sh\nexit 0\n"


@unittest.skipUnless(os.environ.get("AH_NFPM_RELATIONS_CONTAINER_TEST") == "1",
                     "set AH_NFPM_RELATIONS_CONTAINER_TEST=1 to switch variants with the real package managers")
class VariantSwitchContainerTest(unittest.TestCase):
    """Each manager: one variant installed, then the other; never both."""

    # image, package file extension, install command, removal command,
    # "is <name> installed" query, "which package owns <path>" query.
    MANAGERS = {
        "deb": ("debian:12", "deb", "apt-get install -y {files}", "apt-get remove -y {names}",
                "dpkg-query -W -f='${{Status}}' {name} 2>/dev/null | grep -q 'install ok installed'",
                "dpkg-query -S {path} | cut -d: -f1"),
        "rpm": ("rockylinux:9", "rpm", "dnf -y --disablerepo='*' install --allowerasing {files}",
                "dnf -y --disablerepo='*' remove {names}",
                "rpm -q {name} >/dev/null", "rpm -qf --qf '%{{NAME}}\\n' {path}"),
        # pacman's "<a> and <b> are in conflict. Remove <b>? [y/N]" defaults
        # to no, which --noconfirm takes: answer it, as a person would.
        "archlinux": ("archlinux:latest", "pkg.tar.zst", "yes | pacman -U {files}", "pacman -R --noconfirm {names}",
                      "pacman -Q {name} >/dev/null 2>&1", "pacman -Qoq {path}"),
        "apk": ("alpine:latest", "apk", "apk add --allow-untrusted --no-network {files}", "apk del --no-network {names}",
                "apk info -e {name} >/dev/null", "apk info -q --who-owns {path} | sed 's/-[0-9].*//'"),
    }
    # A low-level install that adds a package file without resolving the
    # others: what a person might run by hand.
    LOW_LEVEL = {"deb": "dpkg -i {files}", "rpm": "rpm -i {files}", "archlinux": "pacman -U --noconfirm {files}",
                 "apk": "apk add --allow-untrusted --no-network {files}"}
    VARIANTS = {FULL: (FULL, AI_TOOLS), CLI: (CLI, FS)}

    @classmethod
    def setUpClass(cls) -> None:
        require_tools("nfpm", "docker")
        cls.work = Path(tempfile.mkdtemp(prefix="nfpm-relations-container-"))
        variables = stage(cls.work / "stage", ah_script=NO_OP_AH)
        for packager in cls.MANAGERS:
            for name in (FULL, CLI, FS, AI_TOOLS):
                build(keep_only_own_depends(config_text(name, variables)), packager, cls.work / packager / name)

    @classmethod
    def tearDownClass(cls) -> None:
        shutil.rmtree(cls.work, ignore_errors=True)

    def installed(self, container: Container, query: str, name: str) -> bool:
        return container.sh(query.format(name=name), check=False).returncode == 0

    def test_switching_variant_leaves_exactly_one_installed(self) -> None:
        for packager, (image, extension, install, remove, query, owner) in self.MANAGERS.items():
            for first, second in ((CLI, FULL), (FULL, CLI)):
                with self.subTest(packager=packager, first=first, then=second):
                    def file_args(variant: str) -> str:
                        return " ".join(f"/p/{name}/*.{extension}" for name in self.VARIANTS[variant])
                    with Container(image, {self.work / packager: "/p"}) as container:
                        container.sh(install.format(files=file_args(first)))
                        self.assertEqual(container.sh(owner.format(path="/usr/bin/ah")).stdout.strip(), first)
                        # apk refuses a package that conflicts with an
                        # installed one; the switch is a removal, then the
                        # install. The others switch in one transaction.
                        if packager == "apk":
                            refused = container.sh(install.format(files=file_args(second)), check=False)
                            self.assertNotEqual(refused.returncode, 0, "apk installed both variants")
                            self.assertTrue(self.installed(container, query, first))
                            container.sh(remove.format(names=first))
                        result = container.sh(install.format(files=file_args(second)), check=False)
                        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                        self.assertTrue(self.installed(container, query, second))
                        self.assertFalse(self.installed(container, query, first),
                                         f"{first} is still installed beside {second}")
                        def owners(path: str) -> set[str]:
                            return set(container.sh(owner.format(path=path)).stdout.split())
                        for path in ("/usr/bin/ah", "/usr/bin/oq", "/usr/bin/ah-fs-snapshots-daemon"):
                            self.assertEqual(owners(path), {second}, path)
                        # RPM lets agent-harbor and an agent-harbor-fs dnf
                        # kept share the identical AgentHarborFS files.
                        expected_fs_owners = ({FULL} if second == FULL else {FS}) | (
                            {FS} if packager == "rpm" and second == FULL else set())
                        self.assertLessEqual({FULL} if second == FULL else {FS}, owners("/usr/bin/agentharborfs-fuse"))
                        self.assertLessEqual(owners("/usr/bin/agentharborfs-fuse"), expected_fs_owners)
                        container.sh("test -x /usr/bin/ah && test -x /usr/bin/agentharborfs-fuse")

    # The commands install/install-native.sh issues to switch variant
    # (install/lib/common.sh plan_replace_conflicting_variants), with the
    # package files for the repository: a removal step, or none, then the
    # install. The conflicting packages are those conflicting_variants names.
    # `dnf swap` takes one install spec, so the requested variant's
    # dependency is installed beforehand; the repository resolves it for the
    # installer.
    INSTALLER_SWITCH = {
        "deb": (None, "apt-get install -y {files}"),
        "rpm": ("dnf -y --disablerepo='*' install {dependency}",
                "dnf -y --disablerepo='*' swap {old} {package}"),
        "archlinux": ("pacman -R --noconfirm {old}", "pacman -U --noconfirm {files}"),
        "apk": ("apk del --no-network {old}", "apk add --allow-untrusted --no-network {files}"),
    }

    def test_the_installers_switch_commands_leave_the_requested_variant(self) -> None:
        for packager, (image, extension, install, _remove, query, owner) in self.MANAGERS.items():
            before, switch = self.INSTALLER_SWITCH[packager]
            for first, second in ((CLI, FULL), (FULL, CLI)):
                with self.subTest(packager=packager, first=first, then=second):
                    def path(name: str) -> str:
                        return f"/p/{name}/*.{extension}"
                    # Arch's agent-harbor also conflicts with agent-harbor-fs.
                    old = f"{CLI} {FS}" if packager == "archlinux" and second == FULL else first
                    with Container(image, {self.work / packager: "/p"}) as container:
                        container.sh(install.format(files=" ".join(path(name) for name in self.VARIANTS[first])))
                        if before:
                            container.sh(before.format(old=old, dependency=path(self.VARIANTS[second][1])))
                        result = container.sh(switch.format(
                            old=first, package=path(second),
                            files=" ".join(path(name) for name in self.VARIANTS[second])), check=False)
                        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                        self.assertTrue(self.installed(container, query, second))
                        self.assertFalse(self.installed(container, query, first),
                                         f"{first} is still installed beside {second}")
                        self.assertEqual(container.sh(owner.format(path="/usr/bin/ah")).stdout.strip(), second)

    def test_a_low_level_install_never_leaves_both_variants(self) -> None:
        for packager, (image, extension, install, _remove, query, _owner) in self.MANAGERS.items():
            for first, second in ((CLI, FULL), (FULL, CLI)):
                with self.subTest(packager=packager, first=first, then=second):
                    with Container(image, {self.work / packager: "/p"}) as container:
                        container.sh(install.format(
                            files=" ".join(f"/p/{name}/*.{extension}" for name in self.VARIANTS[first])))
                        container.sh(self.LOW_LEVEL[packager].format(
                            files=" ".join(f"/p/{name}/*.{extension}" for name in self.VARIANTS[second])), check=False)
                        both = self.installed(container, query, first) and self.installed(container, query, second)
                        self.assertFalse(both, f"{packager}: {first} and {second} are both installed")


if __name__ == "__main__":
    unittest.main()
