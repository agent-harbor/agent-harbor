#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""One agent-harbor package and its components (BPP-M2p, PKG-AREQ10).

specs/Packaging.md § Package Hierarchy, § System Dependencies and § Linux
Package Repositories (approved by Zahary Karadjov, 2026-11-21,
bpp-answers-2026-11-21d.md, amended: agent-harbor-cli removed at once):

- four nFPM configs, `agent-harbor`, `agent-harbor-fs`,
  `agent-harbor-ai-tools` and `agent-harbor-archive-keyring`; the CLI-only
  `agent-harbor-cli` is retired;
- the keyring package (§ "The release key and its keyring package", approved
  2026-12-11 by ZK) is a .deb and an .rpm only, architecture-independent. The
  .deb installs /usr/share/keyrings/agent-harbor-archive-keyring.pgp, the
  binary keyring built from packaging/keys/; the .rpm installs
  /etc/pki/rpm-gpg/RPM-GPG-KEY-agent-harbor, the same keys armoured, as a
  plain file (not %config). Neither has a maintainer script. agent-harbor
  depends on it at its own version in the .deb and .rpm, and neither the
  dependency nor the keyring's files appear in the Arch or .apk packages;
- no two of them install the same path: `agent-harbor` no longer carries the
  five AgentHarborFS files, it depends on `agent-harbor-fs` and
  `agent-harbor-ai-tools` of its own version;
