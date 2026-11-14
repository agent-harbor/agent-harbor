#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Assemble Tier 1 with its ELF closure, loader, and portable fontconfig data.

GTK cannot be linked into the static-musl CLI payload. Resolve the Nix-built
helper's actual ELF dependencies before rewriting their paths, and include the
explicit dlopen roots supplied by nix/linux-background.nix. The resulting
launcher works independently of the build host's Nix store and glibc version.
"""

from __future__ import annotations

import argparse
import hashlib
import json
from pathlib import Path
import shutil
import subprocess


def elf_attribute(path: Path, attribute: str, *, optional: bool = False) -> str:
    result = subprocess.run(
        ["patchelf", f"--print-{attribute}", str(path)], text=True, capture_output=True
    )
    if result.returncode and not optional:
        raise RuntimeError(f"cannot inspect {path}: {result.stderr.strip()}")
    return result.stdout.strip() if result.returncode == 0 else ""


def digest(path: Path) -> str:
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def bundle(binary: Path, output: Path, library_dirs: list[Path], font: Path, xkb_root: Path) -> None:
    """Write a relocatable package, refusing unresolved or conflicting libraries."""
    runtime = output / "lib/ah-background"
    runtime.mkdir(parents=True)
    (output / "bin").mkdir()
    loader = Path(elf_attribute(binary, "interpreter"))
    # ld.so itself has no interpreter. A private loader is necessary because
    # the helper may use a newer glibc than the distribution running the GUI.
    conventional_loader = (
        "/lib/ld-linux-aarch64.so.1" if "aarch64" in loader.name else "/lib64/ld-linux-x86-64.so.2"
    )
    sources: dict[str, Path] = {}

    def include(source: Path, name: str) -> None:
        resolved = source.resolve(strict=True)
        if name in sources:
            if sources[name] != resolved:
                raise RuntimeError(f"conflicting libraries named {name}: {sources[name]} and {resolved}")
            return
        sources[name] = resolved
        search = [
            Path(entry.replace("${ORIGIN}", str(resolved.parent)).replace("$ORIGIN", str(resolved.parent)))
            for entry in elf_attribute(resolved, "rpath").split(":") if entry
        ] + [resolved.parent, loader.parent] + library_dirs
        for needed in elf_attribute(resolved, "needed").splitlines():
            candidates = [Path(needed)] if "/" in needed else [directory / needed for directory in search]
            dependency = next((candidate for candidate in candidates if candidate.is_file()), None)
            if dependency is None:
                raise RuntimeError(f"unresolved dependency {needed} of {resolved}")
            include(dependency, Path(needed).name)

    include(binary, "ah-background")
    include(loader, "ld.so")
    for directory in library_dirs:
        libraries = sorted(directory.glob("*.so*"))
        if not libraries:
            raise RuntimeError(f"dlopen library directory is empty: {directory}")
        for library in libraries:
            include(library, library.name)

    for name, source in sources.items():
        destination = runtime / name
        shutil.copyfile(source, destination)
        destination.chmod(0o755)
        for needed in elf_attribute(source, "needed").splitlines():
            if "/" in needed:
                subprocess.run(
                    ["patchelf", "--replace-needed", needed, Path(needed).name, str(destination)], check=True
                )
        if source != loader.resolve():
            subprocess.run(["patchelf", "--set-rpath", "$ORIGIN", str(destination)], check=True)
        if elf_attribute(source, "interpreter", optional=True):
            subprocess.run(
                ["patchelf", "--set-interpreter", conventional_loader, str(destination)], check=True
            )

    (runtime / "fonts").mkdir()
    shutil.copyfile(font, runtime / "fonts/DejaVuSans.ttf")
    # libxkbcommon's compiled default is a Nix store directory. GTK/Winit need
    # these rules and key symbols even though they are not ELF dependencies.
    shutil.copytree(xkb_root, runtime / "xkb")
    (runtime / "fonts.conf").write_text('''<?xml version="1.0"?>
<!DOCTYPE fontconfig SYSTEM "urn:fontconfig:fonts.dtd">
<fontconfig>
  <dir prefix="relative">fonts</dir>
  <dir>/usr/share/fonts</dir>
  <dir>/usr/local/share/fonts</dir>
  <dir prefix="xdg">fonts</dir>
  <cachedir prefix="xdg">fontconfig</cachedir>
  <alias><family>sans-serif</family><prefer><family>DejaVu Sans</family></prefer></alias>
</fontconfig>
''')
    launcher = output / "bin/ah-background"
    launcher.write_text('''#!/bin/sh
# Resolve relative to the installed launcher, including electron-builder's
# resources/cli/ -> resources/lib/ layout. Do not inherit build-time Nix paths.
bin_dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd) || exit 1
runtime=$(CDPATH= cd -- "$bin_dir/../lib/ah-background" && pwd) || exit 1
# current_exe() under an explicitly invoked ELF loader names the loader.
# Register the stable launcher when the CLI caller did not supply --binary;
# GUI registration already supplies it and is left unchanged.
if [ "$#" -eq 1 ] && [ "$1" = install ]; then
  set -- install --binary "$bin_dir/ah-background"
fi
export FONTCONFIG_FILE="$runtime/fonts.conf"
export XKB_CONFIG_ROOT="$runtime/xkb"
exec "$runtime/ld.so" --argv0 "$bin_dir/ah-background" --library-path "$runtime" "$runtime/ah-background" "$@"
''')
    launcher.chmod(0o755)
    with binary.open("rb") as stream:
        machine = int.from_bytes(stream.read(20)[18:20], "little")
    (runtime / "runtime.json").write_text(json.dumps({
        "schema": 1,
        "architecture": {62: "x64", 183: "arm64"}[machine],
        "files": {
            name: digest(runtime / name)
            for name in sorted(path.relative_to(runtime).as_posix() for path in runtime.rglob("*") if path.is_file())
        },
        "launcherSha256": digest(launcher),
    }, indent=2) + "\n")


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--library-dir", type=Path, action="append", default=[])
    parser.add_argument("--font", type=Path, required=True)
    parser.add_argument("--xkb-root", type=Path, required=True)
    args = parser.parse_args()
    bundle(args.binary, args.output, args.library_dir, args.font, args.xkb_root)


if __name__ == "__main__":
    main()
