#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Verify and stage the complete portable Background Process runtime.

The manifest binds every copied runtime file to the Nix-built closure. ELF
inspection separately proves that dependencies resolve within that closure and
that no loader/RPATH entry still depends on the build host's Nix store.

For an Electron package, verify also checks the AppImage dispatcher that
afterPack.cjs installs in place of the Electron executable, and the fused
Electron executable beside it (specs/Agent-Harbor-GUI.md § "Background Process
Login Start From an AppImage", Option 1).
"""

from __future__ import annotations

import argparse
import hashlib
import json
import mmap
import os
from pathlib import Path, PurePosixPath
import shutil
import subprocess
import sys
import tempfile


def digest(path: Path) -> str:
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def inspect_elf(path: Path, attribute: str, *, optional: bool = False) -> str:
    result = subprocess.run(
        ["patchelf", f"--print-{attribute}", str(path)], capture_output=True, text=True
    )
    if result.returncode and not optional:
        raise ValueError(f"cannot inspect {path}: {result.stderr.strip()}")
    return result.stdout.strip() if result.returncode == 0 else ""


def verify(package: Path, architecture: str, launcher_directory: str = "bin") -> None:
    """Reject missing, corrupted, wrong-architecture, or nonportable runtimes."""
    runtime = package / "lib/ah-background"
    launcher = package / launcher_directory / "ah-background"
    for directory in (package / "lib", runtime, package / launcher_directory):
        if directory.is_symlink():
            raise ValueError(f"runtime directory is a symlink: {directory}")
    manifest = json.loads((runtime / "runtime.json").read_text())
    if manifest.get("schema") != 1 or manifest.get("architecture") != architecture:
        raise ValueError(f"invalid runtime manifest for {architecture}")
    files = manifest.get("files", {})
    required = {"ah-background", "ld.so", "fonts.conf", "fonts/DejaVuSans.ttf", "libgtk-3.so.0",
                "libfontconfig.so.1", "libxkbcommon.so.0", "xkb/rules/evdev", "xkb/symbols/us"}
    if not required.issubset(files):
        raise ValueError(f"runtime manifest lacks required files: {sorted(required - files.keys())}")
    if not os.access(launcher, os.X_OK) or digest(launcher) != manifest.get("launcherSha256"):
        raise ValueError("missing or changed executable launcher")
    if "/nix/store" in launcher.read_text() or "/nix/store" in (runtime / "fonts.conf").read_text():
        raise ValueError("launcher/fontconfig contains a Nix store path")
    for name, expected in files.items():
        relative = PurePosixPath(name)
        if relative.is_absolute() or ".." in relative.parts:
            raise ValueError(f"unsafe runtime path: {name}")
        path = runtime / name
        if any(parent.is_symlink() for parent in path.parents if parent != runtime and parent.is_relative_to(runtime)):
            raise ValueError(f"runtime parent directory is a symlink: {name}")
        if path.is_symlink() or not path.is_file() or digest(path) != expected:
            raise ValueError(f"missing or changed runtime file: {name}")
        with path.open("rb") as stream:
            header = stream.read(20)
        if header[:4] != b"\x7fELF":
            continue
        if int.from_bytes(header[18:20], "little") != ELF_MACHINES[architecture]:
            raise ValueError(f"wrong ELF architecture: {name}")
        for attribute in ("rpath", "interpreter"):
            if "/nix/store" in inspect_elf(path, attribute, optional=attribute == "interpreter"):
                raise ValueError(f"{name} retains a Nix store {attribute}")
        for dependency in inspect_elf(path, "needed").splitlines():
            if "/" in dependency or dependency not in files:
                raise ValueError(f"{name} has an unbundled dependency: {dependency}")
    for executable in (runtime / "ah-background", runtime / "ld.so"):
        if not os.access(executable, os.X_OK):
            raise ValueError(f"runtime is not executable: {executable}")


ELF_MACHINES = {"x64": 62, "arm64": 183}
# @electron/fuses: the sentinel precedes the wire version, the wire length and
# one byte per fuse ('0' disabled, '1' enabled, 'r' removed).
# <https://github.com/electron/fuses/blob/main/src/constants.ts>
FUSE_SENTINEL = b"dL7pKGdnNz796PbbjQWNKmHXBZaB9tsX"
FUSE_WIRE_VERSION = 1


def verify_electron_app(app_directory: Path, executable: str, dispatcher: Path,
                        fuses: dict[str, bool], architecture: str) -> None:
    """Require `executable` to be the dispatcher and `<executable>.bin` the fused Electron."""
    installed = app_directory / executable
    electron = app_directory / f"{executable}.bin"
    if installed.is_symlink() or not installed.is_file() or installed.read_bytes() != dispatcher.read_bytes():
        raise ValueError(f"{installed} is not the AppImage dispatcher {dispatcher}")
    if not os.access(installed, os.X_OK):
        raise ValueError(f"the AppImage dispatcher is not executable: {installed}")
    if electron.is_symlink() or not electron.is_file() or not os.access(electron, os.X_OK):
        raise ValueError(f"missing executable Electron beside the dispatcher: {electron}")
    with electron.open("rb") as stream, mmap.mmap(stream.fileno(), 0, access=mmap.ACCESS_READ) as image:
        header = image[:20]
        if header[:4] != b"\x7fELF" or int.from_bytes(header[18:20], "little") != ELF_MACHINES[architecture]:
            raise ValueError(f"{electron} is not an {architecture} ELF executable")
        position = image.find(FUSE_SENTINEL)
        if position < 0 or image.find(FUSE_SENTINEL, position + 1) >= 0:
            raise ValueError(f"{electron} does not have exactly one Electron fuse wire")
        position += len(FUSE_SENTINEL)
        if image[position] != FUSE_WIRE_VERSION:
            raise ValueError(f"{electron} has fuse wire version {image[position]}, not {FUSE_WIRE_VERSION}")
        wire = image[position + 2:position + 2 + image[position + 1]]
    for index, enabled in fuses.items():
        expected = ord("1") if enabled else ord("0")
        if int(index) >= len(wire) or wire[int(index)] != expected:
            raise ValueError(f"{electron} fuse {index} is not {'enabled' if enabled else 'disabled'}")


def stage(package: Path, destination: Path, architecture: str) -> None:
    """Validate fresh input before replacing an earlier architecture's staging."""
    verify(package, architecture)
    destination.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix=".background-stage-", dir=destination.parent) as scratch:
        staged = Path(scratch) / "payload"
        shutil.copytree(package, staged)
        # Store directories are read-only; generated staging must be removable
        # on the next build without requiring changes to the Nix store.
        for directory, _, _ in os.walk(staged):
            Path(directory).chmod(0o755)
        verify(staged, architecture)
        if destination.exists():
            shutil.rmtree(destination)
        staged.rename(destination)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("operation", choices=("verify", "stage"))
    parser.add_argument("--package", type=Path, required=True)
    parser.add_argument("--arch", choices=("x64", "arm64"), required=True)
    parser.add_argument("--destination", type=Path)
    parser.add_argument("--launcher-directory", choices=("bin", "cli"), default="bin")
    electron = parser.add_argument_group("Electron package (verify only; all four together)")
    electron.add_argument("--app-directory", type=Path, help="the unpacked app, e.g. linux-unpacked")
    electron.add_argument("--executable", help="the Linux executable name AppRun starts")
    electron.add_argument("--dispatcher", type=Path, help="the dispatcher source afterPack.cjs installs")
    electron.add_argument("--electron-fuses", type=json.loads,
                          help='hardened fuses by wire index, e.g. {"0": false, "1": true}')
    args = parser.parse_args()
    electron_arguments = (args.app_directory, args.executable, args.dispatcher, args.electron_fuses)
    if any(value is not None for value in electron_arguments) and None in electron_arguments:
        parser.error("--app-directory, --executable, --dispatcher and --electron-fuses go together")
    if args.app_directory is not None and args.operation != "verify":
        parser.error("the Electron package options apply to verify only")
    try:
        if args.operation == "stage":
            if args.destination is None:
                parser.error("stage requires --destination")
            stage(args.package, args.destination, args.arch)
        else:
            verify(args.package, args.arch, args.launcher_directory)
            if args.app_directory is not None:
                if not isinstance(args.electron_fuses, dict) or not args.electron_fuses:
                    parser.error("--electron-fuses must be a nonempty JSON object")
                verify_electron_app(args.app_directory, args.executable, args.dispatcher,
                                    args.electron_fuses, args.arch)
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        print(f"Background Process packaging failed: {error}", file=sys.stderr)
        return 1
    print(f"Background Process {args.operation} passed ({args.arch})")
    return 0


if __name__ == "__main__":
    sys.exit(main())
