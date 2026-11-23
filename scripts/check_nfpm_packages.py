#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Check the nFPM packages a release built, before they are published (IS-M9).

The three nFPM configs (packaging/nfpm/*.yaml) each build a .deb, an .rpm, an
Arch package and an .apk. For the package files in a directory (the release's
dist/), this refuses:

- a package missing in one of the four formats, or present twice;
- a package file of any other name, such as the retired CLI-only
  agent-harbor-cli (BPP-M2p, specs/Packaging.md PKG-AREQ10);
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
  build channel (specs/Local-State-Channels.md § Build channels).

Packages are read the way each package manager reads them: dpkg-deb for the
.deb, rpm and rpm2cpio for the .rpm, bsdtar for the Arch package and the
.apk. Usable as a library: tests/lib/nfpm_packages.py reads packages with the
functions below.

Usage: check_nfpm_packages.py [--root <repo>] [--ah-channel release|dev] <dist>
"""

from __future__ import annotations

import argparse
import re
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
NAMES = ("agent-harbor", "agent-harbor-fs", "agent-harbor-ai-tools")
PACKAGERS = ("apk", "archlinux", "deb", "rpm")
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
        for packager in PACKAGERS:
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
                FILE_NAME[packager](name).match(path.name) for name in NAMES for packager in PACKAGERS):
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


def channel_problems(packager: str, package: Path, payload: str, channel: str) -> list[str]:
    """Whether the package's `ah` payload reports `channel <channel>` in `--version`."""
    return ah_channel_problems(member(packager, package, payload), f"{package.name}: {payload}", channel)


def check(dist: Path, root: Path = ROOT, ah_channel: str | None = None) -> list[str]:
    """Every problem with the nFPM packages in `dist`; empty when they pass."""
    found, problems = find_packages(dist)
    owners: dict[tuple[str, str], list[str]] = {}
    for name, packages in found.items():
        if len(packages) != len(PACKAGERS):
            continue
        listings = {packager: files(packager, package) for packager, package in packages.items()}
        config = (root / f"packaging/nfpm/{name}.yaml").read_text()
        problems += [f"{name}: {problem}" for problem in parity_problems(listings, packager_only_paths(config))]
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
            if ah_channel and name in CLI_PACKAGES and packager == "deb" and "ah" in payloads:
                problems += channel_problems(packager, packages[packager], payloads["ah"], ah_channel)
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
    arguments = parser.parse_args(argv)
    problems = check(arguments.dist, arguments.root, arguments.ah_channel)
    for problem in problems:
        print(f"nFPM package check: {problem}", file=sys.stderr)
    if problems:
        return 1
    print(f"nFPM packages in {arguments.dist}: four formats each, identical files, no shared path, the Electron app,"
          " oq on PATH, upgrade hooks"
          + (f", ah channel {arguments.ah_channel}" if arguments.ah_channel else ""))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
