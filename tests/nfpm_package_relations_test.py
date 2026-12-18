#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""One agent-harbor package and its components (BPP-M2p, PKG-AREQ10).

specs/Packaging.md § Package Hierarchy, § System Dependencies and § Linux
Package Repositories (approved by Zahary Karadjov, 2026-11-21,
bpp-answers-2026-11-21d.md, amended: agent-harbor-cli removed at once):

- six nFPM configs, `agent-harbor`, `agent-harbor-fs`,
  `agent-harbor-ai-tools` and the keyring packages
  `agent-harbor-archive-keyring`, `agent-harbor-keyring` and
  `agent-harbor-keys`; the CLI-only `agent-harbor-cli` is retired;
- the keyring package (§ "The release key and its keyring package", approved
  2026-12-11 by ZK) is a .deb and an .rpm only, architecture-independent. The
  .deb installs /usr/share/keyrings/agent-harbor-archive-keyring.pgp, the
  binary keyring built from packaging/keys/; the .rpm installs
  /etc/pki/rpm-gpg/RPM-GPG-KEY-agent-harbor, the same keys armoured, as a
  plain file (not %config). Neither has a maintainer script. agent-harbor
  depends on it at its own version in the .deb and .rpm, and neither the
  dependency nor the keyring's files appear in the Arch or .apk packages;
