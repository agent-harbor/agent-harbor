#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Behaviour of scripts/provision-onnxruntime-windows.py.

The script places Microsoft's onnxruntime.dll beside the Windows ah.exe, which
loads it at run time. It takes the DLL from the Microsoft.ML.OnnxRuntime NuGet
package. These tests drive the real script against packages crafted here and
served from `file://` URLs, so they need no network.

Mock justification: the only substitution is the download location (the
module's URL template) and the pinned digest, so a test can serve a small
package it controls. A real download is 125 MB per run and could not exercise
the failure paths (a wrong digest, a wrong version, a DLL for another
architecture, a corrupted cache) on demand. Hashing, version checks,
extraction, caching and file layout are the script's own code, run unchanged.
"""

from __future__ import annotations

import hashlib
import importlib.util
import io
from pathlib import Path
import struct
import sys
import tempfile
import zipfile

ROOT = Path(__file__).resolve().parents[1]
SCRIPT = ROOT / "scripts" / "provision-onnxruntime-windows.py"

# PE machine types (IMAGE_FILE_HEADER.Machine):
# https://learn.microsoft.com/en-us/windows/win32/debug/pe-format#machine-types
MACHINE = {"x64": 0x8664, "arm64": 0xAA64}


def load_module():
    spec = importlib.util.spec_from_file_location("provision_ort", SCRIPT)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def fake_dll(machine: int, file_version: tuple[int, int, int, int] | None) -> bytes:
    """A DLL-shaped blob: a DOS header whose e_lfanew points at a PE header
    with `machine`, then a VS_FIXEDFILEINFO carrying `file_version`, the way
    the version resource stores it (dwSignature 0xFEEF04BD, dwStrucVersion,
    dwFileVersionMS, dwFileVersionLS)."""
    pe_offset = 0x80
    head = bytearray(pe_offset)
    head[0:2] = b"MZ"
    struct.pack_into("<I", head, 0x3C, pe_offset)
    body = b"PE\0\0" + struct.pack("<H", machine) + b"\0" * 64
    if file_version is not None:
        major, minor, build, revision = file_version
        body += struct.pack(
            "<4I", 0xFEEF04BD, 0x00010000, (major << 16) | minor, (build << 16) | revision
        )
    return bytes(head) + body


def nuspec(package_id: str, version: str) -> str:
    return (
        '<?xml version="1.0" encoding="utf-8"?>\n'
        '<package xmlns="http://schemas.microsoft.com/packaging/2013/05/nuspec.xsd">\n'
        f"  <metadata>\n    <id>{package_id}</id>\n    <version>{version}</version>\n"
        "  </metadata>\n</package>\n"
    )


def make_package(
    path: Path,
    package_id: str,
    version: str,
    api_level: int,
    dll_version: tuple[int, int, int, int] | None,
    machines: dict[str, int] | None = None,
) -> str:
    """Write a NuGet-shaped package; return its sha256."""
    machines = machines or MACHINE
    with zipfile.ZipFile(path, "w") as zf:
        zf.writestr(f"{package_id}.nuspec", nuspec(package_id, version))
        zf.writestr(
            "build/native/include/onnxruntime_c_api.h",
            # Microsoft's header has CRLF line endings.
            f"#pragma once\r\n#define ORT_API_VERSION {api_level}\r\n",
        )
        for arch, machine in machines.items():
            zf.writestr(f"runtimes/win-{arch}/native/onnxruntime.dll", fake_dll(machine, dll_version))
        zf.writestr("runtimes/linux-x64/native/libonnxruntime.so", b"\x7fELF")
        zf.writestr("LICENSE", "MIT License\n")
        zf.writestr("ThirdPartyNotices.txt", "notices\n")
    return hashlib.sha256(path.read_bytes()).hexdigest()


class Fixture:
    def __init__(
        self,
        tmp: Path,
        version: str | None = None,
        api_level: int | None = None,
        dll_version: tuple[int, int, int, int] | None | str = "default",
        machines: dict[str, int] | None = None,
    ):
        self.mod = load_module()
        self.served = tmp / "served"
        self.served.mkdir()
        self.cache = tmp / "cache"
        self.dest = tmp / "dest"
        major, minor, _patch = (int(part) for part in self.mod.VERSION.split("."))
        if dll_version == "default":
            # Microsoft's DLL carries major.minor and a build date (1.24.26.218), not the patch.
            dll_version = (major, minor, 26, 218)
        self.digest = make_package(
            self.served / self.mod.package_file_name(),
            self.mod.PACKAGE_ID,
            version or self.mod.VERSION,
            self.mod.ORT_API_VERSION if api_level is None else api_level,
            dll_version,
            machines,
        )
        self.mod.PACKAGE_SHA256 = self.digest
        self.mod.URL = self.served.as_uri() + "/{name}"

    def run(self, arch: str = "x64") -> int:
        stderr = io.StringIO()
        old = sys.stderr
        sys.stderr = stderr
        try:
            code = self.mod.main(
                ["--arch", arch, "--dest", str(self.dest), "--cache-dir", str(self.cache)]
            )
        finally:
            sys.stderr = old
        self.stderr = stderr.getvalue()
        return code


def check(condition: bool, message: str) -> None:
    if not condition:
        raise AssertionError(message)


def test_the_package_comes_from_nuget_not_the_retired_github_release() -> None:
    mod = load_module()
    url = mod.package_url()
    check(
        url
        == f"https://api.nuget.org/v3-flatcontainer/microsoft.ml.onnxruntime/{mod.VERSION}/"
        f"microsoft.ml.onnxruntime.{mod.VERSION}.nupkg",
        f"not the NuGet flat-container URL of the pinned version: {url}",
    )
    check("github.com" not in SCRIPT.read_text(), "the script still names a github.com download")
    check(len(mod.PACKAGE_SHA256) == 64 and int(mod.PACKAGE_SHA256, 16) >= 0, "no sha256 pin")
    check(sorted(mod.RUNTIMES) == ["arm64", "x64"], f"unexpected architectures: {sorted(mod.RUNTIMES)}")


def test_provisions_the_dll_and_its_license_files() -> None:
    for arch in ("x64", "arm64"):
        with tempfile.TemporaryDirectory() as tmp:
            fx = Fixture(Path(tmp))
            check(fx.run(arch) == 0, f"{arch}: provisioning failed: {fx.stderr}")
            names = sorted(p.name for p in fx.dest.iterdir())
            check(
                names == ["onnxruntime-LICENSE.txt", "onnxruntime-ThirdPartyNotices.txt", "onnxruntime.dll"],
                f"{arch}: unexpected files: {names}",
            )
            dll = (fx.dest / "onnxruntime.dll").read_bytes()
            check(dll == fake_dll(MACHINE[arch], (1, 24, 26, 218)), f"{arch}: not the {arch} DLL")


def test_a_wrong_digest_is_refused_and_not_cached() -> None:
    with tempfile.TemporaryDirectory() as tmp:
        fx = Fixture(Path(tmp))
        fx.mod.PACKAGE_SHA256 = "0" * 64
        check(fx.run() != 0, "accepted a package whose sha256 does not match the pin")
        check("does not match" in fx.stderr, f"error does not explain the mismatch: {fx.stderr}")
        check(not fx.dest.exists() or not any(fx.dest.iterdir()), "wrote files from a rejected package")
        cached = list(fx.cache.glob("*.nupkg"))
        check(not cached, f"a rejected download became the cached copy: {cached}")


def test_a_wrong_package_version_is_refused() -> None:
    with tempfile.TemporaryDirectory() as tmp:
        fx = Fixture(Path(tmp), version="1.23.0")
        check(fx.run() != 0, "accepted a package for a different ONNX Runtime version")
        check("1.23.0" in fx.stderr, f"error does not name the version found: {fx.stderr}")


def test_a_dll_of_another_version_is_refused() -> None:
    with tempfile.TemporaryDirectory() as tmp:
        fx = Fixture(Path(tmp), dll_version=(1, 23, 25, 101))
        check(fx.run() != 0, "accepted a DLL whose file version is not the pinned release")
        check("1.23" in fx.stderr, f"error does not name the DLL version found: {fx.stderr}")
        check(not fx.dest.exists() or not any(fx.dest.iterdir()), "wrote files from a rejected package")


def test_a_dll_without_a_version_resource_is_refused() -> None:
    with tempfile.TemporaryDirectory() as tmp:
        fx = Fixture(Path(tmp), dll_version=None)
        check(fx.run() != 0, "accepted a DLL with no version resource")
        check("version" in fx.stderr, f"error does not explain the missing version: {fx.stderr}")


def test_a_dll_for_another_architecture_is_refused() -> None:
    with tempfile.TemporaryDirectory() as tmp:
        fx = Fixture(Path(tmp), machines={"x64": MACHINE["arm64"], "arm64": MACHINE["arm64"]})
        check(fx.run("x64") != 0, "accepted an arm64 DLL for x64")
        check("machine" in fx.stderr, f"error does not name the machine mismatch: {fx.stderr}")


def test_an_api_level_below_ort_is_refused() -> None:
    with tempfile.TemporaryDirectory() as tmp:
        fx = Fixture(Path(tmp), api_level=23)
        check(fx.run() != 0, "accepted a package whose ORT_API_VERSION is below what ort needs")
        check("ORT_API_VERSION 23" in fx.stderr, f"error does not name the API level: {fx.stderr}")


def test_a_corrupted_cache_is_replaced() -> None:
    with tempfile.TemporaryDirectory() as tmp:
        fx = Fixture(Path(tmp))
        check(fx.run() == 0, f"first provisioning failed: {fx.stderr}")
        cached = fx.cache / fx.mod.package_file_name()
        cached.write_bytes(cached.read_bytes() + b"tampered")
        check(fx.run() == 0, f"provisioning over a corrupted cache failed: {fx.stderr}")
        digest = hashlib.sha256(cached.read_bytes()).hexdigest()
        check(digest == fx.mod.PACKAGE_SHA256, "the corrupted cached package was kept")


TESTS = [
    test_the_package_comes_from_nuget_not_the_retired_github_release,
    test_provisions_the_dll_and_its_license_files,
    test_a_wrong_digest_is_refused_and_not_cached,
    test_a_wrong_package_version_is_refused,
    test_a_dll_of_another_version_is_refused,
    test_a_dll_without_a_version_resource_is_refused,
    test_a_dll_for_another_architecture_is_refused,
    test_an_api_level_below_ort_is_refused,
    test_a_corrupted_cache_is_replaced,
]


def main() -> int:
    failures = 0
    for test in TESTS:
        try:
            test()
        except Exception as error:  # noqa: BLE001 - report every failing behaviour
            failures += 1
            print(f"FAIL {test.__name__}: {type(error).__name__}: {error}", file=sys.stderr)
    if failures:
        return 1
    print(f"provision-onnxruntime-windows: {len(TESTS)} behaviours hold")
    return 0


if __name__ == "__main__":
    sys.exit(main())
