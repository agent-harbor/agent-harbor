#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Fail when the Windows update metadata does not describe the installer bytes on disk.

Whatever update metadata sits beside the installers must hash the bytes that
are shipped, which are the signed ones. Three formats are understood, each
checked only when present:

- ``SHA256SUMS`` (``sha256sum`` format, ``<hex>  <file name>``), what
  channel 3 publishes for the Windows install script and what the MSI
  updater reads (Part 6 of bpp-answers-2026-11-25.md: MSI only, MSI1 (b),
  Zahary Karadjov, 2026-11-25); every name it lists must be beside it with
  that SHA-256;

and the two update files electron-builder writes beside an NSIS installer
(no longer built since MSI1 (b), but recognised should a target write them)
while it builds, both from the installer's bytes at that moment:

- ``latest.yml`` (electron-updater's metadata): ``files[].sha512`` (base64 of
  SHA-512) and ``files[].size`` of each installer, and a top-level ``path``
  and ``sha512`` repeating the first entry;
- ``<installer>.blockmap``: gzip'd JSON ``{"version": "2", "files": [{"name":
  "file", "offset": 0, "checksums": [...], "sizes": [...]}]}``, the
  installer cut into content-defined chunks, each with the base64 of its
  BLAKE2b digest of 18 bytes (app-builder-lib 26.18.1,
  ``out/targets/blockmap/blockmap.js`` ``buildBlockMap``). electron-updater
  downloads only the chunks whose checksums changed.

Signing inside electron-builder (``win.signtoolOptions.sign``) signs the
installer before both files are written, so they hash the signed bytes.
Anything that changes an installer afterwards (the post-build signing pass
the release used to run) makes electron-updater refuse the download
("sha512 checksum mismatch"). This check fails the job when that happens:

- each ``latest*.yml`` names files that exist, with that size and SHA-512,
  and its top-level ``path``/``sha512`` agree with its first file entry;
- each ``*.blockmap`` belongs to an installer beside it, its chunk sizes add
  up to the installer's size and every chunk's checksum is that of the
  installer's bytes at that offset. Where the chunker cut does not matter.

A directory with none of these files has nothing to check: today's
electron-builder output for the MSI carries no metadata, and the publish job
computes SHA256SUMS from the signed files it uploads.

specs/Packaging.md § "Code Signing"; decision MSI4 (a) of
bpp-msi-only-question.md (Zahary Karadjov, 2026-11-25). Tests:
tests/check_windows_update_metadata_test.py.

    python3 scripts/check-windows-update-metadata.py [--release-dir DIR | --electron-app DIR]

