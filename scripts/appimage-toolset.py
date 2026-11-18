#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Check our electron-builder AppImage toolset and the AppImages built with it.

specs/Packaging.md § "The AppImage runtime and the electron-builder toolset".
electron-builder 26.18.1 takes the AppImage toolset from the directory named
by APPIMAGE_TOOLS_PATH (spec fact D3) and checks nothing about it but that its
files exist. This script is what checks it:

``verify-toolset DIR``
    The toolset's manifest (``agent-harbor-toolset.json``) names each
    runtime's SHA-256 and size, and the runtimes match it. Each runtime is a
    static PIE of its architecture with no PT_INTERP, no DT_NEEDED and no
    RUNPATH; it has ``AI\\x02`` at offset 8, the ``.appimage`` and ``.static``
    markers, and the four zero-filled sections upstream's data_sections.ld
    reserves (``.digest_md5`` 16 bytes, ``.upd_info`` 1 KiB, ``.sha256_sig``
    1 KiB, ``.sig_key`` 8 KiB; spec fact D7); and it carries the commit URL
    the manifest names, which ``--appimage-version`` prints. With
    ``--run-version`` the runtime of the host's architecture is also run.

``verify-image IMAGE --toolset DIR --arch x64|arm64``
    The image starts with exactly the toolset's runtime for that
    architecture, byte for byte, followed by the squashfs. It refuses an
    image built with the stock runtime.

``verify-release RELEASE_DIR --toolset DIR --arch x64|arm64``
    The post-build check of the Linux recipes: ``verify-image`` on every
    AppImage of that architecture electron-builder wrote to RELEASE_DIR
    (``electron-app/release/<version>``), of which there must be one.

``release-images RELEASE_DIR --arch x64|arm64``
    Print the AppImages of that architecture in RELEASE_DIR, one path per
    line, by the same rule as ``verify-release``.
    ``scripts/collect-electron-artifacts.sh`` takes the release's AppImage
    from it, so it collects the image the post-build check verified.

Usable as a library: ``verify_toolset`` and ``verify_image`` raise
``ToolsetError``.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import platform
import struct
import subprocess
import sys
from dataclasses import dataclass
from pathlib import Path

MANIFEST = "agent-harbor-toolset.json"
MANIFEST_SCHEMA = "agent-harbor.appimage-toolset.v1"
ARCHES = ("x64", "arm64")
# ELF e_machine values: https://refspecs.linuxfoundation.org/elf/gabi4+/ch4.eheader.html
ELF_MACHINE = {"x64": 62, "arm64": 183}
ET_DYN = 3
PT_INTERP = 3
PT_DYNAMIC = 2
DT_NULL, DT_NEEDED, DT_RPATH, DT_RUNPATH = 0, 1, 15, 29
# data_sections.ld of AppImage/type2-runtime (spec fact D7).
RESERVED_SECTIONS = {".digest_md5": 16, ".upd_info": 1024, ".sha256_sig": 1024, ".sig_key": 8192}
MARKER_SECTIONS = {".appimage": b"AI\x02", ".static": b"static"}
SQUASHFS_MAGIC = b"hsqs"


class ToolsetError(Exception):
    """The toolset or an image does not meet the contract."""


@dataclass
class Section:
    name: str
    offset: int
    size: int
    kind: int


@dataclass
class Elf:
    machine: int
    elf_type: int
    program_header_types: list[int]
    dynamic_tags: list[int]
    sections: dict[str, Section]


def parse_elf(data: bytes) -> Elf:
    """Parse the parts of a 64-bit little-endian ELF this check needs."""
    if data[:4] != b"\x7fELF":
        raise ToolsetError("not an ELF file")
    if data[4] != 2 or data[5] != 1:
        raise ToolsetError("not a 64-bit little-endian ELF")
    (elf_type, machine) = struct.unpack_from("<HH", data, 16)
    (phoff, shoff) = struct.unpack_from("<QQ", data, 32)
    (phentsize, phnum, shentsize, shnum, shstrndx) = struct.unpack_from("<HHHHH", data, 54)

    program_header_types = []
    dynamic_tags = []
    for index in range(phnum):
        base = phoff + index * phentsize
        (p_type,) = struct.unpack_from("<I", data, base)
        program_header_types.append(p_type)
        if p_type == PT_DYNAMIC:
            (p_offset,) = struct.unpack_from("<Q", data, base + 8)
            (p_filesz,) = struct.unpack_from("<Q", data, base + 32)
            for entry in range(p_filesz // 16):
                (tag, _value) = struct.unpack_from("<qQ", data, p_offset + entry * 16)
                if tag == DT_NULL:
                    break
                dynamic_tags.append(tag)

    headers = []
    for index in range(shnum):
        base = shoff + index * shentsize
        (name, kind) = struct.unpack_from("<II", data, base)
        (offset, size) = struct.unpack_from("<QQ", data, base + 24)
        headers.append((name, kind, offset, size))
    sections = {}
    if headers:
        strtab_offset = headers[shstrndx][2]
        for name, kind, offset, size in headers:
            end = data.index(b"\0", strtab_offset + name)
            section_name = data[strtab_offset + name : end].decode("ascii", "replace")
            sections[section_name] = Section(section_name, offset, size, kind)
    return Elf(machine, elf_type, program_header_types, dynamic_tags, sections)


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1 << 20), b""):
            digest.update(chunk)
    return digest.hexdigest()


