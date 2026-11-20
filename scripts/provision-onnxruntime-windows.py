#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Place Microsoft's onnxruntime.dll beside the Windows ah.exe.

On Windows, `ort` is built with `load-dynamic` (see
crates/ah-semantic-index/Cargo.toml): ONNX Runtime is not linked into ah.exe
but loaded at run time from `onnxruntime.dll` in the executable's directory.
Linking pyke's prebuilt static ONNX Runtime made ah.exe die with
STATUS_ILLEGAL_INSTRUCTION before `main` on CPUs without BMI2 (resolved
issue, in git history: issues/2026-10-11-windows-ah-exe-dies-with-illegal-
instruction-on-cpus-without-bmi2.org).

This fetches Microsoft's official Microsoft.ML.OnnxRuntime NuGet package at
the version pinned below, checks its SHA-256, and writes into DEST:

  onnxruntime.dll                      the runtime ah.exe loads
  onnxruntime-LICENSE.txt              its MIT license
  onnxruntime-ThirdPartyNotices.txt    the notices that license requires

The package holds the DLL for every Windows architecture
(runtimes/win-<arch>/native/onnxruntime.dll). It used to come from the
microsoft/onnxruntime GitHub release archives, but that repository no longer
resolves (resolved issue, in git history: issues/2026-11-20-onnxruntime-
windows-provisioning-downloads-from-a-github-repository-that-no-longer-
exists.org).

Before writing anything it checks that the package is the release it claims:
the nuspec's version is the pinned one, the DLL's version resource carries
the pinned major.minor and its PE header the requested architecture, and the
C API header's ORT_API_VERSION is at least the API level `ort` is built for.
`ort` 2.0.0-rc.12 with `api-24` needs ONNX Runtime 1.24 or later, and refuses
an older library when it loads it. Packages are cached under --cache-dir so
repeated builds do not download 125 MB again.

Usage:
  scripts/provision-onnxruntime-windows.py --arch x64 --dest target/x86_64-pc-windows-msvc/release
"""

from __future__ import annotations

import argparse
import hashlib
import os
from pathlib import Path
import re
import shutil
import struct
import sys
import tempfile
import urllib.request
import xml.etree.ElementTree as ElementTree
import zipfile

PACKAGE_ID = "Microsoft.ML.OnnxRuntime"
VERSION = "1.24.2"

# The ONNX Runtime C API level `ort` is built for (its `api-24` feature in
# crates/ah-semantic-index/Cargo.toml).
ORT_API_VERSION = 24

# sha256 of the .nupkg as nuget.org serves it at PACKAGE_ID/VERSION
# (curl -sSfL "$(scripts/provision-onnxruntime-windows.py --print-url)" | sha256sum).
PACKAGE_SHA256 = "782564d3d68e87269ea1812cc94710ad06fe014faf093f01a6f89d0bd58719d3"

# NuGet's flat container serves a package at a URL built from its lower-cased
# id and version:
# https://learn.microsoft.com/en-us/nuget/api/package-base-address-resource#download-package-content-nupkg
URL = "https://api.nuget.org/v3-flatcontainer/{id}/{version}/{name}"

# --arch -> (the package's runtime directory, the DLL's PE machine type).
# Machine types: https://learn.microsoft.com/en-us/windows/win32/debug/pe-format#machine-types
RUNTIMES = {
    "x64": ("win-x64", 0x8664),
    "arm64": ("win-arm64", 0xAA64),
}

# Package member -> file in DEST; "{runtime}" is the arch's runtime directory.
MEMBERS = {
    "runtimes/{runtime}/native/onnxruntime.dll": "onnxruntime.dll",
    "LICENSE": "onnxruntime-LICENSE.txt",
    "ThirdPartyNotices.txt": "onnxruntime-ThirdPartyNotices.txt",
}

API_HEADER = "build/native/include/onnxruntime_c_api.h"

# VS_FIXEDFILEINFO.dwSignature and the dwStrucVersion that follows it:
# https://learn.microsoft.com/en-us/windows/win32/api/verrsrc/ns-verrsrc-vs_fixedfileinfo
FIXED_FILE_INFO = struct.pack("<II", 0xFEEF04BD, 0x00010000)


class ProvisionError(Exception):
    pass


def package_file_name() -> str:
    return f"{PACKAGE_ID.lower()}.{VERSION}.nupkg"


def package_url() -> str:
    return URL.format(id=PACKAGE_ID.lower(), version=VERSION, name=package_file_name())


def sha256_of(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1 << 20), b""):
            digest.update(chunk)
    return digest.hexdigest()


def fetch_package(cache_dir: Path) -> Path:
    """Return a verified copy of the NuGet package, downloading it if needed."""
    expected = PACKAGE_SHA256
    cache_dir.mkdir(parents=True, exist_ok=True)
    cached = cache_dir / package_file_name()
    if cached.exists() and sha256_of(cached) == expected:
        return cached

    url = package_url()
    print(f"Downloading {url}", file=sys.stderr)
    # Download beside the cache entry and rename only after the hash matches,
    # so an interrupted or tampered download never becomes the cached copy.
    with tempfile.NamedTemporaryFile(dir=cache_dir, delete=False, suffix=".part") as tmp:
        tmp_path = Path(tmp.name)
    try:
        with urllib.request.urlopen(url, timeout=120) as response, tmp_path.open("wb") as out:
            shutil.copyfileobj(response, out)
        actual = sha256_of(tmp_path)
        if actual != expected:
            raise ProvisionError(
                f"{package_file_name()}: sha256 {actual} does not match the pinned {expected}"
            )
        os.replace(tmp_path, cached)
    finally:
        tmp_path.unlink(missing_ok=True)
    return cached


def nuspec_version(zf: zipfile.ZipFile) -> str:
    """The <metadata><version> of the package's nuspec."""
    names = [n for n in zf.namelist() if "/" not in n and n.lower().endswith(".nuspec")]
    if len(names) != 1:
        raise ProvisionError(f"expected one .nuspec at the package root, found {names}")
    root = ElementTree.fromstring(zf.read(names[0]))
    # The nuspec namespace changes between schema revisions; match by local name.
    version = next((e.text for e in root.iter() if e.tag.rsplit("}", 1)[-1] == "version"), None)
    if not version:
        raise ProvisionError(f"{names[0]} names no version")
    return version.strip()


