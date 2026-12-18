#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Check the nFPM packages a release built, before they are published (IS-M9).

The nFPM configs (packaging/nfpm/*.yaml) each build a .deb, an .rpm, an Arch
package and an .apk, except the keyring packages, each built in its own
formats only (FORMATS): agent-harbor-archive-keyring a .deb and an .rpm,
agent-harbor-keyring an Arch package, agent-harbor-keys an .apk. For the package files in a directory (the release's
dist/), this refuses:

- a package missing in one of its formats, or present twice;
- a package file of any other name, such as the retired CLI-only
  agent-harbor-cli (BPP-M2p, specs/Packaging.md PKG-AREQ10), or in a format
  its config is not built in (an Arch agent-harbor-archive-keyring, for
  example);
- a path that two packages install (BPP-M2p: agent-harbor depends on
  agent-harbor-fs and agent-harbor-ai-tools instead of carrying their files);
- an `agent-harbor` package without the Electron app's launcher
  (usr/lib/agent-harbor/pkg/<version>/opt/agent-harbor/electron/agent-harbor-gui);
- a format that installs other paths, or other modes, than the others
  (format parity, G3), except the entries a config restricts to one packager
  (`packager:`, the .apk's OpenRC service);
- an `agent-harbor` package without /usr/bin/ah and
  /usr/bin/oq, or a /usr/bin entry without its payload under
  usr/lib/agent-harbor/pkg/<version>/bin/ (G5), except
  /usr/bin/agent-harbor-gui, whose payload is the Electron app (BPP-M2p);
- an Arch package whose .INSTALL has post_install() but no identical
  post_upgrade(), or an .apk with a .post-install but no identical
  .post-upgrade: pacman and apk run only those on an upgrade, so the new
  version would never be activated (G2);
- with --ah-channel, an `ah` payload whose `--version` does not report that
  build channel (specs/Local-State-Channels.md § Build channels);
- with --electron-libraries, an `agent-harbor` .deb, .rpm or Arch package
  whose Electron executable links a library (an ELF NEEDED entry) that the
  package does not depend on, or that ELECTRON_LIBRARIES does not name
  (BPP-M2p, specs/Packaging.md § System Dependencies): the release reads the
  executable it ships, so an Electron upgrade that links a new library fails
  here;
- an `agent-harbor` package whose Electron tree carries a locale
  (locales/<locale>.pak) that electron-builder.yml's electronLanguages does
  not keep (BPP-M2p size follow-up);
- an `agent-harbor` package whose Electron app has no resources/cli/ah, or
  carries one of the package's own bin/ payloads in resources/cli/ as
  anything but a relative link that resolves to that payload (BPP-M2p size
  follow-up: one copy of each CLI binary, scripts/stage-nfpm-electron-tree.sh);
- with --stripped-ah, an `ah` payload that still has its symbol table
  (BPP-M2p size follow-up: nix/packages.nix strips the ah-portable outputs);
- an agent-harbor-archive-keyring package whose keyring file is not exactly
  the keyring scripts/archive_keyring.py builds from <root>/packaging/keys/
  (binary in the .deb, armoured in the .rpm), or that installs anything else
  (specs/Packaging.md § "The release key and its keyring package": the
  package carries exactly the trusted keys);
- an agent-harbor-keyring package whose files are not exactly
  /usr/share/pacman/keyrings/agent-harbor.gpg, agent-harbor-trusted and
  agent-harbor-revoked as `scripts/archive_keyring.py build-pacman` builds
  them from <root>/packaging/keys/, or an agent-harbor-keys package whose
  files are not exactly /etc/apk/keys/<keyname>.rsa.pub for each key of
  <root>/packaging/keys/apk/, byte for byte (§ "Signed Arch and Alpine
  repositories").

Packages are read the way each package manager reads them: dpkg-deb for the
.deb, rpm and rpm2cpio for the .rpm, bsdtar for the Arch package and the
.apk. Usable as a library: tests/lib/nfpm_packages.py reads packages with the
functions below.

Usage: check_nfpm_packages.py [--root <repo>] [--apk-keys-dir <dir>] [--ah-channel release|dev] [--electron-libraries]
                              [--stripped-ah] <dist>
"""

from __future__ import annotations

import argparse
import posixpath
import re
import struct
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(Path(__file__).resolve().parent))
import apk_keys  # noqa: E402
import archive_keyring  # noqa: E402

KEYRING = "agent-harbor-archive-keyring"
PACMAN_KEYRING = "agent-harbor-keyring"
APK_KEYS = "agent-harbor-keys"
KEYRING_PACKAGES = (KEYRING, PACMAN_KEYRING, APK_KEYS)
NAMES = ("agent-harbor", "agent-harbor-fs", "agent-harbor-ai-tools") + KEYRING_PACKAGES
PACKAGERS = ("apk", "archlinux", "deb", "rpm")
# The formats each config is built in: each keyring package only in the
# formats of the repositories its keys sign.
FORMATS = {name: PACKAGERS for name in NAMES} | {KEYRING: ("deb", "rpm"), PACMAN_KEYRING: ("archlinux",),
                                                APK_KEYS: ("apk",)}
# The file agent-harbor-archive-keyring installs in each of its formats.
KEYRING_FILES = {"deb": "usr/share/keyrings/agent-harbor-archive-keyring.pgp",
                 "rpm": "etc/pki/rpm-gpg/RPM-GPG-KEY-agent-harbor"}
# Where agent-harbor-keyring and agent-harbor-keys install their files.
PACMAN_KEYRING_DIR = "usr/share/pacman/keyrings/"
APK_KEYS_DIR = "etc/apk/keys/"
# The nFPM file names: <name>_<version>-<release>_<arch>.deb,
# <name>-<version>-<release>.<arch>.rpm, <name>-<version>-<release>-<arch>.pkg.tar.zst
# and <name>_<version>-r<release>_<arch>.apk. A digit after the separator
# keeps `agent-harbor` from matching `agent-harbor-cli`, and the Nix
# bundler's `*-nix` files.
FILE_NAME = {
    "deb": lambda name: re.compile(rf"^{re.escape(name)}_\d[^_]*_[a-z0-9]+\.deb$"),
    "rpm": lambda name: re.compile(rf"^{re.escape(name)}-\d[^/]*\.[a-z0-9_]+\.rpm$"),
    "archlinux": lambda name: re.compile(rf"^{re.escape(name)}-\d[^/]*\.pkg\.tar\.zst$"),
    "apk": lambda name: re.compile(rf"^{re.escape(name)}_\d[^_]*_[a-z0-9_]+\.apk$"),
}
# The package that puts the CLI on PATH and carries the Electron app
# (specs/Packaging.md § Package Components, § Package Hierarchy).
CLI_PACKAGES = ("agent-harbor",)
ELECTRON_LAUNCHER = re.compile(r"^usr/lib/agent-harbor/pkg/[^/]+/opt/agent-harbor/electron/agent-harbor-gui$")
# The /usr/bin launcher of that app (packaging/nfpm/launchers/agent-harbor-launcher).
GUI_LAUNCHER = "agent-harbor-gui"
# Any package file, by extension: a file of one of these that no config's
# pattern matches is a package the release must not publish.
PACKAGE_SUFFIXES = (".deb", ".rpm", ".pkg.tar.zst", ".apk")
NIX_BUNDLE = re.compile(r"-nix[_-]\d")
PAYLOAD = re.compile(r"^usr/lib/agent-harbor/pkg/(?P<version>[^/]+)/bin/(?P<name>[^/]+)$")
# nFPM writes each Arch hook as `function <name>() {`, the script's lines,
# and a closing `}` line, one after the other.
FUNCTION_HEADER = re.compile(r"^function (\w+)\(\) \{$", re.M)
# One `contents:` entry of an nFPM config.
ENTRY = re.compile(r"^  - src: .*\n(?P<body>(?:    .*\n)+)", re.M)


def run(*command: str) -> str:
    return subprocess.run(command, capture_output=True, text=True, check=True).stdout


def pkginfo(package: Path) -> list[tuple[str, str]]:
    """The `key = value` lines of an apk or Arch package's `.PKGINFO`."""
    info = run("bsdtar", "-xOf", str(package), ".PKGINFO")
    return [(key.strip(), value.strip()) for key, _, value in
            (line.partition("=") for line in info.splitlines() if " = " in line)]


def files(packager: str, package: Path) -> dict[str, str]:
    """Each regular file or link the package installs (path without a leading
    `./` or `/`) mapped to its mode string, `l` for a symbolic link.
    Directories and the apk/Arch metadata members (`.PKGINFO`, `.INSTALL`,
    `.post-install`, ...) are left out."""
    # Each listing is `<mode> <fields...> <path>`, the path last and possibly
    # holding spaces; a symbolic link's path is followed by ` -> <target>`.
    # dpkg-deb -c: mode, owner/group, size, date, time (dpkg-deb(1)); bsdtar
    # -tv: mode, links, owner, group, size, month, day, time or year
    # (bsdtar(1), the `ls -l` layout); the rpm query prints only mode and path.
    if packager == "deb":
        lines, fields = run("dpkg-deb", "-c", str(package)).splitlines(), 5
    elif packager == "rpm":
        lines, fields = run("rpm", "-qp", "--qf", "[%{FILEMODES:perms} %{FILENAMES}\n]", str(package)).splitlines(), 1
    else:
        lines, fields = run("bsdtar", "-tvf", str(package)).splitlines(), 8
    entries = []
    for line in lines:
        if not line.strip():
            continue
        columns = line.split(None, fields)
        mode, path = columns[0], columns[-1]
        if mode.startswith("l"):
            if packager != "rpm":
                path = path.split(" -> ", 1)[0]
            # A link's own permission bits mean nothing on Linux (symlink(7)),
            # and the formats record them differently (the .deb rw-r--r--,
            # the others ---------): only the type is compared.
            mode = "l"
        entries.append((path, mode))
    result = {}
    for path, mode in entries:
        path = path.removeprefix("./").lstrip("/")
        if not path or mode.startswith("d") or path.startswith("."):
            continue
        result[path] = mode
    return result


def link_targets(packager: str, package: Path) -> dict[str, str]:
    """Each symbolic link the package installs (path as `files()` lists it) mapped to its target.

    dpkg-deb -c and bsdtar -tv print a link as `<path> -> <target>`; the rpm
    query prints FILELINKTOS beside each name, empty for anything but a link
    (https://rpm-software-management.github.io/rpm/manual/queryformat.html).
    """
    if packager == "rpm":
        pairs = (line.split("\t", 1) for line in
                 run("rpm", "-qp", "--qf", "[%{FILENAMES}\t%{FILELINKTOS}\n]", str(package)).splitlines() if line)
        entries = [(path, target) for path, target in pairs if target]
    else:
        lines = run("dpkg-deb", "-c", str(package)) if packager == "deb" else run("bsdtar", "-tvf", str(package))
        fields = 5 if packager == "deb" else 8
        entries = [tuple(line.split(None, fields)[-1].split(" -> ", 1)) for line in lines.splitlines()
                   if line.startswith("l")]
    return {path.removeprefix("./").lstrip("/"): target for path, target in entries}


def member(packager: str, package: Path, path: str) -> bytes:
    """The bytes of one installed file (path as `files()` lists it)."""
    if packager in ("deb", "rpm"):
        archive = subprocess.run(["dpkg-deb", "--fsys-tarfile", str(package)] if packager == "deb"
                                 else ["rpm2cpio", str(package)], capture_output=True, check=True).stdout
        return subprocess.run(["bsdtar", "-xOf", "-", f"./{path}"], input=archive, capture_output=True,
                              check=True).stdout
    return subprocess.run(["bsdtar", "-xOf", str(package), path], capture_output=True, check=True).stdout


def arch_hooks(package: Path) -> dict[str, str]:
    """The functions of an Arch package's `.INSTALL`, by name (none if it has no `.INSTALL`)."""
    if ".INSTALL" not in run("bsdtar", "-tf", str(package)).splitlines():
        return {}
    text = run("bsdtar", "-xOf", str(package), ".INSTALL")
    headers = list(FUNCTION_HEADER.finditer(text))
    hooks = {}
    for index, header in enumerate(headers):
        end = headers[index + 1].start() if index + 1 < len(headers) else len(text)
        body = text[header.end():end].strip()
        if not body.endswith("}"):
            raise ValueError(f"{package}: {header.group(1)}() does not end in a closing brace")
        hooks[header.group(1)] = body[:-1].strip()
    return hooks


def apk_hooks(package: Path) -> dict[str, str]:
    """The apk's maintainer scripts (`.post-install`, `.post-upgrade`, ...), by member name."""
    members = [name for name in run("bsdtar", "-tf", str(package)).splitlines()
               if name.startswith(".") and name != ".PKGINFO"]
    return {name: run("bsdtar", "-xOf", str(package), name) for name in members}


def upgrade_hook_problems(packager: str, package: Path) -> list[str]:
    """Why a pacman or apk upgrade of this package would skip its install hook."""
    if packager == "archlinux":
        hooks, install, upgrade = arch_hooks(package), "post_install", "post_upgrade"
    elif packager == "apk":
        hooks, install, upgrade = apk_hooks(package), ".post-install", ".post-upgrade"
    else:
        return []
    if install not in hooks:
        return []
    if upgrade not in hooks:
        return [f"{package.name}: has {install} but no {upgrade}, so an upgrade does not activate it"]
    if hooks[upgrade] != hooks[install]:
        return [f"{package.name}: {upgrade} differs from {install}"]
    return []


def packager_only_paths(config_text: str) -> dict[str, str]:
    """The `dst:` of each `contents:` entry an nFPM config restricts to one packager."""
    result = {}
    for entry in ENTRY.finditer(config_text):
        body = entry.group("body")
        packager = re.search(r"^    packager: (\S+)$", body, re.M)
        destination = re.search(r"^    dst: (\S+)$", body, re.M)
        if packager and destination:
            result[destination.group(1).lstrip("/")] = packager.group(1)
    return result


def parity_problems(listings: dict[str, dict[str, str]], only: dict[str, str]) -> list[str]:
    """Every difference between the formats' listings of one package, as readable lines."""
    problems = []
    for path, packager in only.items():
        for format_, listing in listings.items():
            if (path in listing) != (format_ == packager):
                problems.append(f"{path} is {'in' if path in listing else 'missing from'} the {format_} package")
    common = {format_: {path: mode for path, mode in listing.items() if path not in only}
              for format_, listing in listings.items()}
    reference_format = sorted(common)[0]
    reference = common[reference_format]
    for format_, listing in sorted(common.items()):
        for path in sorted(set(reference) ^ set(listing)):
            owner = format_ if path in listing else reference_format
            problems.append(f"{path} is only in the {owner} package of the pair {reference_format}/{format_}")
        for path in sorted(set(reference) & set(listing)):
            if reference[path] != listing[path]:
                problems.append(f"{path}: mode {reference[path]} ({reference_format}) != {listing[path]} ({format_})")
    return problems


def find_packages(dist: Path) -> tuple[dict[str, dict[str, Path]], list[str]]:
    """The package file of each (name, format) in `dist`, and the problems finding them."""
    found: dict[str, dict[str, Path]] = {name: {} for name in NAMES}
    problems = []
    for name in NAMES:
        for packager in FORMATS[name]:
            pattern = FILE_NAME[packager](name)
            matches = sorted(path for path in dist.iterdir() if pattern.match(path.name))
            if len(matches) != 1:
                problems.append(f"{name}: expected one {packager} package in {dist}, found "
                                f"{[path.name for path in matches] or 'none'}")
            else:
                found[name][packager] = matches[0]
    known = {path for packages in found.values() for path in packages.values()}
    for path in sorted(dist.iterdir()):
        # The Nix bundler's `agent-harbor-fs-nix` files are release assets,
        # never repository input (specs/Packaging.md, 1. Nix Bundler Packages).
        if path.name.endswith(PACKAGE_SUFFIXES) and path not in known and not NIX_BUNDLE.search(path.name) and not any(
                FILE_NAME[packager](name).match(path.name) for name in NAMES for packager in FORMATS[name]):
            problems.append(f"{path.name}: not a package of packaging/nfpm ({', '.join(NAMES)})")
    return found, problems


def ah_channel_problems(ah: bytes, label: str, channel: str) -> list[str]:
    """Whether the `ah` executable `ah` reports `channel <channel>` in `--version`.

    `label` names it in the problem. Shared with scripts/check_tarball_ah_channel.py,
    so every published `ah` is held to one rule: `--version` exits 0 and names the
    channel (crates/ah-domain-types/build.rs; a dev build prints
    "ah <version>-dev (channel dev, checkout <id>)").
    """
    with tempfile.TemporaryDirectory(prefix="published-ah-") as temporary:
        path = Path(temporary) / "ah"
        path.write_bytes(ah)
        path.chmod(0o755)
        try:
            result = subprocess.run([str(path), "--version"], capture_output=True, text=True, timeout=60)
        except (OSError, subprocess.TimeoutExpired) as error:
            # A binary of another architecture (ENOEXEC) or one that hangs is a
            # refusal with its reason, not a traceback.
            return [f"{label} --version cannot run: {error}"]
    reported = (result.stdout + result.stderr).strip()
    if result.returncode or f"channel {channel}" not in reported:
        return [f"{label} --version reports {reported!r} (exit {result.returncode}), not channel {channel}"]
    return []


# The libraries the bundled Electron executable links (its ELF NEEDED entries),
# each with the Debian package and the Arch package that ship it; the RPM
# declares the soname capability itself. glibc's own libraries and libgcc_s,
# which every glibc host has, and the libraries Electron bundles beside itself
# (libffmpeg.so, ...) are not dependencies. The release check reads the real
# executable's NEEDED list and refuses one this table does not name, so an
# Electron upgrade that links a new library fails the release instead of
# shipping a package whose app cannot start (BPP-M2p; specs/Packaging.md
# § System Dependencies). Recorded from v0.6.17's agent-harbor-gui.bin
# (`readelf -d`), Electron 44.
ELECTRON_LIBRARIES = {
    "libglib-2.0.so.0": ("libglib2.0-0", "glib2"), "libgobject-2.0.so.0": ("libglib2.0-0", "glib2"),
    "libgio-2.0.so.0": ("libglib2.0-0", "glib2"), "libnss3.so": ("libnss3", "nss"),
    "libnssutil3.so": ("libnss3", "nss"), "libsmime3.so": ("libnss3", "nss"), "libnspr4.so": ("libnspr4", "nspr"),
    "libdbus-1.so.3": ("libdbus-1-3", "dbus"), "libatk-1.0.so.0": ("libatk1.0-0", "at-spi2-core"),
    "libatk-bridge-2.0.so.0": ("libatk-bridge2.0-0", "at-spi2-core"),
    "libatspi.so.0": ("libatspi2.0-0", "at-spi2-core"), "libcups.so.2": ("libcups2", "libcups"),
    "libdrm.so.2": ("libdrm2", "libdrm"), "libgbm.so.1": ("libgbm1", "mesa"),
    "libgtk-3.so.0": ("libgtk-3-0", "gtk3"), "libpango-1.0.so.0": ("libpango-1.0-0", "pango"),
    "libcairo.so.2": ("libcairo2", "cairo"), "libX11.so.6": ("libx11-6", "libx11"),
    "libXcomposite.so.1": ("libxcomposite1", "libxcomposite"), "libXdamage.so.1": ("libxdamage1", "libxdamage"),
    "libXext.so.6": ("libxext6", "libxext"), "libXfixes.so.3": ("libxfixes3", "libxfixes"),
    "libXrandr.so.2": ("libxrandr2", "libxrandr"), "libxcb.so.1": ("libxcb1", "libxcb"),
    "libxkbcommon.so.0": ("libxkbcommon0", "libxkbcommon"), "libexpat.so.1": ("libexpat1", "expat"),
    "libudev.so.1": ("libudev1", "systemd-libs"), "libasound.so.2": ("libasound2", "alsa-lib"),
}
# glibc's libraries and the GCC runtime: on every glibc host, never declared.
SYSTEM_LIBRARIES = re.compile(r"^(libc|libm|libdl|libpthread|librt|libresolv|libutil|libgcc_s)\.so\.\d+$"
                              r"|^ld-linux[-a-z0-9_]*\.so\.\d+$")


def elf_needed(data: bytes) -> list[str]:
    """The DT_NEEDED entries of an ELF executable, in order.

    Reads the program headers (ELF specification, "Program Header" and
    "Dynamic Section": https://refspecs.linuxfoundation.org/elf/gabi4+/contents.html):
    the PT_DYNAMIC segment's DT_NEEDED and DT_STRTAB entries, with the string
    table's address mapped to a file offset through the PT_LOAD that holds it.
    Raises ValueError for data that is not a dynamically linked ELF file.
    """
    if data[:4] != b"\x7fELF":
        raise ValueError("not an ELF file")
    wide, order = {1: False, 2: True}.get(data[4]), {1: "<", 2: ">"}.get(data[5])
    if wide is None or order is None:
        raise ValueError("unknown ELF class or data encoding")
    if wide:
        phoff, = struct.unpack_from(order + "Q", data, 0x20)
        phentsize, phnum = struct.unpack_from(order + "HH", data, 0x36)
        header, dyn = order + "IIQQQQQQ", order + "qQ"
    else:
        phoff, = struct.unpack_from(order + "I", data, 0x1C)
        phentsize, phnum = struct.unpack_from(order + "HH", data, 0x2A)
        header, dyn = order + "IIIIIIII", order + "iI"
    loads, dynamic = [], None
    for index in range(phnum):
        fields = struct.unpack_from(header, data, phoff + index * phentsize)
        if wide:
            p_type, _flags, p_offset, p_vaddr, _paddr, p_filesz = fields[:6]
        else:
            p_type, p_offset, p_vaddr, _paddr, p_filesz = fields[:5]
        if p_type == 1:
            loads.append((p_vaddr, p_offset, p_filesz))
        elif p_type == 2:
            dynamic = (p_offset, p_filesz)
    if dynamic is None:
        raise ValueError("no dynamic section (a static executable)")
    needed, strtab, entry = [], None, struct.calcsize(dyn)
    for offset in range(dynamic[0], dynamic[0] + dynamic[1], entry):
        tag, value = struct.unpack_from(dyn, data, offset)
        if tag == 0:
            break
        if tag == 1:
            needed.append(value)
        elif tag == 5:
            strtab = value
    if strtab is None:
        raise ValueError("no DT_STRTAB")
    base = next((offset + strtab - vaddr for vaddr, offset, size in loads if vaddr <= strtab < vaddr + size), None)
    if base is None:
        raise ValueError("DT_STRTAB is outside every loaded segment")
    return [data[base + name:data.index(b"\0", base + name)].decode() for name in needed]


ELECTRON_LOCALE = re.compile(r"^usr/lib/agent-harbor/pkg/[^/]+/opt/agent-harbor/electron/locales/(?P<locale>[^/]+)\.pak$")
ELECTRON_LANGUAGES = re.compile(r"^electronLanguages:\n((?:  - .*\n)+)", re.M)


def electron_languages(root: Path) -> set[str]:
    """The locales electron-builder.yml's electronLanguages keeps (BPP-M2p size follow-up)."""
    config = root / "electron-app/electron-builder.yml"
    match = ELECTRON_LANGUAGES.search(config.read_text()) if config.is_file() else None
    if not match:
        return set()
    return {line.split("- ", 1)[1].strip().strip("'\"") for line in match.group(1).splitlines()}


def locale_problems(package: Path, listing: dict[str, str], languages: set[str]) -> list[str]:
    """An Electron tree with a locale electronLanguages does not keep (each is about 250 KB)."""
    locales = {match.group("locale") for path in listing if (match := ELECTRON_LOCALE.match(path))}
    extra = sorted(locales - languages)
    if locales and extra:
        return [f"{package.name}: the Electron tree carries locales electron-builder.yml's electronLanguages does "
                f"not keep: {', '.join(extra)}"]
    return []


ELECTRON_DIR = re.compile(r"^usr/lib/agent-harbor/pkg/[^/]+/opt/agent-harbor/electron/")
ELECTRON_EXECUTABLE = re.compile(r"^usr/lib/agent-harbor/pkg/[^/]+/opt/agent-harbor/electron/agent-harbor-gui(\.bin)?$")


def electron_mode_problems(package: Path, listing: dict[str, str]) -> list[str]:
    """The Electron app's files that an ordinary user cannot read.

    nFPM packages a tree with the modes its source has. An unpacked app that
    arrives with `resources/app.asar` at 0600 installs a payload only root can
    open: the app, started by anyone else, exits with status 1 and
    FILE_ERROR_ACCESS_DENIED (release dry run 45219458527). `listing` maps each
    regular file to its `ls -l` mode string (files() above); a symbolic link is
    `l` and its own bits mean nothing, so it is skipped. Other-read is the
    fourth column of the third triplet: the user that runs the app is neither
    root nor in root's group.
    """
    unreadable = sorted(path for path, mode in listing.items()
                        if ELECTRON_DIR.match(path) and mode != "l" and not (len(mode) >= 10 and mode[7] == "r"))
    if not unreadable:
        return []
    shown = ", ".join(f"{path.rsplit('/', 1)[1]} ({listing[path]})" for path in unreadable[:3])
    return [f"{package.name}: {len(unreadable)} Electron file(s) are not readable by other users, such as {shown}; "
            "the app cannot start for an ordinary user (scripts/build-lightweight-packages.sh must chmod the tree "
            "before nfpm)"]


ELECTRON_CLI = re.compile(r"^(?P<payload>usr/lib/agent-harbor/pkg/[^/]+/)opt/agent-harbor/electron/resources/cli/"
                          r"(?P<name>[^/]+)$")


def electron_cli_link_problems(package: Path, listing: dict[str, str], links: dict[str, str]) -> list[str]:
    """The app's CLI copies that are not links to the package's own payload (BPP-M2p size follow-up).

    The nFPM agent-harbor carries each CLI binary once, in
    <payload>/bin/, and the Electron app's resources/cli/<name> is a relative
    link to it (scripts/stage-nfpm-electron-tree.sh). A relative link keeps
    resolving in each activated copy of the payload; an absolute one would
    point back into the package-source directory. `listing` is files(),
    `links` link_targets(). Files in resources/cli/ with no bin/ payload of
    that name (ah-background) are not this check's business.
    """
    problems = []
    cli = {match.group("name"): (path, match.group("payload")) for path in listing
           if (match := ELECTRON_CLI.match(path))}
    if "ah" not in cli:
        versions = sorted({match.group("version") for path in listing if (match := PAYLOAD.match(path))})
        shown = (f"usr/lib/agent-harbor/pkg/{versions[0]}/opt/agent-harbor/electron/resources/cli/ah" if versions
                 else "resources/cli/ah")
        return [f"{package.name}: the Electron app has no {shown}"]
    for name, (path, payload) in sorted(cli.items(), key=lambda item: item[1][0]):
        wanted = f"{payload}bin/{name}"
        if wanted not in listing or listing[wanted] == "l":
            continue
        if listing[path] != "l":
            problems.append(f"{package.name}: {path} is a regular file, not a link to {wanted}: the package would "
                            "carry that binary twice")
            continue
        target = links.get(path, "")
        if target.startswith("/"):
            problems.append(f"{package.name}: {path} links to {target}, an absolute path; the link must be "
                            f"relative, to {wanted}, so that it holds in each activated copy")
            continue
        resolved = posixpath.normpath(posixpath.join(posixpath.dirname(path), target))
        if resolved != wanted:
            problems.append(f"{package.name}: {path} links to {target}, which resolves to {resolved}, not {wanted}")
    return problems


def elf_section_names(data: bytes) -> set[str]:
    """The names of an ELF file's sections, read from its section header table.

    ELF specification, "Sections" (https://refspecs.linuxfoundation.org/elf/gabi4+/ch4.sheader.html):
    e_shoff, e_shentsize and e_shnum locate the headers, and e_shstrndx names
    the section whose string table holds each header's sh_name. Raises
    ValueError for data that is not an ELF file.
    """
    if data[:4] != b"\x7fELF":
        raise ValueError("not an ELF file")
    wide, order = {1: False, 2: True}.get(data[4]), {1: "<", 2: ">"}.get(data[5])
    if wide is None or order is None:
        raise ValueError("unknown ELF class or data encoding")
    if wide:
        shoff, = struct.unpack_from(order + "Q", data, 0x28)
        shentsize, shnum, shstrndx = struct.unpack_from(order + "HHH", data, 0x3A)
        header, name_at, offset_at = order + "IIQQQQIIQQ", 0, 4
    else:
        shoff, = struct.unpack_from(order + "I", data, 0x20)
        shentsize, shnum, shstrndx = struct.unpack_from(order + "HHH", data, 0x2E)
        header, name_at, offset_at = order + "IIIIIIIIII", 0, 4
    if shoff == 0 or shnum == 0 or shstrndx >= shnum:
        return set()
    headers = [struct.unpack_from(header, data, shoff + index * shentsize) for index in range(shnum)]
    strings = headers[shstrndx][offset_at]
    names = set()
    for fields in headers:
        start = strings + fields[name_at]
        names.add(data[start:data.index(b"\0", start)].decode(errors="replace"))
    return names


def stripped_problems(ah: bytes, label: str) -> list[str]:
    """Whether the `ah` executable still has a symbol table or debug sections (BPP-M2p size follow-up)."""
    try:
        sections = elf_section_names(ah)
    except (ValueError, struct.error) as error:
        return [f"{label}: {error}"]
    kept = sorted(name for name in sections if name in (".symtab", ".strtab") or name.startswith(".debug"))
    if kept:
        return [f"{label} is not stripped: it has {', '.join(kept)} (nix/packages.nix strips the ah-portable "
                "outputs)"]
    return []


def declared_depends(packager: str, package: Path) -> set[str]:
    """The package names (deb: every alternative; rpm: the capabilities) a package hard-depends on."""
    if packager == "deb":
        value = run("dpkg-deb", "-f", str(package), "Depends")
        return {re.split(r"[\s(]", alternative.strip(), maxsplit=1)[0]
                for item in value.split(",") for alternative in item.split("|") if alternative.strip()}
    if packager == "rpm":
        return {line.split()[0] for line in run("rpm", "-qp", "--requires", str(package)).splitlines() if line.strip()}
    return {re.split(r"[<>=]", value, maxsplit=1)[0] for key, value in pkginfo(package) if key == "depend"}


def electron_library_problems(packager: str, package: Path, listing: dict[str, str]) -> list[str]:
    """The Electron executable's NEEDED libraries that the package does not depend on (BPP-M2p).

    The .apk is not checked: it declares no GUI library, because the glibc
    Electron cannot run on musl (specs/Packaging.md § System Dependencies).
    """
    if packager == "apk":
        return []
    executables = sorted(path for path in listing if ELECTRON_EXECUTABLE.match(path))
    if not executables:
        return [f"{package.name}: no Electron executable to read"]
    # The dispatcher (agent-harbor-gui) is a shell script; the ELF is .bin.
    executable = executables[-1]
    try:
        needed = elf_needed(member(packager, package, executable))
    except ValueError as error:
        return [f"{package.name}: {executable}: {error}"]
    bundled = {path.rsplit("/", 1)[1] for path in listing if ELECTRON_DIR.match(path)}
    depends = declared_depends(packager, package)
    problems = []
    for soname in needed:
        if SYSTEM_LIBRARIES.match(soname) or soname in bundled:
            continue
        if soname not in ELECTRON_LIBRARIES:
            problems.append(f"{package.name}: the Electron executable links {soname}, which ELECTRON_LIBRARIES does "
                            "not name: add it there and to packaging/nfpm/agent-harbor.yaml's dependencies")
            continue
        deb_name, arch_name = ELECTRON_LIBRARIES[soname]
        wanted = {"deb": (deb_name, f"{deb_name}t64"), "rpm": (f"{soname}()(64bit)",),
                  "archlinux": (arch_name,)}[packager]
        if not depends & set(wanted):
            problems.append(f"{package.name}: the Electron executable links {soname}, but the package does not "
                            f"depend on {' or '.join(wanted)}")
    return problems


def keyring_problems(packages: dict[str, Path], listings: dict[str, dict[str, str]], keys_dir: Path) -> list[str]:
    """Why the keyring packages do not carry exactly the keyring built from `keys_dir`."""
    try:
        binary = archive_keyring.binary_keyring(keys_dir)
    except archive_keyring.KeyringError as error:
        return [f"{KEYRING}: {error}"]
    expected = {"deb": binary, "rpm": archive_keyring.armor(binary).encode()}
    problems = []
    for packager, package in packages.items():
        if set(listings[packager]) != {KEYRING_FILES[packager]}:
            problems.append(f"{package.name}: installs {sorted(listings[packager])}, not only"
                            f" {KEYRING_FILES[packager]}")
        elif member(packager, package, KEYRING_FILES[packager]) != expected[packager]:
            problems.append(f"{package.name}: {KEYRING_FILES[packager]} is not the keyring of {keys_dir}")
    return problems


def pacman_keyring_problems(package: Path, listing: dict[str, str], keys_dir: Path) -> list[str]:
    """Why the Arch keyring package does not carry exactly the pacman keyring files of `keys_dir`."""
    try:
        expected = {PACMAN_KEYRING_DIR + name: content for name, content in archive_keyring.pacman_files(keys_dir).items()}
    except archive_keyring.KeyringError as error:
        return [f"{PACMAN_KEYRING}: {error}"]
    if set(listing) != set(expected):
        return [f"{package.name}: installs {sorted(listing)}, not {sorted(expected)}"]
    return [f"{package.name}: {path} is not the file built from {keys_dir}" for path, content in sorted(expected.items())
            if member("archlinux", package, path) != content]


def apk_keys_problems(package: Path, listing: dict[str, str], keys_dir: Path) -> list[str]:
    """Why the .apk keys package does not carry exactly the key files of `keys_dir`."""
    try:
        keys = apk_keys.load_keys(keys_dir)
    except apk_keys.ApkKeyError as error:
        return [f"{APK_KEYS}: {error}"]
    if not keys:
        return [f"{APK_KEYS}: {keys_dir} holds no key (packaging/keys/apk/README.md)"]
    expected = {APK_KEYS_DIR + name: content for name, content in keys}
    if set(listing) != set(expected):
        return [f"{package.name}: installs {sorted(listing)}, not {sorted(expected)}"]
    return [f"{package.name}: {path} is not the key file of {keys_dir}" for path, content in sorted(expected.items())
            if member("apk", package, path) != content]


def check(dist: Path, root: Path = ROOT, ah_channel: str | None = None,
          electron_libraries: bool = False, stripped_ah: bool = False, apk_keys_dir: Path | None = None) -> list[str]:
    """Every problem with the nFPM packages in `dist`; empty when they pass.

    `apk_keys_dir` is the Alpine keys agent-harbor-keys must carry (default
    <root>/packaging/keys/apk); the tests pass their stand-in key's directory.
    """
    languages = electron_languages(root)
    found, problems = find_packages(dist)
    owners: dict[tuple[str, str], list[str]] = {}
    for name, packages in found.items():
        if len(packages) != len(FORMATS[name]):
            continue
        listings = {packager: files(packager, package) for packager, package in packages.items()}
        config = (root / f"packaging/nfpm/{name}.yaml").read_text()
        problems += [f"{name}: {problem}" for problem in parity_problems(listings, packager_only_paths(config))]
        if name == KEYRING:
            problems += keyring_problems(packages, listings, root / "packaging/keys")
        elif name == PACMAN_KEYRING:
            problems += pacman_keyring_problems(packages["archlinux"], listings["archlinux"], root / "packaging/keys")
        elif name == APK_KEYS:
            problems += apk_keys_problems(packages["apk"], listings["apk"], apk_keys_dir or root / "packaging/keys/apk")
        for packager, listing in listings.items():
            for path in listing:
                owners.setdefault((packager, path), []).append(name)
            if name == "agent-harbor" and not any(ELECTRON_LAUNCHER.match(path) for path in listing):
                problems.append(f"{name} {packager}: no opt/agent-harbor/electron/agent-harbor-gui (the Electron app)")
            payloads = {match.group("name"): path for path in listing if (match := PAYLOAD.match(path))}
            # /usr/bin/agent-harbor-gui launches the Electron app the payload
            # carries rather than a bin/ payload (BPP-M2p).
            if any(ELECTRON_LAUNCHER.match(path) for path in listing):
                payloads.setdefault(GUI_LAUNCHER, "")
            for link in (path.removeprefix("usr/bin/") for path in listing if path.startswith("usr/bin/")):
                if link not in payloads:
                    problems.append(f"{name} {packager}: usr/bin/{link} has no payload")
            if name in CLI_PACKAGES:
                for required in ("ah", "oq"):
                    if f"usr/bin/{required}" not in listing or required not in payloads:
                        problems.append(f"{name} {packager}: no usr/bin/{required} with its payload")
            problems += upgrade_hook_problems(packager, packages[packager])
            if name == "agent-harbor":
                problems += locale_problems(packages[packager], listing, languages)
                problems += electron_mode_problems(packages[packager], listing)
                problems += electron_cli_link_problems(packages[packager], listing,
                                                       link_targets(packager, packages[packager]))
            if electron_libraries and name == "agent-harbor":
                problems += electron_library_problems(packager, packages[packager], listing)
            # The `ah` payload is read once, from the .deb: the formats carry
            # the same file (format parity above compares their listings).
            if (ah_channel or stripped_ah) and name in CLI_PACKAGES and packager == "deb" and "ah" in payloads:
                ah = member(packager, packages[packager], payloads["ah"])
                label = f"{packages[packager].name}: {payloads['ah']}"
                if ah_channel:
                    problems += ah_channel_problems(ah, label, ah_channel)
                if stripped_ah:
                    problems += stripped_problems(ah, label)
    # No path has two owners: each format's package manager would refuse the
    # second package, or hand the file to whichever was installed last.
    for (packager, path), names in sorted(owners.items()):
        if packager == "deb" and len(names) > 1:
            problems.append(f"{path} is in {' and '.join(sorted(names))}")
    return problems


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("dist", type=Path, help="the directory holding the package files")
    parser.add_argument("--root", type=Path, default=ROOT, help="the repository (for packaging/nfpm)")
    parser.add_argument("--ah-channel", choices=("dev", "release"),
                        help="require the `ah` payload to report this build channel")
    parser.add_argument("--electron-libraries", action="store_true",
                        help="read the Electron executable's NEEDED libraries and require a dependency for each"
                             " (the release's packages; the tests' stand-ins are not ELF files)")
    parser.add_argument("--stripped-ah", action="store_true",
                        help="require the `ah` payload to be a stripped ELF file (the release's packages; the"
                             " tests' stand-ins are scripts)")
    parser.add_argument("--apk-keys-dir", type=Path,
                        help="the Alpine keys agent-harbor-keys must carry (default: <root>/packaging/keys/apk)")
    arguments = parser.parse_args(argv)
    problems = check(arguments.dist, arguments.root, arguments.ah_channel, arguments.electron_libraries,
                     arguments.stripped_ah, arguments.apk_keys_dir)
    for problem in problems:
        print(f"nFPM package check: {problem}", file=sys.stderr)
    if problems:
        return 1
    print(f"nFPM packages in {arguments.dist}: each in its formats, identical files, the keyrings of packaging/keys, no shared path, the Electron app"
          " with its CLI linked to the payload, oq on PATH, upgrade hooks"
          + (f", ah channel {arguments.ah_channel}" if arguments.ah_channel else "")
          + (", the Electron libraries declared" if arguments.electron_libraries else "")
          + (", ah stripped" if arguments.stripped_ah else ""))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