Exit status: 0 when everything matches (or there is nothing to check), 1 on
a mismatch, 2 when the directory cannot be read.
"""

from __future__ import annotations

import argparse
import base64
import gzip
import hashlib
import json
from pathlib import Path
import sys


ROOT = Path(__file__).resolve().parents[1]
BLOCKMAP_SUFFIX = ".blockmap"
#: BLAKE2b digest size electron-builder's blockmap uses (dkLen: 18).
BLOCKMAP_DIGEST_SIZE = 18
READ_CHUNK = 1 << 20


class MetadataError(Exception):
    """latest.yml or a blockmap cannot be read as electron-builder writes it."""


def sha512_b64(path: Path) -> str:
    """Base64 SHA-512 of a file, as latest.yml carries it."""
    digest = hashlib.sha512()
    with path.open("rb") as f:
        while block := f.read(READ_CHUNK):
            digest.update(block)
    return base64.b64encode(digest.digest()).decode()


def _scalar(text: str) -> str:
    text = text.strip()
    if len(text) >= 2 and text[0] == text[-1] and text[0] in "'\"":
        return text[1:-1]
    if text[:1] in ("[", "{", "&", "*", "!", "|", ">"):
        raise MetadataError(f"unsupported YAML value {text!r}")
    return text


def parse_latest_yml(text: str) -> dict:
    """Parse latest.yml as electron-builder serialises it.

    Only that shape is accepted: top-level ``key: scalar`` lines and one
    ``files:`` list of ``key: scalar`` mappings. Python's standard library
    has no YAML parser and the Windows release job's Python may have no
    PyYAML, so this reads the one shape electron-builder writes and refuses
    anything else instead of guessing.
    """
    doc: dict = {}
    files: list[dict] | None = None
    for number, raw in enumerate(text.splitlines(), 1):
        line = raw.rstrip()
        if not line.strip() or line.lstrip().startswith("#"):
            continue
        where = f"line {number}"
        if not line.startswith(" "):
            key, sep, value = line.partition(":")
            if not sep or not key or " " in key:
                raise MetadataError(f"{where}: expected 'key: value', got {line!r}")
            if key == "files":
                if value.strip():
                    raise MetadataError(f"{where}: 'files' must be a list")
                files = []
                doc["files"] = files
            else:
                doc[key] = _scalar(value)
                files = None
            continue
        stripped = line.strip()
        if files is None:
            raise MetadataError(f"{where}: indented line outside 'files': {line!r}")
        if stripped.startswith("- "):
            files.append({})
            stripped = stripped[2:]
        elif not files:
            raise MetadataError(f"{where}: 'files' entry does not start with '- '")
        key, sep, value = stripped.partition(":")
        if not sep or not key or " " in key:
            raise MetadataError(f"{where}: expected 'key: value', got {line!r}")
        files[-1][key] = _scalar(value)
    return doc


def _find_installer(directory: Path, url: str) -> Path | None:
    """The file latest.yml's ``url`` names: as written, or with its spaces.

    electron-builder writes the "safe" artifact name (spaces replaced by
    dashes) into latest.yml, while the file on disk keeps the product name's
    spaces ("Agent Harbor Setup 0.7.0.exe" vs "Agent-Harbor-Setup-0.7.0.exe").
    """
    name = url.rsplit("/", 1)[-1]
    exact = directory / name
    if exact.is_file():
        return exact
    matches = [p for p in directory.iterdir() if p.is_file() and p.name.replace(" ", "-") == name]
    return matches[0] if len(matches) == 1 else None


def check_latest_yml(path: Path) -> list[str]:
    """Problems with one latest.yml, each naming the file and the field."""
    label = path.name
    try:
        doc = parse_latest_yml(path.read_text(encoding="utf-8"))
    except (MetadataError, UnicodeDecodeError) as e:
        return [f"{label}: cannot be read as electron-builder's latest.yml: {e}"]
    entries = doc.get("files")
    if not entries:
        return [f"{label}: has no 'files' entry"]
    problems = []
    for entry in entries:
        url = entry.get("url")
        if not url:
            problems.append(f"{label}: a 'files' entry has no url")
            continue
        installer = _find_installer(path.parent, url)
        if installer is None:
            problems.append(f"{label}: {url}: not found in {path.parent}")
            continue
        try:
            expected_size = int(entry.get("size", ""))
        except ValueError:
            problems.append(f"{label}: {url}: no numeric size")
            expected_size = None
        actual_size = installer.stat().st_size
        if expected_size is not None and expected_size != actual_size:
            problems.append(f"{label}: {url}: size {expected_size} in latest.yml, {actual_size} on disk")
        if entry.get("sha512") != sha512_b64(installer):
            problems.append(f"{label}: {url}: sha512 in latest.yml does not match {installer.name} on disk")
    first = entries[0]
    if doc.get("path") is not None and doc["path"] != first.get("url"):
        problems.append(f"{label}: top-level path {doc['path']} is not the first file entry {first.get('url')}")
    if doc.get("sha512") is not None and doc["sha512"] != first.get("sha512"):
        problems.append(f"{label}: top-level sha512 is not the first file entry's")
    return problems


def check_sha256sums(path: Path) -> list[str]:
    """Problems with one sha256sum-format list against the files beside it."""
    label = path.name
    problems: list[str] = []
    lines = [l for l in path.read_text(encoding="utf-8").splitlines() if l.strip()]
    if not lines:
        return [f"{label}: lists no file"]
    for number, line in enumerate(lines, 1):
        digest, sep, name = line.partition(" ")
        name = name.lstrip(" *")
        if not sep or len(digest) != 64 or any(c not in "0123456789abcdefABCDEF" for c in digest) or not name:
            problems.append(f"{label}: line {number} is not '<sha256>  <file>': {line!r}")
            continue
        target = path.parent / name
        if "/" in name or "\\" in name or not target.is_file():
            problems.append(f"{label}: {name}: not found in {path.parent}")
            continue
        actual = hashlib.sha256()
        with target.open("rb") as f:
            while block := f.read(READ_CHUNK):
                actual.update(block)
        if actual.hexdigest() != digest.lower():
            problems.append(f"{label}: {name}: sha256 in {label} does not match the file on disk")
    return problems


def read_blockmap(path: Path) -> tuple[list[str], list[int]]:
    """The checksums and sizes of a version-2 blockmap with one file."""
    try:
        doc = json.loads(gzip.decompress(path.read_bytes()))
    except (OSError, EOFError, ValueError) as e:
        raise MetadataError(f"not gzip'd JSON ({e})") from e
    if not isinstance(doc, dict) or doc.get("version") != "2":
        raise MetadataError(f"version {doc.get('version') if isinstance(doc, dict) else None!r}, expected '2'")
    files = doc.get("files")
    if not isinstance(files, list) or len(files) != 1:
        raise MetadataError("expected exactly one 'files' entry")
    entry = files[0]
    checksums, sizes = entry.get("checksums"), entry.get("sizes")
    if entry.get("offset") != 0 or not isinstance(checksums, list) or not isinstance(sizes, list):
        raise MetadataError("the file entry needs offset 0, checksums and sizes")
    if len(checksums) != len(sizes) or not all(isinstance(n, int) and n > 0 for n in sizes):
        raise MetadataError("checksums and sizes differ in length, or a size is not a positive integer")
    return checksums, sizes


def check_blockmap(path: Path) -> list[str]:
    """Problems with one blockmap against the installer it is named after."""
    label = path.name
    installer = path.with_name(path.name[: -len(BLOCKMAP_SUFFIX)])
    if not installer.is_file():
        return [f"{label}: its installer {installer.name} is not beside it"]
    try:
        checksums, sizes = read_blockmap(path)
    except MetadataError as e:
        return [f"{label}: cannot be read as electron-builder's blockmap: {e}"]
    actual_size = installer.stat().st_size
    covered = sum(sizes)
    if covered != actual_size:
        return [f"{label}: blockmap covers {covered} bytes, {installer.name} has {actual_size}"]
    offset = 0
    with installer.open("rb") as f:
        for index, (checksum, length) in enumerate(zip(checksums, sizes)):
            digest = hashlib.blake2b(f.read(length), digest_size=BLOCKMAP_DIGEST_SIZE).digest()
            if base64.b64encode(digest).decode() != checksum:
                return [
                    f"{label}: blockmap chunk {index} (offset {offset}, {length} bytes) "
                    f"does not match {installer.name} on disk"
                ]
            offset += length
    return []


def check_release_dir(directory: Path) -> tuple[list[str], list[str]]:
    """Check every update file in an electron-builder output directory.

    Returns (problems, checked): the mismatches found, and the names of the
    update files that were checked. Only the top level is read; the unpacked
    apps below it carry no update metadata.
    """
    problems: list[str] = []
    checked: list[str] = []
    for path in sorted(directory.iterdir()):
        if not path.is_file():
            continue
        if path.name.startswith("latest") and path.suffix == ".yml":
            checked.append(path.name)
            problems += check_latest_yml(path)
        elif path.name == "SHA256SUMS":
            checked.append(path.name)
            problems += check_sha256sums(path)
        elif path.name.endswith(BLOCKMAP_SUFFIX):
            checked.append(path.name)
            problems += check_blockmap(path)
    return problems, checked


def default_release_dir(electron_app: Path) -> Path:
    """electron-builder's output for the app's version (directories.output)."""
    version = json.loads((electron_app / "package.json").read_text(encoding="utf-8"))["version"]
    return electron_app / "release" / version


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n", 1)[0])
    where = parser.add_mutually_exclusive_group()
    where.add_argument("--release-dir", type=Path, help="electron-builder's output directory")
    where.add_argument(
        "--electron-app",
        type=Path,
        default=ROOT / "electron-app",
        help="the app whose release/<package.json version>/ to check (default: %(default)s)",
    )
    args = parser.parse_args(argv)
    try:
        directory = args.release_dir or default_release_dir(args.electron_app)
        problems, checked = check_release_dir(directory)
    except (OSError, ValueError, KeyError) as e:
        print(f"check-windows-update-metadata: cannot read the release directory: {e}", file=sys.stderr)
        return 2
    if not checked:
        print(f"check-windows-update-metadata: no update metadata (SHA256SUMS, latest*.yml, *.blockmap) in {directory}; nothing to check")
        return 0
    if problems:
        for problem in problems:
            print(f"::error::{problem}")
        print(
            f"check-windows-update-metadata: the update metadata in {directory} does not describe the "
            "installers on disk; was an installer changed (signed?) after electron-builder hashed it?",
            file=sys.stderr,
        )
        return 1
    print(f"check-windows-update-metadata: {', '.join(checked)} match the installers in {directory}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