def api_level(header: str) -> int:
    match = re.search(r"^#define ORT_API_VERSION (\d+)\s*$", header, re.MULTILINE)
    if match is None:
        raise ProvisionError(f"{API_HEADER} defines no ORT_API_VERSION")
    return int(match.group(1))


def pe_machine(dll: bytes) -> int:
    """IMAGE_FILE_HEADER.Machine, from the PE header e_lfanew points at."""
    if dll[:2] != b"MZ" or len(dll) < 0x40:
        raise ProvisionError("onnxruntime.dll is not a PE image (no MZ header)")
    (pe_offset,) = struct.unpack_from("<I", dll, 0x3C)
    if dll[pe_offset : pe_offset + 4] != b"PE\0\0":
        raise ProvisionError("onnxruntime.dll is not a PE image (no PE signature)")
    (machine,) = struct.unpack_from("<H", dll, pe_offset + 4)
    return machine


def dll_file_version(dll: bytes) -> tuple[int, int, int, int]:
    """The binary file version from the DLL's VS_FIXEDFILEINFO.

    Microsoft's onnxruntime.dll carries major.minor and a build stamp, not the
    patch release (1.24.2's is 1.24.26.218; its FileVersion string reads
    1.24.20260218.6.058787c), so the patch is checked through the nuspec
    version only."""
    at = dll.find(FIXED_FILE_INFO)
    if at < 0:
        raise ProvisionError("onnxruntime.dll has no version resource (VS_FIXEDFILEINFO)")
    ms, ls = struct.unpack_from("<II", dll, at + len(FIXED_FILE_INFO))
    return ms >> 16, ms & 0xFFFF, ls >> 16, ls & 0xFFFF


def verify(zf: zipfile.ZipFile, arch: str, dll: bytes) -> None:
    """Refuse a package that is not the pinned release for `arch`."""
    version = nuspec_version(zf)
    if version != VERSION:
        raise ProvisionError(f"the package says it is ONNX Runtime {version}, not {VERSION}")

    level = api_level(zf.read(API_HEADER).decode("utf-8", "replace"))
    if level < ORT_API_VERSION:
        raise ProvisionError(
            f"{API_HEADER} defines ORT_API_VERSION {level}; ort needs {ORT_API_VERSION} or later"
        )

    _runtime, machine = RUNTIMES[arch]
    found = pe_machine(dll)
    if found != machine:
        raise ProvisionError(
            f"onnxruntime.dll for {arch} has PE machine {found:#06x}, not {machine:#06x}"
        )

    major, minor, _patch = (int(part) for part in VERSION.split("."))
    file_version = dll_file_version(dll)
    if file_version[:2] != (major, minor):
        shown = ".".join(str(part) for part in file_version)
        raise ProvisionError(f"onnxruntime.dll is version {shown}, not {major}.{minor}")


def extract(package: Path, arch: str, dest: Path) -> list[Path]:
    """Write the pinned members of `package` for `arch` into `dest`; return the files.

    Every check runs before the first file is written, so a rejected package
    leaves DEST untouched."""
    runtime, _machine = RUNTIMES[arch]
    with zipfile.ZipFile(package) as zf:
        contents = {target: zf.read(member.format(runtime=runtime)) for member, target in MEMBERS.items()}
        verify(zf, arch, contents["onnxruntime.dll"])
    dest.mkdir(parents=True, exist_ok=True)
    written = []
    for target, data in contents.items():
        out = dest / target
        out.write_bytes(data)
        written.append(out)
    return written


def default_cache_dir() -> Path:
    base = os.environ.get("LOCALAPPDATA") or os.environ.get("XDG_CACHE_HOME") or str(Path.home() / ".cache")
    return Path(base) / "agent-harbor" / "onnxruntime"


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--print-url", action="store_true", help="print the package URL and exit")
    parser.add_argument("--arch", choices=sorted(RUNTIMES))
    parser.add_argument("--dest", type=Path, help="directory holding ah.exe")
    parser.add_argument("--cache-dir", type=Path, default=default_cache_dir())
    args = parser.parse_args(argv)
    if args.print_url:
        print(package_url())
        return 0
    if args.arch is None or args.dest is None:
        parser.error("--arch and --dest are required")
    try:
        package = fetch_package(args.cache_dir)
        for path in extract(package, args.arch, args.dest):
            print(f"Provisioned {path}")
    except (ProvisionError, OSError, KeyError, zipfile.BadZipFile) as error:
        print(f"provision-onnxruntime-windows: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
