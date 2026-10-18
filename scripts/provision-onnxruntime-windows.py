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

This fetches the official Microsoft release archive pinned below, checks its
SHA-256 (the digest GitHub reports for the asset) and its VERSION_NUMBER, and
writes into DEST:

  onnxruntime.dll                      the runtime ah.exe loads
  onnxruntime-LICENSE.txt              its MIT license
  onnxruntime-ThirdPartyNotices.txt    the notices that license requires

The version must match the ONNX Runtime API level `ort` is built for:
`ort` 2.0.0-rc.12 with `api-24` needs ONNX Runtime 1.24 or later, and refuses
an older library when it loads it. Archives are cached under --cache-dir so
repeated builds do not download 75 MB again.

Usage:
  scripts/provision-onnxruntime-windows.py --arch x64 --dest target/x86_64-pc-windows-msvc/release
"""

from __future__ import annotations

import argparse
import hashlib
import os
from pathlib import Path
import shutil
import sys
import tempfile
import urllib.request
import zipfile

VERSION = "1.24.2"

# sha256 of each release asset, as GitHub reports it in the asset `digest`
# (`gh release view v1.24.2 -R microsoft/onnxruntime --json assets`).
ARCHIVES = {
    "x64": "8e3e9c826375352e29cb2614fe44f3d7a4b0ff7b8028ad7a456af9d949a7e8b0",
    "arm64": "dd8180d98e5a0ead7ead99029acc80b86a8b905b9aba4cc978e388039bb5823b",
}

URL = "https://github.com/microsoft/onnxruntime/releases/download/v{version}/{name}"

# Archive member (relative to the archive's top directory) -> file in DEST.
MEMBERS = {
    "lib/onnxruntime.dll": "onnxruntime.dll",
    "LICENSE": "onnxruntime-LICENSE.txt",
    "ThirdPartyNotices.txt": "onnxruntime-ThirdPartyNotices.txt",
}


class ProvisionError(Exception):
    pass


def archive_name(arch: str) -> str:
    return f"onnxruntime-win-{arch}-{VERSION}.zip"


def sha256_of(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1 << 20), b""):
            digest.update(chunk)
    return digest.hexdigest()


def fetch_archive(arch: str, cache_dir: Path) -> Path:
    """Return a verified copy of the release archive, downloading it if needed."""
    expected = ARCHIVES[arch]
    cache_dir.mkdir(parents=True, exist_ok=True)
    cached = cache_dir / archive_name(arch)
    if cached.exists() and sha256_of(cached) == expected:
        return cached

    url = URL.format(version=VERSION, name=archive_name(arch))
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
                f"{archive_name(arch)}: sha256 {actual} does not match the pinned {expected}"
            )
        os.replace(tmp_path, cached)
    finally:
        tmp_path.unlink(missing_ok=True)
    return cached


def extract(archive: Path, arch: str, dest: Path) -> list[Path]:
    """Write the pinned members of `archive` into `dest`; return the files."""
    top = archive_name(arch).removesuffix(".zip")
    dest.mkdir(parents=True, exist_ok=True)
    written = []
    with zipfile.ZipFile(archive) as zf:
        version = zf.read(f"{top}/VERSION_NUMBER").decode().strip()
        if version != VERSION:
            raise ProvisionError(f"{archive.name} says it is ONNX Runtime {version}, not {VERSION}")
        for member, target in MEMBERS.items():
            out = dest / target
            with zf.open(f"{top}/{member}") as src, out.open("wb") as dst:
                shutil.copyfileobj(src, dst)
            written.append(out)
    return written


def default_cache_dir() -> Path:
    base = os.environ.get("LOCALAPPDATA") or os.environ.get("XDG_CACHE_HOME") or str(Path.home() / ".cache")
    return Path(base) / "agent-harbor" / "onnxruntime"


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--arch", choices=sorted(ARCHIVES), required=True)
    parser.add_argument("--dest", type=Path, required=True, help="directory holding ah.exe")
    parser.add_argument("--cache-dir", type=Path, default=default_cache_dir())
    args = parser.parse_args(argv)
    try:
        archive = fetch_archive(args.arch, args.cache_dir)
        for path in extract(archive, args.arch, args.dest):
            print(f"Provisioned {path}")
    except (ProvisionError, OSError, KeyError, zipfile.BadZipFile) as error:
        print(f"provision-onnxruntime-windows: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
