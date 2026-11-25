#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Refuse a package repository input that is not one package per name (PKG-AREQ10).

specs/Packaging.md PKG-AREQ10 (BPP-M2p; approved by Zahary Karadjov,
2026-11-21): every repository channel carries at most one package file per
format, package name, version and architecture, and only the packages the
nFPM configs (packaging/nfpm/*.yaml) declare. For each .deb, .rpm, .apk and
Arch package in a directory this reads the header the package manager reads
(dpkg-deb -f, rpm -qp --queryformat, the apk and Arch `.PKGINFO`) and
refuses:

- a header name no packaging/nfpm/*.yaml declares, such as the retired
  CLI-only agent-harbor-cli;
- a file whose name does not start with its header name and a version
  (`<name>_<digit>` for .deb and .apk, `<name>-<digit>` for .rpm and Arch):
  electron-builder named its `agent-harbor` packages agent-harbor-gui_*;
- two files of one format with the same header name, upstream version and
  architecture: v0.6.17's YUM input held two `agent-harbor` 0.6.17 x86_64
  packages, and dnf served whichever it chose
  (issues/2026-11-19-the-yum-repository-serves-two-different-agent-harbor-0-6-17-1-x86-64-packages-and-electron-builders-installs-no-usr-bin-ah.org);
- a package whose header cannot be read.

release.yml's build-and-upload-repos runs it after
scripts/check-repo-package-versions.sh and before the first repository is
built, on the build input and on a republish's input alike.

Usable as a library: read_header() and declared_names() are what
tests/release_repo_package_names_test.py checks.

Usage: check-repo-package-names.py [--config-dir <dir>] <package-dir>
Exit status: 0 the input is one package per name; 1 it is not (each problem is
named on stderr), or the directory holds no package; 2 usage error.
"""

from __future__ import annotations

import argparse
import re
import subprocess
import sys
from collections import defaultdict
from dataclasses import dataclass
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
# The package formats, by file suffix, with the separator nFPM writes between
# the name and the version in the file name.
FORMATS = ((".deb", "deb", "_"), (".rpm", "rpm", "-"), (".pkg.tar.zst", "archlinux", "-"), (".apk", "apk", "_"))
CONFIG_NAME = re.compile(r"^name:\s*['\"]?([^'\"\s]+)", re.M)


@dataclass(frozen=True)
class Header:
    format: str
    name: str
    # The upstream version: no epoch and no package release, so nFPM's
    # 0.6.17-1 and electron-builder's 0.6.17 compare equal, as they did in
    # the v0.6.17 YUM repository.
    version: str
    arch: str


class UnreadablePackage(Exception):
    pass


def package_format(path: Path) -> tuple[str, str] | None:
    """The format and file-name separator of a package file, or None."""
    for suffix, packager, separator in FORMATS:
        if path.name.endswith(suffix):
            return packager, separator
    return None


def _output(*command: str) -> str:
    try:
        return subprocess.run(command, capture_output=True, text=True, check=True).stdout
    except (OSError, subprocess.CalledProcessError) as error:
        raise UnreadablePackage(str(error)) from error


def _pkginfo(path: Path) -> dict[str, str]:
    info = {}
    for line in _output("bsdtar", "-xOf", str(path), ".PKGINFO").splitlines():
        key, separator, value = line.partition(" = ")
        if separator and key.strip() not in info:
            info[key.strip()] = value.strip()
    return info


def read_header(path: Path) -> Header:
    """The name, upstream version and architecture the package's header declares."""
    found = package_format(path)
    if found is None:
        raise UnreadablePackage(f"{path.name} is not a package file")
    packager = found[0]
    if packager == "deb":
        fields = dict(line.split(": ", 1) for line in
                      _output("dpkg-deb", "-f", str(path), "Package", "Version", "Architecture").splitlines()
                      if ": " in line)
        name, version, arch = fields.get("Package"), fields.get("Version"), fields.get("Architecture")
        # Debian: [epoch:]upstream[-revision] (deb-version(5)).
        version = re.sub(r"^\d+:", "", version or "").rsplit("-", 1)[0]
    elif packager == "rpm":
        # %{VERSION} is the upstream version alone; the release is %{RELEASE}.
        name, version, arch = (_output("rpm", "-qp", "--nosignature", "--qf", "%{NAME}\t%{VERSION}\t%{ARCH}",
                                       str(path)).split("\t") + [None, None, None])[:3]
    else:
        info = _pkginfo(path)
        name, version, arch = info.get("pkgname"), info.get("pkgver"), info.get("arch")
        # Arch: [epoch:]pkgver-pkgrel; apk: pkgver-r<release>.
        version = re.sub(r"-r?\d+$", "", re.sub(r"^\d+:", "", version or ""))
    if not name or not version or not arch:
        raise UnreadablePackage(f"no name, version or architecture in the {packager} header")
    return Header(packager, name, version, arch)


def declared_names(config_dir: Path) -> set[str]:
    """The `name:` of every nFPM config in config_dir."""
    names = set()
    for config in sorted(config_dir.glob("*.yaml")):
        match = CONFIG_NAME.search(config.read_text(encoding="utf-8"))
        if match:
            names.add(match.group(1))
    return names


def check(directory: Path, config_dir: Path) -> tuple[list[str], list[str]]:
    """(problems, notes) for the package files in directory."""
    declared = declared_names(config_dir)
    problems, notes = [], []
    if not declared:
        return [f"{config_dir} declares no nFPM package"], notes
    seen: dict[Header, list[str]] = defaultdict(list)
    count = 0
    for path in sorted(directory.iterdir()):
        found = package_format(path)
        if found is None or not path.is_file():
            notes.append(f"note: {path.name}: not a repository package, ignored")
            continue
        count += 1
        try:
            header = read_header(path)
        except UnreadablePackage as error:
            problems.append(f"error: {path.name}: cannot read the package header ({error})")
            continue
        if header.name not in declared:
            problems.append(f"error: {path.name}: {header.name} is not a package any packaging/nfpm/*.yaml "
                            f"declares ({', '.join(sorted(declared))}); it must not be published")
        if not re.match(rf"^{re.escape(header.name)}{re.escape(found[1])}\d", path.name):
            problems.append(f"error: {path.name}: header name {header.name}, but the file is not named "
                            f"{header.name}{found[1]}<version>; a repository indexes the header, so this file "
                            f"would be served as {header.name}")
        seen[header].append(path.name)
    for header, names in seen.items():
        if len(names) > 1:
            problems.append(f"error: {len(names)} {header.format} files are {header.name} {header.version} "
                            f"{header.arch}: {', '.join(names)}; a repository may carry only one")
    if count == 0:
        problems.append(f"error: {directory} holds no packages")
    return problems, notes


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--config-dir", type=Path, default=ROOT / "packaging/nfpm",
                        help="the nFPM configs whose names are allowed (default: packaging/nfpm)")
    parser.add_argument("directory", type=Path)
    try:
        args = parser.parse_args(argv)
    except SystemExit as exit_:
        return 2 if exit_.code else 0
    if not args.directory.is_dir():
        print(f"error: '{args.directory}' is not a directory", file=sys.stderr)
        return 2
    if not args.config_dir.is_dir():
        print(f"error: '{args.config_dir}' is not a directory", file=sys.stderr)
        return 2
    problems, notes = check(args.directory, args.config_dir)
    for line in notes + problems:
        print(line, file=sys.stderr)
    if problems:
        return 1
    print(f"{args.directory}: one package file per format, name, version and architecture")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