- the Arch and .apk keyring packages (§ "Signed Arch and Alpine
  repositories", approved 2026-12-11 by ZK; guideline § 4): agent-harbor-keyring
  is an Arch package only, `any`, installing
  /usr/share/pacman/keyrings/agent-harbor.gpg (the same binary keyring),
  agent-harbor-trusted (`<FINGERPRINT>:4:` per key) and agent-harbor-revoked
  (empty), whose post_install and post_upgrade run
  `usr/bin/pacman-key --populate agent-harbor` only when
  `usr/bin/pacman-key -l` succeeds; agent-harbor-keys is an .apk only,
  `noarch`, installing /etc/apk/keys/<keyname>.rsa.pub for each key and no
  script. agent-harbor depends on its format's keyring package at its own
  version, and no other format's package names or carries it;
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
- no relation names a package Agent Harbor no longer builds (approved 2026-12-11
  by ZK, remove old package relations): no Replaces, Breaks, Conflicts or
  Obsoletes of agent-harbor-cli or agent-harbor-gui, and no agent-harbor-fs
  takeover of the files a pre-BPP-M2p agent-harbor carried. The only conflicts
  left are the apk and Arch packages' conflict with the distributions' `oq`.
  The relation format references: Debian Policy § 7.6
  (https://www.debian.org/doc/debian-policy/ch-relationships.html#s-replaces),
  RPM dependencies (https://rpm-software-management.github.io/rpm/manual/dependencies.html),
  .PKGINFO (https://wiki.archlinux.org/title/.PKGINFO) and the apk spec
  (https://wiki.alpinelinux.org/wiki/Apk_spec).

The static cases build real nFPM packages from the configs and read the
relations back the way each package manager does. With
AH_NFPM_RELATIONS_CONTAINER_TEST=1 and docker, the current packages are
installed on a clean host with the real apt/dpkg (debian:12), dnf/rpm
(rockylinux:9), pacman (archlinux:latest) and apk (alpine:latest), in
containers this test creates without network and removes by their IDs. Each
package manager then names the expected owner of each package's files, the
keyring package's included in every format. On Arch, pacman-key's keyring is
initialised first, as the install script does, and the keyring package's
scriptlet must then have imported and locally signed the keys.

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
from nfpm_packages import (APK_FIXTURE_KEYS, PACKAGERS, ROOT, Container, arch_hooks, build, expand,  # noqa: E402
                           files, keep_only_own_depends, member, pkginfo, require_tools, run, stage)
from check_nfpm_packages import ELECTRON_LIBRARIES  # noqa: E402  (nfpm_packages puts scripts/ on the path)
import apk_keys  # noqa: E402  (scripts/, as above)
import archive_keyring  # noqa: E402  (scripts/, as above)

FULL, FS, AI_TOOLS = "agent-harbor", "agent-harbor-fs", "agent-harbor-ai-tools"
# Packages Agent Harbor no longer builds: no relation may name them.
RETIRED = ("agent-harbor-cli", "agent-harbor-gui")
NAMES = (FULL, FS, AI_TOOLS)
# The keyring packages: agent-harbor-archive-keyring a .deb and an .rpm only,
# agent-harbor-keyring an Arch package only, agent-harbor-keys an .apk only.
KEYRING = "agent-harbor-archive-keyring"
PACMAN_KEYRING = "agent-harbor-keyring"
APK_KEYS = "agent-harbor-keys"
KEYRING_PACKAGERS = ("deb", "rpm")
KEYRING_OF = {"deb": KEYRING, "rpm": KEYRING, "archlinux": PACMAN_KEYRING, "apk": APK_KEYS}
KEYRING_FILES = {"deb": "usr/share/keyrings/agent-harbor-archive-keyring.pgp",
                 "rpm": "etc/pki/rpm-gpg/RPM-GPG-KEY-agent-harbor"}
PACMAN_KEYRING_FILES = ("usr/share/pacman/keyrings/agent-harbor.gpg", "usr/share/pacman/keyrings/agent-harbor-trusted",
                        "usr/share/pacman/keyrings/agent-harbor-revoked")
# Where any format's keyring package puts keys: no other package may.
KEY_PATHS = ("usr/share/keyrings/", "etc/pki/rpm-gpg/", "usr/share/pacman/keyrings/", "etc/apk/keys/")

EXPECTED = {
    FULL: {
        "deb": {"conflicts": [], "replaces": [], "breaks": []},
        "rpm": {"conflicts": [], "obsoletes": []},
        "archlinux": {"conflicts": ["oq"], "replaces": []},
        "apk": {"conflicts": ["oq"], "replaces": []},
    },
    FS: {
        "deb": {"conflicts": [], "replaces": [], "breaks": []},
        "rpm": {"conflicts": [], "obsoletes": []},
        "archlinux": {"conflicts": [], "replaces": []},
        "apk": {"conflicts": [], "replaces": []},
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
        for packager, keyring in KEYRING_OF.items():
            cls.packages[(keyring, packager)] = build(
                expand((ROOT / f"packaging/nfpm/{keyring}.yaml").read_text(), cls.variables), packager,
                cls.work / keyring / packager)

    @classmethod
    def tearDownClass(cls) -> None:
        shutil.rmtree(cls.work, ignore_errors=True)

    def test_the_cli_only_package_is_retired(self) -> None:
        configs = sorted(path.stem for path in (ROOT / "packaging/nfpm").glob("*.yaml"))
        self.assertEqual(configs, sorted(NAMES + (KEYRING, PACMAN_KEYRING, APK_KEYS)))

    def test_no_two_packages_install_one_path(self) -> None:
        for packager in PACKAGERS:
            names_ = NAMES + (KEYRING_OF[packager],)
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

    def test_no_relation_names_a_retired_package(self) -> None:
        # Every package of every format, the components and the keyring
        # included, and every relation field the reader knows.
        for packager in PACKAGERS:
            names_ = NAMES + (KEYRING_OF[packager],)
            for name in names_:
                actual = relations(packager, self.packages[(name, packager)])
                named = {target for values in actual.values() for target in names(values)}
                with self.subTest(config=name, packager=packager):
                    self.assertEqual(named & set(RETIRED), set())
                    # No package takes files from, or replaces, agent-harbor.
                    self.assertNotIn(FULL, named)
        # Vacuity guard: the reader does see a relation where one exists.
        self.assertEqual(relations("apk", self.packages[(FULL, "apk")])["conflicts"], ["oq"])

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

    def test_agent_harbor_requires_its_format_s_keyring_at_its_version_and_no_other(self) -> None:
        operator = {"deb": "{name} (= {version})", "rpm": "{name} = {version}", "archlinux": "{name}={version}",
                    "apk": "{name}={version}"}
        for packager in PACKAGERS:
            keyring = KEYRING_OF[packager]
            with self.subTest(packager=packager):
                hard = depends(packager, self.packages[(FULL, packager)])
                version = own_version(packager, self.packages[(keyring, packager)])
                self.assertEqual(version, own_version(packager, self.packages[(FULL, packager)]))
                self.assertIn(operator[packager].format(name=keyring, version=version), hard)
                self.assertNotIn(keyring, hard, "the relation must carry the version")
                # Another format's keyring package is never named.
                self.assertEqual(set(names(hard)) & (set(KEYRING_OF.values()) - {keyring}), set())
                # Only the keyring package carries keys.
                for name in NAMES:
                    listing = files(packager, self.packages[(name, packager)])
                    self.assertEqual({path for path in listing if path.startswith(KEY_PATHS)}, set(), name)

    def test_the_arch_keyring_package_carries_the_pacman_keyring_of_packaging_keys(self) -> None:
        package = self.packages[(PACMAN_KEYRING, "archlinux")]
        keys = ROOT / "packaging/keys"
        built = archive_keyring.pacman_files(keys)
        self.assertEqual(files("archlinux", package), {path: "-rw-r--r--" for path in PACMAN_KEYRING_FILES})
        for path in PACMAN_KEYRING_FILES:
            with self.subTest(path=path):
                self.assertEqual(member("archlinux", package, path), built[path.rsplit("/", 1)[1]])
        # The keys are packaging/keys', each trusted, none revoked.
        gpg = member("archlinux", package, PACMAN_KEYRING_FILES[0])
        self.assertEqual(gpg, archive_keyring.binary_keyring(keys))
        self.assertEqual(member("archlinux", package, PACMAN_KEYRING_FILES[1]).decode(),
                         "".join(f"{fpr}:4:\n" for fpr in archive_keyring.fingerprints(keys)))
        self.assertEqual(member("archlinux", package, PACMAN_KEYRING_FILES[2]), b"")
        info = dict(pkginfo(package))
        self.assertEqual(info["arch"], "any")
        self.assertEqual(depends("archlinux", package), [], "the keyring package needs nothing")
        # The scriptlet: one populate step, as post_install and post_upgrade,
        # guarded by `pacman-key -l` as archlinux-keyring.install guards it.
        hooks = arch_hooks(package)
        self.assertEqual(sorted(hooks), ["post_install", "post_upgrade"])
        self.assertEqual(hooks["post_install"], hooks["post_upgrade"])
        code = [line.strip() for line in hooks["post_install"].splitlines()
                if line.strip() and not line.strip().startswith("#")]
        self.assertEqual(code, ["if usr/bin/pacman-key -l >/dev/null 2>&1; then",
                                "usr/bin/pacman-key --populate agent-harbor", "fi"])

    def test_the_apk_keys_package_carries_the_alpine_keys(self) -> None:
        package = self.packages[(APK_KEYS, "apk")]
        keys = dict(apk_keys.load_keys(APK_FIXTURE_KEYS))
        self.assertTrue(keys, "vacuity guard: the stand-in key directory holds a key")
        self.assertEqual(files("apk", package), {f"etc/apk/keys/{name}": "-rw-r--r--" for name in keys})
        for name, content in keys.items():
            self.assertEqual(member("apk", package, f"etc/apk/keys/{name}"), content)
        self.assertEqual(dict(pkginfo(package))["arch"], "noarch")
        self.assertEqual(depends("apk", package), [])
        # No scriptlet: an upgrade replaces an unmodified key file.
        listing = run("bsdtar", "-tf", str(package)).split()
        self.assertEqual([entry for entry in listing if entry.startswith(".") and not entry.startswith(".PKGINFO")
                          and not entry.startswith(".SIGN.")], [])
        # nFPM builds it unsigned: the repository build signs it with RSA256.
        self.assertEqual([entry for entry in listing if entry.startswith(".SIGN.")], [])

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
        self.assertEqual(hard, {"tmux", FS, AI_TOOLS, APK_KEYS})


# A payload `ah` that does nothing: the maintainer scripts run it.
NO_OP_AH = "#!/bin/sh\nexit 0\n"


@unittest.skipUnless(os.environ.get("AH_NFPM_RELATIONS_CONTAINER_TEST") == "1",
                     "set AH_NFPM_RELATIONS_CONTAINER_TEST=1 to upgrade with the real package managers")
class InstallContainerTest(unittest.TestCase):
    """Each manager installs the current packages on a clean host in one transaction."""

    # image, package file extension, install command, "which package owns
    # <path>" query.
    MANAGERS = {
        "deb": ("debian:12", "deb", "apt-get install -y {files}", "dpkg-query -S {path} | cut -d: -f1"),
        "rpm": ("rockylinux:9", "rpm", "dnf -y --disablerepo='*' install {files}",
                "rpm -qf --qf '%{{NAME}}\\n' {path}"),
        # pacman-key --init first, as the install script does: the image's
        # keyring has the Arch keys but no local master key to sign with.
        "archlinux": ("archlinux:latest", "pkg.tar.zst",
                      "pacman-key --init >/dev/null 2>&1 && pacman -U --noconfirm {files}", "pacman -Qoq {path}"),
        # Unsigned local files: nFPM builds the .apk files unsigned, and the
        # repository build signs them (tests/install-script-signed-repos-test
        # installs signed ones without this option).
        "apk": ("alpine:latest", "apk", "apk add --allow-untrusted --no-network {files}",
                "apk info -q --who-owns {path} | sed 's/-[0-9].*//'"),
    }

    @classmethod
    def setUpClass(cls) -> None:
        require_tools("nfpm", "docker")
        cls.work = Path(tempfile.mkdtemp(prefix="nfpm-relations-container-"))
        variables = dict(stage(cls.work / "stage", ah_script=NO_OP_AH), VERSION="0.6.18")
        for packager in cls.MANAGERS:
            for name in NAMES:
                config = (ROOT / f"packaging/nfpm/{name}.yaml").read_text()
                build(keep_only_own_depends(expand(config, variables), keep_keyring=True), packager,
                      cls.work / packager / name)
            keyring = KEYRING_OF[packager]
            build(expand((ROOT / f"packaging/nfpm/{keyring}.yaml").read_text(), variables), packager,
                  cls.work / packager / keyring)

    @classmethod
    def tearDownClass(cls) -> None:
        shutil.rmtree(cls.work, ignore_errors=True)

    def test_the_current_packages_install_and_own_their_files(self) -> None:
        for packager, (image, extension, install, owner) in self.MANAGERS.items():
            with self.subTest(packager=packager):
                names_ = NAMES + (KEYRING_OF[packager],)
                file_args = " ".join(f"/p/{name}/*.{extension}" for name in names_)
                with Container(image, {self.work / packager: "/p"}) as container:
                    result = container.sh(install.format(files=file_args), check=False)
                    self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

                    def owners(path: str) -> set[str]:
                        return set(container.sh(owner.format(path=path)).stdout.split())
                    for path in ("/usr/bin/ah", "/usr/bin/oq"):
                        self.assertEqual(owners(path), {FULL}, path)
                    for path in ("/usr/bin/agentharborfs-fuse", "/usr/bin/agentharborfs-daemon"):
                        self.assertEqual(owners(path), {FS}, path)
                    container.sh("test -x /usr/bin/ah && test -x /usr/bin/agentharborfs-fuse"
                                 " && test -e /usr/lib/agent-harbor/pkg/0.6.18/bin/agentharborfs-fuse")
                    if packager in KEYRING_PACKAGERS:
                        self.assertEqual(owners(f"/{KEYRING_FILES[packager]}"), {KEYRING})
                    elif packager == "archlinux":
                        for path in PACMAN_KEYRING_FILES:
                            self.assertEqual(owners(f"/{path}"), {PACMAN_KEYRING}, path)
                        # The scriptlet populated pacman's keyring: each key
                        # is there and valid through the local master key's
                        # signature (validity f or u in `--with-colons`).
                        for fpr in archive_keyring.fingerprints(ROOT / "packaging/keys"):
                            listing = container.sh(f"gpg --homedir /etc/pacman.d/gnupg --batch --with-colons"
                                                   f" --list-keys {fpr}").stdout
                            validity = next(line.split(":")[1] for line in listing.splitlines()
                                            if line.startswith("pub:"))
                            self.assertIn(validity, ("f", "u"), listing)
                    else:
                        for name, _ in apk_keys.load_keys(APK_FIXTURE_KEYS):
                            self.assertEqual(owners(f"/etc/apk/keys/{name}"), {APK_KEYS}, name)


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