- the system dependencies in tiers: tmux and the Electron runtime libraries
  hard, the desktop-automation stack, nodejs and chromium soft (`Recommends`),
  hard on Arch, and neither in the apk; the other soft dependencies are Arch
  `optdepends` under their Arch names (every nFPM `recommends:` is one, with
  nFPM's upstream fix c2b0995; approved by Zahary Karadjov, 2026-12-10);
- ripgrep is soft in every format: Recommends in the .deb and .rpm, an Arch
  optdepend, and not declared in the apk, which has no weak dependency;
  bubblewrap stays hard (approved by Zahary Karadjov, 2026-12-10);
- chromium is recommended where it is a real package (Debian, Fedora), and
  not on Ubuntu, whose `chromium` is only the unversioned Provides of the
  snap transitional `chromium-browser` (operator decision H3 (a), Zahary
  Karadjov, 2026-11-25). The one .deb serves both, so its Recommends is the
  versioned `chromium (>= 1)`: a relation with a version is satisfied only by
  a real package or a versioned Provides (Debian Policy § 7.5,
  https://www.debian.org/doc/debian-policy/ch-relationships.html#virtual-packages-provides),
  so apt skips it on Ubuntu. With AH_NFPM_CHROMIUM_APT_TEST=1, docker and
  network, ChromiumRecommendsAptTest resolves the real packages with the real
  apt against the real ubuntu:24.04 and debian:12 archives (simulated, nothing
  is installed);
- the relations that move a host from an earlier package by an upgrade, not a
  removal:

| | deb | rpm | Arch | apk |
| agent-harbor | Conflicts + Replaces agent-harbor-cli, agent-harbor-gui | Conflicts agent-harbor-cli; Obsoletes agent-harbor-gui | conflicts oq, agent-harbor-cli, agent-harbor-gui; replaces agent-harbor-gui | !oq !agent-harbor-cli !agent-harbor-gui |
| agent-harbor-fs | Replaces + Breaks agent-harbor (<< version) | none | none | replaces agent-harbor |

Never an RPM Obsoletes or an Arch `replaces` on agent-harbor-cli: either would
remove it on a plain `dnf upgrade` or `pacman -Syu`, running its final-removal
preremove. The relation format references: Debian Policy § 7.6
(https://www.debian.org/doc/debian-policy/ch-relationships.html#s-replaces),
RPM dependencies (https://rpm-software-management.github.io/rpm/manual/dependencies.html),
.PKGINFO (https://wiki.archlinux.org/title/.PKGINFO) and the apk spec
(https://wiki.alpinelinux.org/wiki/Apk_spec).

The static cases build real nFPM packages from the configs and read the
relations back the way each package manager does. With
AH_NFPM_RELATIONS_CONTAINER_TEST=1 and docker, a host with the packages of the
tree before BPP-M2p (BEFORE: an agent-harbor that carries the fs files, alone
or beside an agent-harbor-fs) is upgraded to the new three with the real
apt/dpkg (debian:12), dnf/rpm (rockylinux:9), pacman (archlinux:latest) and
apk (alpine:latest), in containers this test creates without network and
removes by their IDs. After the upgrade the fs files belong to agent-harbor-fs
alone, and a stub login unit under root's HOME survives, so no final-removal
preremove ran. With apt and dnf the upgrade also installs the keyring package
that agent-harbor now requires, and the package manager names it as the owner
of its keyring file.

Mock justification: the payloads are tests/lib/nfpm_packages.py's stand-ins,
and the payload `ah` that the maintainer scripts run is a no-op script; what
is under test is the package managers' handling of the declared relations and
file ownership. The dependencies on distribution packages are dropped for the
container case (keep_only_own_depends), since the containers have no network.
The packages are installed from files, not a repository: each command is the
same single upgrade transaction a repository upgrade runs.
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
from nfpm_packages import (PACKAGERS, ROOT, Container, build, expand, files, keep_only_own_depends,  # noqa: E402
                           member, pkginfo, require_tools, run, stage)
from check_nfpm_packages import ELECTRON_LIBRARIES  # noqa: E402  (nfpm_packages puts scripts/ on the path)
import archive_keyring  # noqa: E402  (scripts/, as above)

FULL, FS, AI_TOOLS, CLI, GUI = "agent-harbor", "agent-harbor-fs", "agent-harbor-ai-tools", "agent-harbor-cli", \
    "agent-harbor-gui"
NAMES = (FULL, FS, AI_TOOLS)
# The keyring package: a .deb and an .rpm only.
KEYRING = "agent-harbor-archive-keyring"
KEYRING_PACKAGERS = ("deb", "rpm")
KEYRING_FILES = {"deb": "usr/share/keyrings/agent-harbor-archive-keyring.pgp",
                 "rpm": "etc/pki/rpm-gpg/RPM-GPG-KEY-agent-harbor"}
# The tree before BPP-M2p (origin/agents when the spec landed), whose configs
# the container case installs first.
BEFORE = "98d4b98b8e0"

EXPECTED = {
    FULL: {
        "deb": {"conflicts": [CLI, GUI], "replaces": [CLI, GUI], "breaks": []},
        "rpm": {"conflicts": [CLI], "obsoletes": [GUI]},
        "archlinux": {"conflicts": ["oq", CLI, GUI], "replaces": [GUI]},
        "apk": {"conflicts": ["oq", CLI, GUI], "replaces": []},
    },
    FS: {
        "deb": {"conflicts": [], "replaces": [FULL], "breaks": [FULL]},
        "rpm": {"conflicts": [], "obsoletes": []},
        "archlinux": {"conflicts": [], "replaces": []},
        "apk": {"conflicts": [], "replaces": [FULL]},
    },
}

# The NEEDED entries of the bundled Electron executable, less glibc's own and
# the libraries Electron bundles beside itself, with the Debian and Arch
# package of each: scripts/check_nfpm_packages.py's table, which the release
# also checks against the executable it ships (--electron-libraries). Each is
# a hard dependency: the RPM as the soname capability, the others under the
# package that ships it (Debian with its t64 alternative).
NEEDED = ELECTRON_LIBRARIES
# The soft tier (specs/Packaging.md § System Dependencies), by format; on Arch
# the desktop-automation stack, nodejs and chromium are hard instead.
DESKTOP_STACK = {
    "deb": {"sway", "wtype", "at-spi2-core", "dbus", "grim", "wf-recorder", "ffmpeg", "tesseract-ocr", "nodejs",
            "chromium"},
    "rpm": {"sway", "wtype", "at-spi2-core", "dbus-tools", "grim", "wf-recorder", "ffmpeg-free", "tesseract",
            "nodejs", "chromium"},
    "archlinux": {"sway", "wtype", "grim", "wf-recorder", "ffmpeg", "tesseract", "nodejs", "chromium"},
}

# The soft dependencies that are not hard on Arch, under their Arch names
# (checked against archlinux.org's package search on 2026-12-10;
# libayatana-appindicator replaces the retired libappindicator-gtk3).
ARCH_OPTDEPENDS = {"xdg-utils", "libsecret", "libnotify", "libayatana-appindicator", "zellij", "xorg-server-xvfb"}


def deb_field(package: Path, field: str) -> list[str]:
    """A .deb relation field, one entry per comma-separated item (alternatives kept)."""
    value = run("dpkg-deb", "-f", str(package), field).strip()
    return [item.strip() for item in value.split(",") if item.strip()]


def rpm_tag(package: Path, query: str) -> list[str]:
    # rpm reads the package header alone; it may warn about a missing host
    # database, which does not affect -qp.
    result = subprocess.run(["rpm", "-qp", query, str(package)], capture_output=True, text=True, check=True)
    return [line.strip() for line in result.stdout.splitlines() if line.strip()]


def names(items: list[str]) -> list[str]:
    """The package names of relation items, without versions or alternatives."""
    return [re.split(r"[\s(<>=]", item, maxsplit=1)[0] for item in items]


def relations(packager: str, package: Path) -> dict[str, list[str]]:
    """The relations of one package, read the way its package manager reads them."""
    if packager == "deb":
        return {"conflicts": names(deb_field(package, "Conflicts")), "replaces": names(deb_field(package, "Replaces")),
                "breaks": names(deb_field(package, "Breaks"))}
    if packager == "rpm":
        return {"conflicts": names(rpm_tag(package, "--conflicts")),
                "obsoletes": names(rpm_tag(package, "--obsoletes"))}
    info = pkginfo(package)
    if packager == "archlinux":
        return {"conflicts": [v for k, v in info if k == "conflict"], "replaces": [v for k, v in info if k == "replaces"]}
    return {"conflicts": [v[1:] for k, v in info if k == "depend" and v.startswith("!")],
            "replaces": [v for k, v in info if k == "replaces"]}


def depends(packager: str, package: Path) -> list[str]:
    """The hard dependencies as written in the package (versions kept)."""
    if packager == "deb":
        return deb_field(package, "Depends")
    if packager == "rpm":
        return [item for item in rpm_tag(package, "--requires") if not item.startswith(("rpmlib(", "/bin/sh"))]
    return [v for k, v in pkginfo(package) if k == "depend" and not v.startswith("!")]


def recommends(packager: str, package: Path) -> list[str]:
    """The soft dependencies: Recommends, or an Arch package's optdepends
    (`name: description` or `name`, https://wiki.archlinux.org/title/.PKGINFO).
    The apk format has none."""
    if packager == "deb":
        return names(deb_field(package, "Recommends"))
    if packager == "rpm":
        return names(rpm_tag(package, "--recommends"))
    if packager == "archlinux":
        return names([v.split(":", 1)[0] for k, v in pkginfo(package) if k == "optdepend"])
    return []


def own_version(packager: str, package: Path) -> str:
    """The version string a dependency on this package names (with its release)."""
    if packager == "deb":
        return run("dpkg-deb", "-f", str(package), "Version").strip()
    if packager == "rpm":
        return run("rpm", "-qp", "--qf", "%{VERSION}-%{RELEASE}", str(package)).strip()
    # nFPM writes the configs' `epoch: 0` into the Arch pkgver as `0:`;
    # pacman's vercmp treats a missing epoch as 0, so the relation omits it.
    return dict(pkginfo(package))["pkgver"].removeprefix("0:")


class PackageRelationsTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        require_tools("nfpm", "bsdtar", "dpkg-deb", "rpm")
        cls.work = Path(tempfile.mkdtemp(prefix="nfpm-relations-"))
        cls.variables = stage(cls.work / "stage")
        cls.packages = {(name, packager): build(expand((ROOT / f"packaging/nfpm/{name}.yaml").read_text(),
                                                       cls.variables), packager, cls.work / name / packager)
                        for name in NAMES for packager in PACKAGERS}
        for packager in KEYRING_PACKAGERS:
            cls.packages[(KEYRING, packager)] = build(
                expand((ROOT / f"packaging/nfpm/{KEYRING}.yaml").read_text(), cls.variables), packager,
                cls.work / KEYRING / packager)

    @classmethod
    def tearDownClass(cls) -> None:
        shutil.rmtree(cls.work, ignore_errors=True)

    def test_the_cli_only_package_is_retired(self) -> None:
        configs = sorted(path.stem for path in (ROOT / "packaging/nfpm").glob("*.yaml"))
        self.assertEqual(configs, sorted(NAMES + (KEYRING,)))

    def test_no_two_packages_install_one_path(self) -> None:
        for packager in PACKAGERS:
            names_ = NAMES + ((KEYRING,) if packager in KEYRING_PACKAGERS else ())
            listings = {name: set(files(packager, self.packages[(name, packager)])) for name in names_}
            # Vacuity guard: each package installs something, the full one ah and oq.
            self.assertTrue({"usr/bin/ah", "usr/bin/oq"} <= listings[FULL], packager)
            self.assertIn("usr/bin/agentharborfs-fuse", listings[FS], packager)
            for index, first in enumerate(names_):
                for second in names_[index + 1:]:
                    with self.subTest(packager=packager, pair=(first, second)):
                        self.assertEqual(listings[first] & listings[second], set())

    def test_relations(self) -> None:
        for name, by_format in EXPECTED.items():
            for packager, expected in by_format.items():
                with self.subTest(config=name, packager=packager):
                    actual = relations(packager, self.packages[(name, packager)])
                    self.assertEqual({key: sorted(value) for key, value in actual.items()},
                                     {key: sorted(value) for key, value in expected.items()})

    def test_the_fs_takeover_is_versioned(self) -> None:
        version = own_version("deb", self.packages[(FS, "deb")])
        for field in ("Replaces", "Breaks"):
            self.assertEqual(deb_field(self.packages[(FS, "deb")], field), [f"{FULL} (<< {version})"], field)

    def test_the_components_are_required_at_the_same_version(self) -> None:
        operator = {"deb": "{name} (= {version})", "rpm": "{name} = {version}", "archlinux": "{name}={version}",
                    "apk": "{name}={version}"}
        for packager in PACKAGERS:
            with self.subTest(packager=packager):
                hard = depends(packager, self.packages[(FULL, packager)])
                for component in (FS, AI_TOOLS):
                    version = own_version(packager, self.packages[(component, packager)])
                    self.assertIn(operator[packager].format(name=component, version=version), hard)
                    # No unversioned relation with a component.
                    self.assertNotIn(component, hard)

    def test_agent_harbor_requires_the_keyring_at_its_version_in_deb_and_rpm_only(self) -> None:
        operator = {"deb": "{name} (= {version})", "rpm": "{name} = {version}"}
        for packager in PACKAGERS:
            with self.subTest(packager=packager):
                hard = depends(packager, self.packages[(FULL, packager)])
                if packager in KEYRING_PACKAGERS:
                    version = own_version(packager, self.packages[(KEYRING, packager)])
                    self.assertEqual(version, own_version(packager, self.packages[(FULL, packager)]))
                    self.assertIn(operator[packager].format(name=KEYRING, version=version), hard)
                    self.assertNotIn(KEYRING, hard, "the relation must carry the version")
                else:
                    self.assertNotIn(KEYRING, names(hard))
                # No package of any name carries a keyring file in Arch or apk.
                if packager not in KEYRING_PACKAGERS:
                    for name in NAMES:
                        listing = files(packager, self.packages[(name, packager)])
                        self.assertEqual({path for path in listing if path.startswith(("usr/share/keyrings/",
                                                                                       "etc/pki/rpm-gpg/"))},
                                         set(), name)

    def test_the_keyring_package_carries_exactly_the_keys_of_packaging_keys(self) -> None:
        keys = ROOT / "packaging/keys"
        binary = archive_keyring.binary_keyring(keys)
        expected = {"deb": binary, "rpm": archive_keyring.armor(binary).encode()}
        for packager in KEYRING_PACKAGERS:
            package = self.packages[(KEYRING, packager)]
            with self.subTest(packager=packager):
                self.assertEqual(files(packager, package), {KEYRING_FILES[packager]: "-rw-r--r--"})
                content = member(packager, package, KEYRING_FILES[packager])
                self.assertEqual(content, expected[packager])
                self.assertEqual(archive_keyring.keyring_fingerprints(content),
                                 archive_keyring.fingerprints(keys))
                self.assertEqual(depends(packager, package), [], "the keyring package needs nothing")
        # Architecture-independent.
        self.assertEqual(run("dpkg-deb", "-f", str(self.packages[(KEYRING, "deb")]), "Architecture").strip(), "all")
        self.assertEqual(run("rpm", "-qp", "--qf", "%{ARCH}", str(self.packages[(KEYRING, "rpm")])).strip(),
                         "noarch")
        # The .deb is binary, the .rpm armoured.
        self.assertNotIn(b"-----BEGIN", expected["deb"])
        self.assertTrue(expected["rpm"].startswith(b"-----BEGIN PGP PUBLIC KEY BLOCK-----"))

    def test_the_keyring_is_a_plain_file_and_no_script_writes_trust(self) -> None:
        rpm = self.packages[(KEYRING, "rpm")]
        # Not %config: an upgrade replaces it even where it was edited.
        self.assertEqual(rpm_tag(rpm, "--configfiles"), [])
        self.assertEqual(run("rpm", "-qp", "--scripts", str(rpm)).strip(), "")
        control = run("dpkg-deb", "-I", str(self.packages[(KEYRING, "deb")]))
        for script in ("preinst", "postinst", "prerm", "postrm", "conffiles"):
            self.assertNotIn(script, control)
        # No maintainer script of any package writes a keyring, a signed-by=
        # or a gpgkey= line, or imports a key.
        for script in sorted((ROOT / "packaging/nfpm/scripts").rglob("*")):
            if script.is_file():
                with self.subTest(script=script.name):
                    text = script.read_text(errors="replace")
                    for needle in ("signed-by", "gpgkey", "rpm --import", "rpmkeys --import", "/usr/share/keyrings",
                                   "/etc/pki/rpm-gpg", "trusted.gpg", "apt-key"):
                        self.assertNotIn(needle, text)

    def test_the_electron_libraries_are_hard_and_cover_every_needed_entry(self) -> None:
        rpm_hard = set(depends("rpm", self.packages[(FULL, "rpm")]))
        deb_hard = {name for item in depends("deb", self.packages[(FULL, "deb")])
                    for name in names([alternative.strip() for alternative in item.split("|")])}
        arch_hard = set(names(depends("archlinux", self.packages[(FULL, "archlinux")])))
        for soname, (deb_name, arch_name) in NEEDED.items():
            with self.subTest(soname=soname):
                self.assertIn(f"{soname}()(64bit)", rpm_hard)
                self.assertIn(deb_name, deb_hard)
                self.assertIn(arch_name, arch_hard)
        # Every RPM soname dependency is one NEEDED entry: no stray library.
        sonames = {item.removesuffix("()(64bit)") for item in rpm_hard if item.endswith("()(64bit)")}
        self.assertEqual(sonames, set(NEEDED))
        # Ubuntu 24.04 and Debian 13 renamed these with a t64 suffix: each has
        # the alternative.
        for name in ("libgtk-3-0", "libasound2", "libglib2.0-0", "libcups2", "libatk1.0-0"):
            self.assertIn(f"{name}t64 | {name}", depends("deb", self.packages[(FULL, "deb")]), name)

    def test_the_desktop_stack_is_soft_except_on_arch(self) -> None:
        for packager, stack in DESKTOP_STACK.items():
            package = self.packages[(FULL, packager)]
            hard = set(names(depends(packager, package)))
            with self.subTest(packager=packager):
                if packager == "archlinux":
                    self.assertLessEqual(stack, hard)
                else:
                    self.assertLessEqual(stack, set(recommends(packager, package)))
                    self.assertEqual(stack & hard, set(), "a desktop-stack package is a hard dependency")
                    self.assertNotIn("fuse3", hard, "fuse3 comes through agent-harbor-fs")

    def test_chromium_is_recommended_only_as_a_real_package_on_debian(self) -> None:
        recommended = [item for item in deb_field(self.packages[(FULL, "deb")], "Recommends")
                       if names([item]) == ["chromium"]]
        self.assertEqual(recommended, ["chromium (>= 1)"],
                         "the .deb must recommend a real chromium, which Ubuntu's snap transitional cannot satisfy")
        # The RPM keeps Fedora's real chromium package, unversioned.
        self.assertIn("chromium", rpm_tag(self.packages[(FULL, "rpm")], "--recommends"))

    def test_the_other_soft_dependencies_are_arch_optdepends_under_arch_names(self) -> None:
        package = self.packages[(FULL, "archlinux")]
        self.assertEqual(set(recommends("archlinux", package)), ARCH_OPTDEPENDS)
        self.assertEqual(ARCH_OPTDEPENDS & set(names(depends("archlinux", package))), set())

    def test_ripgrep_is_soft_in_every_format_and_bubblewrap_hard(self) -> None:
        for packager in PACKAGERS:
            package = self.packages[(AI_TOOLS, packager)]
            hard = set(names(depends(packager, package)))
            with self.subTest(packager=packager):
                self.assertIn("bubblewrap", hard)
                self.assertNotIn("ripgrep", hard, "ripgrep must not be a hard dependency")
                if packager == "apk":
                    self.assertEqual(recommends(packager, package), [])
                else:
                    self.assertIn("ripgrep", recommends(packager, package))

    def test_the_apk_declares_no_gui_library_or_desktop_stack(self) -> None:
        hard = set(names(depends("apk", self.packages[(FULL, "apk")])))
        self.assertEqual(hard, {"tmux", FS, AI_TOOLS})


# A payload `ah` that does nothing: the maintainer scripts run it.
NO_OP_AH = "#!/bin/sh\nexit 0\n"
LOGIN_UNIT = "/root/.config/systemd/user/agent-harbor-daemon.service"


@unittest.skipUnless(os.environ.get("AH_NFPM_RELATIONS_CONTAINER_TEST") == "1",
                     "set AH_NFPM_RELATIONS_CONTAINER_TEST=1 to upgrade with the real package managers")
class UpgradeContainerTest(unittest.TestCase):
    """Each manager: the packages before BPP-M2p, upgraded to the new three in one transaction."""

    # image, package file extension, install-or-upgrade command, "which
    # package owns <path>" query.
    MANAGERS = {
        "deb": ("debian:12", "deb", "apt-get install -y {files}", "dpkg-query -S {path} | cut -d: -f1"),
        "rpm": ("rockylinux:9", "rpm", "dnf -y --disablerepo='*' install {files}",
                "rpm -qf --qf '%{{NAME}}\\n' {path}"),
        "archlinux": ("archlinux:latest", "pkg.tar.zst", "pacman -U --noconfirm {files}", "pacman -Qoq {path}"),
        "apk": ("alpine:latest", "apk", "apk add --allow-untrusted --no-network {files}",
                "apk info -q --who-owns {path} | sed 's/-[0-9].*//'"),
    }

    @classmethod
    def setUpClass(cls) -> None:
        require_tools("nfpm", "docker", "git")
        cls.work = Path(tempfile.mkdtemp(prefix="nfpm-relations-container-"))
        before = stage(cls.work / "stage-before", ah_script=NO_OP_AH)
        after = dict(stage(cls.work / "stage-after", ah_script=NO_OP_AH), VERSION="0.6.18")
        for packager in cls.MANAGERS:
            for name in NAMES:
                old = run("git", "-C", str(ROOT), "show", f"{BEFORE}:packaging/nfpm/{name}.yaml")
                build(keep_only_own_depends(expand(old, before)), packager, cls.work / packager / "before" / name)
                new = (ROOT / f"packaging/nfpm/{name}.yaml").read_text()
                build(keep_only_own_depends(expand(new, after), keep_keyring=True), packager,
                      cls.work / packager / "after" / name)
            if packager in KEYRING_PACKAGERS:
                build(expand((ROOT / f"packaging/nfpm/{KEYRING}.yaml").read_text(), after), packager,
                      cls.work / packager / "after" / KEYRING)

    @classmethod
    def tearDownClass(cls) -> None:
        shutil.rmtree(cls.work, ignore_errors=True)

    def test_an_earlier_agent_harbor_upgrades_and_hands_the_fs_files_back(self) -> None:
        for packager, (image, extension, install, owner) in self.MANAGERS.items():
            # Arch's earlier agent-harbor conflicted with agent-harbor-fs, so
            # it was never installed beside it there.
            starts = [(FULL, AI_TOOLS)] + ([] if packager == "archlinux" else [(FULL, FS, AI_TOOLS)])
            for start in starts:
                with self.subTest(packager=packager, start=start):
                    def file_args(stage_name: str, names_: tuple[str, ...]) -> str:
                        return " ".join(f"/p/{stage_name}/{name}/*.{extension}" for name in names_)
                    with Container(image, {self.work / packager: "/p"}) as container:
                        container.sh(install.format(files=file_args("before", start)))
                        container.sh(f"mkdir -p {Path(LOGIN_UNIT).parent} && echo stub > {LOGIN_UNIT}")
                        after = NAMES + ((KEYRING,) if packager in KEYRING_PACKAGERS else ())
                        result = container.sh(install.format(files=file_args("after", after)), check=False)
                        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                        def owners(path: str) -> set[str]:
                            return set(container.sh(owner.format(path=path)).stdout.split())
                        for path in ("/usr/bin/ah", "/usr/bin/oq"):
                            self.assertEqual(owners(path), {FULL}, path)
                        for path in ("/usr/bin/agentharborfs-fuse", "/usr/bin/agentharborfs-daemon"):
                            self.assertEqual(owners(path), {FS}, path)
                        container.sh("test -x /usr/bin/ah && test -x /usr/bin/agentharborfs-fuse"
                                     " && test -e /usr/lib/agent-harbor/pkg/0.6.18/bin/agentharborfs-fuse")
                        container.sh(f"test -f {LOGIN_UNIT}")
                        if packager in KEYRING_PACKAGERS:
                            self.assertEqual(owners(f"/{KEYRING_FILES[packager]}"), {KEYRING})



@unittest.skipUnless(os.environ.get("AH_NFPM_CHROMIUM_APT_TEST") == "1",
                     "set AH_NFPM_CHROMIUM_APT_TEST=1 (docker and network) to resolve chromium with the real apt")
class ChromiumRecommendsAptTest(unittest.TestCase):
    """H3 (a): apt installs Debian's chromium by default, and nothing of the snap on Ubuntu 24.04.

    The packages are the configs' own, with their real dependencies, resolved by
    `apt-get install -s` (a simulation: nothing is downloaded or installed)
    against each distribution's archive after `apt-get update`.
    """

    @classmethod
    def setUpClass(cls) -> None:
        require_tools("nfpm", "docker")
        cls.work = Path(tempfile.mkdtemp(prefix="nfpm-chromium-apt-"))
        variables = stage(cls.work / "stage")
        for name in NAMES:
            build(expand((ROOT / f"packaging/nfpm/{name}.yaml").read_text(), variables), "deb", cls.work / "p" / name)

    @classmethod
    def tearDownClass(cls) -> None:
        shutil.rmtree(cls.work, ignore_errors=True)

    def simulate(self, image: str) -> set[str]:
        """The names apt would install with agent-harbor on `image`."""
        with Container(image, {self.work / "p": "/p"}, network=True) as container:
            container.sh("apt-get update -qq", timeout=600)
            result = container.sh("apt-get install -s -y /p/*/*.deb", timeout=600)
        return {line.split()[1] for line in result.stdout.splitlines() if line.startswith("Inst ")}

    def test_ubuntu_gets_no_snap(self) -> None:
        installed = self.simulate("ubuntu:24.04")
        self.assertIn(FULL, installed)
        self.assertIn("sway", installed, "the other Recommends are still installed")
        self.assertEqual(installed & {"chromium", "chromium-browser", "snapd"}, set())

    def test_debian_gets_its_chromium(self) -> None:
        installed = self.simulate("debian:12")
        self.assertIn(FULL, installed)
        self.assertIn("chromium", installed)


if __name__ == "__main__":
    unittest.main()
