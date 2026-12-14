#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Refuse a release artifact that names a machine of Agent Harbor's fleet.

Every artifact the release publishes (the Linux tarballs and nFPM packages,
the AppImage, the macOS DMG and tarballs, the Windows installers, the
CodeTracer test kit, the install script) carries compiled strings, embedded
config and bundled web UI code. A fleet host name in any of them would be
published
(issues/2026-12-13-the-dev-channel-ah-embeds-internal-fleet-host-names-and-milestone-measurement-notes.org).
This check scans each artifact's raw bytes for the names in
scripts/release-fleet-names.txt, then opens every container inside it
(tar, zip, deb/ar, rpm, cpio, 7z, DMG, MSI, NSIS installers, squashfs and
AppImage, and gzip/xz/bzip2/zstd streams) and scans what is inside, to any
depth. It exits 1, listing each match with its location and surrounding
text, when it finds any.

It fails closed:
- a container it recognises but cannot open is an error, not a pass;
- a file the scan cannot read, one whose bytes look compressed or
  encrypted (over UNREADABLE_BITS bits of entropy per byte) and that is not
  a container it opens or an image or font, which carry no program strings,
  fails the check unless that same file contains a positive control
  (`agent-harbor`, in any case, unless `--control` says otherwise): proof
  that the scan reads Agent Harbor's own strings in it. The control is
  checked per file, at every depth: package metadata naming Agent Harbor
  does not vouch for a compressed binary beside it. The few such files that
  are not built from Agent Harbor's sources (Chromium's resource bundles)
  are listed by name in scripts/release-fleet-names-unreadable-allowed.txt.
  Text, and binaries
  whose strings lie in the clear (a third-party helper such as
  electron-builder's elevate.exe), are read as they are.

Each file named is one artifact, and so is each entry directly under each
directory named (a subdirectory there, such as electron-builder's unpacked
app, is one artifact with everything under it).

Limits, by construction: a name assembled at build time from pieces, or
spelled with separators other than those the list allows, is not found.

Usage:
  scripts/check-release-fleet-names.py [--control TEXT] [--names FILE] PATH...

Opening DMG, MSI, NSIS, squashfs and AppImage containers needs `7zz` (or
`7z`); rpm and cpio need `bsdtar`; zstd streams need `zstd` (or `bsdtar`).
release.yml provides them with `nix shell nixpkgs#_7zz nixpkgs#libarchive
nixpkgs#zstd`.

Exit status: 0 clean, 1 a fleet name was found, a control is missing or a
container could not be opened, 2 bad usage or an unreadable path.
"""

from __future__ import annotations

import argparse
import bz2
import gzip
import lzma
import math
import os
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
import zipfile
from collections import Counter
from dataclasses import dataclass, field
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
DEFAULT_NAMES = ROOT / "scripts" / "release-fleet-names.txt"
DEFAULT_ALLOWED = ROOT / "scripts" / "release-fleet-names-unreadable-allowed.txt"
DEFAULT_CONTROL = "agent-harbor"
#: Bytes of surrounding text printed with each match.
CONTEXT = 60
#: Matches printed per artifact; the count is always printed in full.
SHOWN_PER_ARTIFACT = 10
#: How deep containers are opened inside one another.
MAX_DEPTH = 8
#: How much of a file is looked at to recognise its format.
SNIFF = 1 << 16
#: Bits of entropy per byte above which a binary's strings cannot be read in
#: the clear. Compressed and encrypted data measure 7.9 and more; executables
#: with their strings in the clear measure 5 to 7 (electron-builder's
#: elevate.exe: 6.4).
UNREADABLE_BITS = 7.5


@dataclass
class Match:
    location: str
    offset: int
    name: str
    context: str


@dataclass
class Result:
    matches: list[Match] = field(default_factory=list)
    errors: list[str] = field(default_factory=list)
    control: int = 0
    #: Files that look compressed or encrypted and hold no control string.
    unreadable: list[str] = field(default_factory=list)
    #: Such files the allowed list names.
    allowed: list[str] = field(default_factory=list)
    files: int = 0
    containers: int = 0


def load_allowed(path: Path) -> re.Pattern[str] | None:
    """The allowed unreadable base names as one pattern, or None if the list is empty."""
    patterns = []
    for line in path.read_text(encoding="utf-8").splitlines():
        line = line.strip()
        if line and not line.startswith("#"):
            re.compile(line)
            patterns.append(f"(?:{line})")
    return re.compile("|".join(patterns)) if patterns else None


def widen_separators(entry: str) -> str:
    """``entry`` with each ``-`` outside a character class also matching ``_``, a space or nothing.

    A separator the list writes as a character class (``eli[-_ ]pc``) is left
    as written: it is required where the joined spelling is ordinary text.
    """
    out, in_class, escaped = [], False, False
    for char in entry:
        if escaped:
            out.append(char)
            escaped = False
        elif char == "\\":
            out.append(char)
            escaped = True
        elif char == "[":
            in_class = True
            out.append(char)
        elif char == "]":
            in_class = False
            out.append(char)
        elif char == "-" and not in_class:
            out.append("[-_ ]?")
        else:
            out.append(char)
    return "".join(out)


def load_names(path: Path) -> re.Pattern[bytes]:
    """Compile the fleet-name list into one case-insensitive byte pattern.

    A name matches only where it is not part of a longer word (no letter or
    digit on either side, so `[0-9]+` cannot match a prefix of a longer
    number), and its
    separators are widened (see scripts/release-fleet-names.txt).
    """
    patterns = []
    for line in path.read_text(encoding="utf-8").splitlines():
        line = line.strip()
        if line and not line.startswith("#"):
            re.compile(line)  # report a bad entry by its own text
            patterns.append(f"(?:{widen_separators(line)})")
    if not patterns:
        raise ValueError(f"{path} lists no names")
    return re.compile(f"(?<![A-Za-z0-9])(?:{'|'.join(patterns)})(?![A-Za-z0-9])".encode(), re.IGNORECASE)


def artifacts_under(paths: list[Path]) -> list[Path]:
    """The files named, and the entries directly under the directories named, in a stable order."""
    found: list[Path] = []
    for path in paths:
        if path.is_dir():
            found.extend(sorted(p for p in path.iterdir() if not p.is_symlink()))
        elif path.is_file():
            found.append(path)
        else:
            raise FileNotFoundError(f"{path}: no such file or directory")
    return found


def files_in(path: Path) -> list[Path]:
    """The regular files of one artifact: itself, or everything under it."""
    if path.is_dir():
        return sorted(p for p in path.rglob("*") if p.is_file() and not p.is_symlink())
    return [path]


#: Leaf formats that need no control: images and fonts carry no program strings.
MEDIA_MAGIC = (b"\x89PNG", b"\xff\xd8\xff", b"GIF8", b"RIFF", b"\x00\x00\x01\x00", b"icns", b"wOFF", b"wOF2",
               b"\x00\x01\x00\x00", b"OTTO", b"%PDF")


def entropy(data: bytes) -> float:
    """Shannon entropy in bits per byte."""
    if not data:
        return 0.0
    counts = Counter(data)
    total = len(data)
    return -sum(n / total * math.log2(n / total) for n in counts.values())


def printable(data: bytes) -> str:
    return "".join(chr(b) if 32 <= b < 127 else "." for b in data)


def tool(*names: str) -> str | None:
    for name in names:
        found = shutil.which(name)
        if found:
            return found
    return None


# --- container recognition --------------------------------------------------

def kind_of(path: Path, head: bytes, size: int) -> str | None:
    """The container format of ``path``, or None for a leaf."""
    if head.startswith(b"\x1f\x8b"):
        return "gzip"
    if head.startswith(b"\xfd7zXZ\x00"):
        return "xz"
    if head.startswith(b"BZh") and len(head) > 3 and head[3:4].isdigit():
        return "bzip2"
    if head.startswith(b"\x28\xb5\x2f\xfd"):
        return "zstd"
    if len(head) > 262 and head[257:262] == b"ustar":
        return "tar"
    if head.startswith(b"PK\x03\x04") or head.startswith(b"PK\x05\x06"):
        return "zip"
    if head.startswith(b"!<arch>\n"):
        return "ar"
    if head.startswith(b"\xed\xab\xee\xdb"):
        return "rpm"
    if head[:6] in (b"070701", b"070702", b"070707"):
        return "cpio"
    if head.startswith(b"7z\xbc\xaf\x27\x1c"):
        return "7z"
    if head.startswith(b"hsqs"):
        return "squashfs"
    if head.startswith(b"\xd0\xcf\x11\xe0\xa1\xb1\x1a\xe1"):
        return "msi"
    if head.startswith(b"\x7fELF") and head[8:11] == b"AI\x02":
        return "appimage"
    if head.startswith(b"MSCF"):
        return "cab"
    if head.startswith(b"MZ") and (b"Nullsoft" in head or (path.suffix.lower() == ".exe" and _nsis(path))):
        return "nsis"
    if path.suffix.lower() == ".dmg" or _dmg_trailer(path, size):
        return "dmg"
    return None


def _nsis(path: Path) -> bool:
    with path.open("rb") as handle:
        return b"NullsoftInst" in handle.read(1 << 22)


def _dmg_trailer(path: Path, size: int) -> bool:
    if size < 512:
        return False
    with path.open("rb") as handle:
        handle.seek(size - 512)
        return handle.read(4) == b"koly"


# --- container opening ------------------------------------------------------

def _run(argv: list[str]) -> None:
    done = subprocess.run(argv, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, timeout=3600)
    if done.returncode != 0:
        raise RuntimeError(f"{Path(argv[0]).name} exited {done.returncode}: {done.stderr.decode(errors='replace')[-300:]}")


def _decompress(opener, src: Path, dest: Path) -> None:
    with opener(src, "rb") as stream, (dest / src.stem).open("wb") as out:
        shutil.copyfileobj(stream, out, 1 << 20)


def open_container(kind: str, src: Path, dest: Path) -> None:
    """Unpack ``src`` (of format ``kind``) into the empty directory ``dest``."""
    if kind == "gzip":
        _decompress(gzip.open, src, dest)
    elif kind == "xz":
        _decompress(lzma.open, src, dest)
    elif kind == "bzip2":
        _decompress(bz2.open, src, dest)
    elif kind == "zstd":
        zstd = tool("zstd")
        if zstd:
            _run([zstd, "-q", "-d", "-f", str(src), "-o", str(dest / (src.stem or "payload"))])
        else:
            _with_bsdtar(src, dest)
    elif kind == "tar":
        with tarfile.open(src) as archive:
            archive.extractall(dest, filter="data")
    elif kind == "zip":
        with zipfile.ZipFile(src) as archive:
            for info in archive.infolist():
                if info.is_dir():
                    continue
                target = dest / f"{len(os.listdir(dest)):06d}-{Path(info.filename).name}"
                with archive.open(info) as stream, target.open("wb") as out:
                    shutil.copyfileobj(stream, out, 1 << 20)
    elif kind == "ar":
        _ar(src, dest)
    elif kind in ("rpm", "cpio"):
        _with_bsdtar(src, dest)
    elif kind == "appimage":
        _appimage(src, dest)
    elif kind in ("7z", "squashfs", "msi", "cab", "nsis", "dmg"):
        _run([_seven(kind), "x", "-y", "-bd", f"-o{dest}", str(src)])
    else:  # pragma: no cover - kind_of returns only the kinds above
        raise RuntimeError(f"no opener for {kind}")


def _seven(kind: str) -> str:
    seven = tool("7zz", "7z")
    if not seven:
        raise RuntimeError(f"opening a {kind} needs 7zz or 7z on PATH")
    return seven


def _appimage(src: Path, dest: Path) -> None:
    """Unpack a type 2 AppImage: an ELF runtime followed by a squashfs image.

    The image starts where the runtime's ELF file ends (its section headers
    are its last bytes), as the AppImage specification lays out:
    https://github.com/AppImage/AppImageSpec/blob/master/draft.md#type-2-image-format
    """
    with src.open("rb") as handle:
        header = handle.read(64)
        if header[4] != 2:
            raise RuntimeError("a 32-bit AppImage runtime")
        order = "little" if header[5] == 1 else "big"
        shoff = int.from_bytes(header[0x28:0x30], order)
        shentsize = int.from_bytes(header[0x3A:0x3C], order)
        shnum = int.from_bytes(header[0x3C:0x3E], order)
        offset = shoff + shentsize * shnum
        handle.seek(offset)
        if handle.read(4) != b"hsqs":
            raise RuntimeError(f"no squashfs image at offset {offset}")
        handle.seek(offset)
        image = dest.parent / f"{dest.name}.squashfs"
        with image.open("wb") as out:
            shutil.copyfileobj(handle, out, 1 << 20)
    try:
        _run([_seven("appimage"), "x", "-y", "-bd", f"-o{dest}", str(image)])
    finally:
        image.unlink(missing_ok=True)


def _with_bsdtar(src: Path, dest: Path) -> None:
    bsdtar = tool("bsdtar")
    if not bsdtar:
        raise RuntimeError("opening this container needs bsdtar on PATH")
    _run([bsdtar, "-x", "-f", str(src), "-C", str(dest)])


def _ar(src: Path, dest: Path) -> None:
    """Unpack a Unix ar archive (a .deb) with the standard library."""
    data = src.read_bytes()
    position, index = 8, 0
    while position + 60 <= len(data):
        header = data[position:position + 60]
        name = header[:16].decode(errors="replace").strip().rstrip("/") or "member"
        size = int(header[48:58].decode().strip() or 0)
        body = data[position + 60:position + 60 + size]
        (dest / f"{index:03d}-{Path(name).name}").write_bytes(body)
        position += 60 + size + (size % 2)
        index += 1
    if index == 0:
        raise RuntimeError("an empty ar archive")


# --- scanning -----------------------------------------------------------------

def scan_file(path: Path, location: str, names: re.Pattern[bytes], control: bytes, result: Result, depth: int,
              workdir: Path, allowed: re.Pattern[str] | None = None) -> None:
    """Scan one file and every container in it, into ``result``.

    A file that is neither a container nor an image or font, and whose bytes
    look compressed or encrypted, must hold the control itself: a fleet name
    in it would not be seen, and no other file can vouch for it.
    """
    data = path.read_bytes()
    result.files += 1
    found = len(re.findall(re.escape(control), data, re.IGNORECASE))
    result.control += found
    for m in names.finditer(data):
        start, end = max(0, m.start() - CONTEXT), min(len(data), m.end() + CONTEXT)
        result.matches.append(Match(location, m.start(), m.group().decode(errors="replace"), printable(data[start:end])))
    head = data[:SNIFF]
    kind = kind_of(path, head, len(data))
    if kind is None:
        if not found and not head.startswith(MEDIA_MAGIC) and entropy(data) > UNREADABLE_BITS:
            if allowed is not None and allowed.fullmatch(path.name):
                result.allowed.append(location)
            else:
                result.unreadable.append(f"{location} ({entropy(data):.2f} bits/byte)")
        return
    del data
    if depth >= MAX_DEPTH:
        result.errors.append(f"{location}: containers nested deeper than {MAX_DEPTH}")
        return
    dest = Path(tempfile.mkdtemp(prefix=f"{kind}-", dir=workdir))
    try:
        open_container(kind, path, dest)
        result.containers += 1
        inner = sorted(p for p in dest.rglob("*") if p.is_file() and not p.is_symlink())
        if not inner:
            result.errors.append(f"{location}: the {kind} container holds no files")
        for member in inner:
            scan_file(member, f"{location}!{member.relative_to(dest)}", names, control, result, depth + 1, workdir,
                      allowed)
    except Exception as err:  # noqa: BLE001 - every failure to open is reported, and fails the check
        result.errors.append(f"{location}: cannot open it as {kind}: {err}")
    finally:
        shutil.rmtree(dest, ignore_errors=True)


def check_artifact(path: Path, names: re.Pattern[bytes], control: bytes, workdir: Path,
                   allowed: re.Pattern[str] | None = None) -> Result:
    """Scan one artifact: a file, or a directory with everything under it."""
    result = Result()
    for file in files_in(path):
        scan_file(file, str(file), names, control, result, 0, workdir, allowed)
    if result.files == 0:
        result.errors.append(f"{path}: an empty directory")
    return result


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("paths", nargs="+", type=Path, help="artifacts: files, or directories whose files are each an artifact")
    parser.add_argument("--names", type=Path, default=DEFAULT_NAMES, help="the fleet-name list (default: %(default)s)")
    parser.add_argument("--allowed", type=Path, default=DEFAULT_ALLOWED,
                        help="base names of unreadable files allowed without the control (default: %(default)s)")
    parser.add_argument("--control", default=DEFAULT_CONTROL,
                        help="a string an artifact holding unreadable data must contain, in any case "
                             "(default: %(default)s)")
    args = parser.parse_args(argv)

    if not args.control:
        print("check-release-fleet-names: --control must not be empty", file=sys.stderr)
        return 2
    try:
        names = load_names(args.names)
        allowed = load_allowed(args.allowed)
        artifacts = artifacts_under(args.paths)
    except (OSError, ValueError, re.error) as err:
        print(f"check-release-fleet-names: {err}", file=sys.stderr)
        return 2
    if not artifacts:
        print(f"check-release-fleet-names: no files under {' '.join(map(str, args.paths))}", file=sys.stderr)
        return 2

    control = args.control.encode()
    failed = False
    with tempfile.TemporaryDirectory(prefix="fleet-names-") as work:
        for artifact in artifacts:
            result = check_artifact(artifact, names, control, Path(work), allowed)
            problems = []
            if result.matches:
                problems.append(f"{len(result.matches)} fleet host name(s)")
            if result.errors:
                problems.append(f"{len(result.errors)} container(s) that could not be opened")
            if result.unreadable:
                problems.append(f"{len(result.unreadable)} file(s) that look compressed or encrypted and hold no "
                                f"control string {args.control!r}, so a fleet name in them would not be seen")
            if not problems:
                note = f"; {len(result.allowed)} allowed unreadable file(s)" if result.allowed else ""
                print(f"ok: {artifact} ({result.files} file(s), {result.containers} container(s) opened; "
                      f"control seen {result.control} time(s){note})")
                continue
            failed = True
            print(f"FAIL: {artifact}: {'; '.join(problems)}", file=sys.stderr)
            for error in result.errors:
                print(f"  cannot open: {error}", file=sys.stderr)
            for unreadable in result.unreadable[:SHOWN_PER_ARTIFACT]:
                print(f"  unreadable: {unreadable}", file=sys.stderr)
            if len(result.unreadable) > SHOWN_PER_ARTIFACT:
                print(f"  {len(result.unreadable) - SHOWN_PER_ARTIFACT} more unreadable file(s) not shown", file=sys.stderr)
            for m in result.matches[:SHOWN_PER_ARTIFACT]:
                print(f"  {m.location} @ {m.offset}: {m.name}  …{m.context}…", file=sys.stderr)
            if len(result.matches) > SHOWN_PER_ARTIFACT:
                print(f"  {len(result.matches) - SHOWN_PER_ARTIFACT} more not shown", file=sys.stderr)
    if failed:
        print("Fleet names belong in specs, milestones, issues, comments and tests, not in string literals, "
              "embedded config or bundled code (scripts/release-fleet-names.txt).", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