def load_manifest(toolset: Path) -> dict:
    path = toolset / MANIFEST
    try:
        manifest = json.loads(path.read_text())
    except (OSError, ValueError) as error:
        raise ToolsetError(f"cannot read the toolset manifest {path}: {error}") from error
    if manifest.get("schema") != MANIFEST_SCHEMA:
        raise ToolsetError(f"{path}: schema is {manifest.get('schema')!r}, expected {MANIFEST_SCHEMA!r}")
    for arch in ARCHES:
        entry = manifest.get("runtimes", {}).get(arch)
        if not isinstance(entry, dict) or not isinstance(entry.get("sha256"), str):
            raise ToolsetError(f"{path}: no runtime entry for {arch}")
    if not manifest.get("runtimeSource", {}).get("commitUrl"):
        raise ToolsetError(f"{path}: no runtimeSource.commitUrl")
    return manifest


def runtime_path(toolset: Path, arch: str) -> Path:
    return toolset / "runtimes" / f"runtime-{arch}"


def verify_runtime(path: Path, arch: str, expected: dict, commit_url: str) -> list[str]:
    """Problems with one runtime file, or an empty list."""
    problems = []
    try:
        data = path.read_bytes()
    except OSError as error:
        return [f"{path}: {error}"]
    if hashlib.sha256(data).hexdigest() != expected["sha256"]:
        problems.append(f"{path}: SHA-256 does not match the manifest")
    if expected.get("size") is not None and len(data) != expected["size"]:
        problems.append(f"{path}: size {len(data)} does not match the manifest's {expected['size']}")
    try:
        elf = parse_elf(data)
    except (ToolsetError, struct.error, ValueError, IndexError) as error:
        return problems + [f"{path}: {error}"]
    if elf.machine != ELF_MACHINE[arch]:
        problems.append(f"{path}: ELF machine {elf.machine}, expected {ELF_MACHINE[arch]} for {arch}")
    if elf.elf_type != ET_DYN:
        problems.append(f"{path}: ELF type {elf.elf_type} is not ET_DYN (a static PIE)")
    if PT_INTERP in elf.program_header_types:
        problems.append(f"{path}: has PT_INTERP (not static)")
    if DT_NEEDED in elf.dynamic_tags:
        problems.append(f"{path}: has DT_NEEDED entries (not static)")
    if DT_RUNPATH in elf.dynamic_tags or DT_RPATH in elf.dynamic_tags:
        problems.append(f"{path}: has a RUNPATH or RPATH")
    if data[8:11] != b"AI\x02":
        problems.append(f"{path}: no AI\\x02 at offset 8")
    for name, content in MARKER_SECTIONS.items():
        section = elf.sections.get(name)
        if section is None or data[section.offset : section.offset + section.size] != content:
            problems.append(f"{path}: marker section {name} missing or wrong")
    for name, size in RESERVED_SECTIONS.items():
        section = elf.sections.get(name)
        if section is None:
            problems.append(f"{path}: reserved section {name} missing")
        elif section.size != size:
            problems.append(f"{path}: {name} is {section.size} bytes, expected {size}")
        elif data[section.offset : section.offset + size] != bytes(size):
            problems.append(f"{path}: {name} is not zero-filled")
    if commit_url.encode() not in data:
        problems.append(f"{path}: does not carry the version {commit_url}")
    return problems


def host_arch() -> str | None:
    return {"x86_64": "x64", "aarch64": "arm64", "arm64": "arm64"}.get(platform.machine())


