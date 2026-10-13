#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Behaviour of scripts/provision-onnxruntime-windows.py.

The script places Microsoft's onnxruntime.dll beside the Windows ah.exe, which
loads it at run time. These tests drive the real script against release
archives crafted here and served from `file://` URLs, so they need no network.

Mock justification: the only substitution is the download location (the
module's URL template) and the pinned digest/version, so a test can serve a
small archive it controls. A real download is 75 MB per run and could not
exercise the failure paths (a wrong digest, a wrong VERSION_NUMBER, a
corrupted cache) on demand. Hashing, extraction, caching and file layout are
the script's own code, run unchanged.
"""

from __future__ import annotations

import hashlib
import importlib.util
import io
from pathlib import Path
import sys
import tempfile
import zipfile

ROOT = Path(__file__).resolve().parents[1]
SCRIPT = ROOT / "scripts" / "provision-onnxruntime-windows.py"


def load_module():
    spec = importlib.util.spec_from_file_location("provision_ort", SCRIPT)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def make_archive(path: Path, top: str, version: str) -> str:
    """Write a release-shaped archive; return its sha256."""
    with zipfile.ZipFile(path, "w") as zf:
        zf.writestr(f"{top}/VERSION_NUMBER", version + "\n")
        zf.writestr(f"{top}/lib/onnxruntime.dll", b"MZ fake onnxruntime " + version.encode())
        zf.writestr(f"{top}/LICENSE", "MIT License\n")
        zf.writestr(f"{top}/ThirdPartyNotices.txt", "notices\n")
    return hashlib.sha256(path.read_bytes()).hexdigest()


class Fixture:
    def __init__(self, tmp: Path, version: str | None = None, archive_version: str | None = None):
        self.mod = load_module()
        version = version or self.mod.VERSION
        self.mod.VERSION = version
        self.served = tmp / "served"
        self.served.mkdir()
        self.cache = tmp / "cache"
        self.dest = tmp / "dest"
        name = self.mod.archive_name("x64")
        top = name.removesuffix(".zip")
        digest = make_archive(self.served / name, top, archive_version or version)
        self.mod.ARCHIVES = {"x64": digest}
        self.mod.URL = self.served.as_uri() + "/{name}"

    def run(self) -> int:
        stderr = io.StringIO()
        old = sys.stderr
        sys.stderr = stderr
        try:
            code = self.mod.main(
                ["--arch", "x64", "--dest", str(self.dest), "--cache-dir", str(self.cache)]
            )
        finally:
            sys.stderr = old
        self.stderr = stderr.getvalue()
        return code


def check(condition: bool, message: str) -> None:
    if not condition:
        raise AssertionError(message)


def test_provisions_the_dll_and_its_license_files() -> None:
    with tempfile.TemporaryDirectory() as tmp:
        fx = Fixture(Path(tmp))
        check(fx.run() == 0, f"provisioning failed: {fx.stderr}")
        names = sorted(p.name for p in fx.dest.iterdir())
        check(
            names == ["onnxruntime-LICENSE.txt", "onnxruntime-ThirdPartyNotices.txt", "onnxruntime.dll"],
            f"unexpected files: {names}",
        )
        check((fx.dest / "onnxruntime.dll").read_bytes().startswith(b"MZ fake"), "wrong DLL content")


def test_a_wrong_digest_is_refused_and_not_cached() -> None:
    with tempfile.TemporaryDirectory() as tmp:
        fx = Fixture(Path(tmp))
        fx.mod.ARCHIVES = {"x64": "0" * 64}
        check(fx.run() != 0, "accepted an archive whose sha256 does not match the pin")
        check("does not match" in fx.stderr, f"error does not explain the mismatch: {fx.stderr}")
        check(not fx.dest.exists() or not any(fx.dest.iterdir()), "wrote files from a rejected archive")
        cached = list(fx.cache.glob("*.zip"))
        check(not cached, f"a rejected download became the cached copy: {cached}")


def test_a_wrong_version_number_is_refused() -> None:
    with tempfile.TemporaryDirectory() as tmp:
        fx = Fixture(Path(tmp), archive_version="1.23.0")
        check(fx.run() != 0, "accepted an archive for a different ONNX Runtime version")
        check("1.23.0" in fx.stderr, f"error does not name the version found: {fx.stderr}")


def test_a_corrupted_cache_is_replaced() -> None:
    with tempfile.TemporaryDirectory() as tmp:
        fx = Fixture(Path(tmp))
        check(fx.run() == 0, f"first provisioning failed: {fx.stderr}")
        cached = fx.cache / fx.mod.archive_name("x64")
        cached.write_bytes(cached.read_bytes() + b"tampered")
        check(fx.run() == 0, f"provisioning over a corrupted cache failed: {fx.stderr}")
        digest = hashlib.sha256(cached.read_bytes()).hexdigest()
        check(digest == fx.mod.ARCHIVES["x64"], "the corrupted cached archive was kept")


TESTS = [
    test_provisions_the_dll_and_its_license_files,
    test_a_wrong_digest_is_refused_and_not_cached,
    test_a_wrong_version_number_is_refused,
    test_a_corrupted_cache_is_replaced,
]


def main() -> int:
    failures = 0
    for test in TESTS:
        try:
            test()
        except AssertionError as error:
            failures += 1
            print(f"FAIL {test.__name__}: {error}", file=sys.stderr)
    if failures:
        return 1
    print(f"provision-onnxruntime-windows: {len(TESTS)} behaviours hold")
    return 0


if __name__ == "__main__":
    sys.exit(main())
