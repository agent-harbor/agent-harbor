#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Verify and stage the complete portable Background Process runtime.

The manifest binds every copied runtime file to the Nix-built closure. ELF
inspection separately proves that dependencies resolve within that closure and
that no loader/RPATH entry still depends on the build host's Nix store.
"""

from __future__ import annotations

import argparse
import hashlib
import json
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
        if int.from_bytes(header[18:20], "little") != {"x64": 62, "arm64": 183}[architecture]:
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
    args = parser.parse_args()
    try:
        if args.operation == "stage":
            if args.destination is None:
                parser.error("stage requires --destination")
            stage(args.package, args.destination, args.arch)
        else:
            verify(args.package, args.arch, args.launcher_directory)
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        print(f"Background Process packaging failed: {error}", file=sys.stderr)
        return 1
    print(f"Background Process {args.operation} passed ({args.arch})")
    return 0


if __name__ == "__main__":
    sys.exit(main())