def verify_toolset(toolset: Path, run_version: bool = False) -> dict:
    """Raise ToolsetError unless ``toolset`` meets the contract; return its manifest."""
    if not toolset.is_absolute():
        raise ToolsetError(f"the toolset path must be absolute: {toolset}")
    manifest = load_manifest(toolset)
    commit_url = manifest["runtimeSource"]["commitUrl"]
    problems = []
    for tool in ("mksquashfs", "desktop-file-validate"):
        if not os.access(toolset / tool, os.X_OK):
            problems.append(f"{toolset / tool}: missing or not executable")
    for arch in ARCHES:
        if not (toolset / "lib" / arch).is_dir():
            problems.append(f"{toolset / 'lib' / arch}: missing")
        problems += verify_runtime(runtime_path(toolset, arch), arch, manifest["runtimes"][arch], commit_url)
    if run_version and not problems:
        arch = host_arch()
        if arch is not None:
            result = subprocess.run(
                [str(runtime_path(toolset, arch)), "--appimage-version"],
                capture_output=True,
                text=True,
                check=False,
            )
            expected = f"AppImage runtime version: {commit_url}"
            if result.returncode != 0 or expected not in result.stderr:
                problems.append(
                    f"runtime-{arch} --appimage-version printed {result.stderr.strip()!r} "
                    f"(exit {result.returncode}), expected {expected!r}"
                )
    if problems:
        raise ToolsetError("\n".join(problems))
    return manifest


def verify_image(image: Path, toolset: Path, arch: str) -> None:
    """Raise ToolsetError unless ``image`` starts with the toolset's runtime for ``arch``."""
    if arch not in ARCHES:
        raise ToolsetError(f"unknown architecture {arch!r}")
    manifest = load_manifest(toolset)
    runtime = runtime_path(toolset, arch).read_bytes()
    if hashlib.sha256(runtime).hexdigest() != manifest["runtimes"][arch]["sha256"]:
        raise ToolsetError(f"{runtime_path(toolset, arch)} does not match the toolset manifest")
    try:
        with image.open("rb") as handle:
            head = handle.read(len(runtime) + len(SQUASHFS_MAGIC))
    except OSError as error:
        raise ToolsetError(f"cannot read {image}: {error}") from error
    if head[: len(runtime)] != runtime:
        raise ToolsetError(
            f"{image} does not start with the toolset's runtime-{arch} "
            f"(sha256 {manifest['runtimes'][arch]['sha256']}): it was built with another runtime"
        )
    if head[len(runtime) :] != SQUASHFS_MAGIC:
        raise ToolsetError(f"{image}: no squashfs right after the runtime")


def release_images(release_dir: Path, arch: str) -> list[Path]:
    """The AppImages of ``arch`` in an electron-builder output directory.

    electron-builder names the arm64 image with its architecture
    (``<product>-<version>-arm64.AppImage``) and the x64 one without
    (``<product>-<version>.AppImage``)."""
    other = {"x64": ("arm64", "aarch64"), "arm64": ("x64", "x86_64")}[arch]
    own = {"x64": ("x64", "x86_64"), "arm64": ("arm64", "aarch64")}[arch]
    images = []
    for image in sorted(release_dir.glob("*.AppImage")):
        stem = image.name[: -len(".AppImage")]
        tags = set(stem.replace("_", "-").split("-"))
        # Untagged is x64's name only.
        if tags & set(own) or (arch == "x64" and not tags & set(other)):
            images.append(image)
    return images


def verify_release(release_dir: Path, toolset: Path, arch: str) -> list[Path]:
    images = release_images(release_dir, arch)
    if len(images) != 1:
        raise ToolsetError(f"expected one {arch} AppImage in {release_dir}, found {[i.name for i in images]}")
    for image in images:
        verify_image(image, toolset, arch)
    return images


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    sub = parser.add_subparsers(dest="command", required=True)
    toolset_cmd = sub.add_parser("verify-toolset")
    toolset_cmd.add_argument("toolset", type=Path)
    toolset_cmd.add_argument("--run-version", action="store_true")
    image_cmd = sub.add_parser("verify-image")
    image_cmd.add_argument("image", type=Path)
    image_cmd.add_argument("--toolset", type=Path, required=True)
    image_cmd.add_argument("--arch", choices=ARCHES, required=True)
    release_cmd = sub.add_parser("verify-release")
    release_cmd.add_argument("release_dir", type=Path)
    release_cmd.add_argument("--toolset", type=Path, required=True)
    release_cmd.add_argument("--arch", choices=ARCHES, required=True)
    images_cmd = sub.add_parser("release-images")
    images_cmd.add_argument("release_dir", type=Path)
    images_cmd.add_argument("--arch", choices=ARCHES, required=True)
    args = parser.parse_args(argv)
    try:
        if args.command == "verify-toolset":
            manifest = verify_toolset(args.toolset, args.run_version)
            print(f"AppImage toolset verified: {args.toolset} ({manifest['runtimeSource']['commitUrl']})")
        elif args.command == "release-images":
            for image in release_images(args.release_dir, args.arch):
                print(image)
        elif args.command == "verify-image":
            verify_image(args.image, args.toolset, args.arch)
            print(f"{args.image}: runtime is the toolset's runtime-{args.arch}")
        else:
            for image in verify_release(args.release_dir, args.toolset, args.arch):
                print(f"{image}: runtime is the toolset's runtime-{args.arch}")
    except ToolsetError as error:
        print(f"appimage-toolset: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
