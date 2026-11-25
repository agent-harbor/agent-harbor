#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""scripts/check-windows-update-metadata.py: the update metadata hashes the bytes shipped.

The check is generic over the metadata formats beside the installers:
SHA256SUMS (channel 3 and the MSI updater, MSI1 (b)) and electron-builder's
latest.yml and .blockmap (NSIS, while it is still built).

electron-builder writes `latest.yml` (sha512 and size of the NSIS installer)
and `<installer>.blockmap` (a gzip'd JSON list of content-defined chunks, each
with a BLAKE2b-144 checksum) while it builds. Anything that changes the
installer afterwards, such as the post-build Authenticode pass the release
used to run, leaves both describing bytes that are never published, and
electron-updater then refuses the download ("sha512 checksum mismatch").
Decision MSI4 (a) of bpp-msi-only-question.md (Zahary Karadjov, 2026-11-25)
moves signing inside electron-builder and adds this check, which fails the
job when either file does not cover the bytes on disk
(specs/Packaging.md § "Code Signing";
issues/2026-11-25-the-windows-release-signs-its-installers-after-electron-builder-packs-them-so-every-binary-inside-is-unsigned.org).

The cases run the real script on a release directory laid out as
electron-builder 26.18.1 writes it for `--win nsis msi`. The installer is a
fixture of random bytes, not a real NSIS installer: only its bytes reach the
code under test, and a real one exists only after a multi-hour Windows build.
The blockmap fixture is built here by the same rule electron-builder uses
(app-builder-lib 26.18.1 `out/targets/blockmap/blockmap.js`: gzip'd
`{"version": "2", "files": [{"name": "file", "offset": 0, "checksums",
"sizes"}]}`, checksum = base64 of BLAKE2b with an 18-byte digest), with chunk
boundaries of our choosing; the check does not depend on where the chunker
cuts. `real_blockmap_is_accepted` builds one with electron-builder's own
`buildBlockMap` where app-builder-lib is installed (the repository root's
`node_modules`, or `AH_APP_BUILDER_LIB_DIR`), and is skipped elsewhere.
"""

from __future__ import annotations

import base64
import gzip
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[1]
SCRIPT = ROOT / "scripts/check-windows-update-metadata.py"
VERSION = "0.7.0"
# electron-builder's names: the file on disk has spaces, latest.yml names the
# "safe" artifact name, with dashes (NsisTarget, `safeArtifactName`).
INSTALLER = f"Agent Harbor Setup {VERSION}.exe"
INSTALLER_URL = f"Agent-Harbor-Setup-{VERSION}.exe"
MSI = f"Agent Harbor {VERSION}.msi"


def sha512_b64(data: bytes) -> str:
    return base64.b64encode(hashlib.sha512(data).digest()).decode()


def blockmap_bytes(data: bytes, sizes: list[int] | None = None) -> bytes:
    """A blockmap of `data` cut at `sizes` (default: 4 KiB chunks)."""
    if sizes is None:
        sizes = [min(4096, len(data) - o) for o in range(0, len(data), 4096)]
    assert sum(sizes) == len(data)
    checksums, offset = [], 0
    for size in sizes:
        digest = hashlib.blake2b(data[offset : offset + size], digest_size=18).digest()
        checksums.append(base64.b64encode(digest).decode())
        offset += size
    doc = {"version": "2", "files": [{"name": "file", "offset": 0, "checksums": checksums, "sizes": sizes}]}
    return gzip.compress(json.dumps(doc).encode())


def latest_yml(data: bytes, url: str = INSTALLER_URL, *, path: str | None = None, sha512: str | None = None, size: int | None = None) -> str:
    """latest.yml as electron-builder 26.18.1 serialises it for an NSIS target."""
    digest = sha512_b64(data)
    return (
        f"version: {VERSION}\n"
        "files:\n"
        f"  - url: {url}\n"
        f"    sha512: {sha512 or digest}\n"
        f"    size: {len(data) if size is None else size}\n"
        f"path: {path or url}\n"
        f"sha512: {digest}\n"
        "isAdminRightsRequired: true\n"
        "releaseDate: '2026-11-25T10:00:00.000Z'\n"
    )


class CheckWindowsUpdateMetadata(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = Path(tempfile.mkdtemp(prefix="ah-update-metadata-"))
        self.addCleanup(shutil.rmtree, self.tmp)
        self.release = self.tmp / "release" / VERSION
        self.release.mkdir(parents=True)
        self.data = os.urandom(150_000)

    def write_release(self, *, yml: str | None = None, blockmap: bytes | None = None) -> None:
        (self.release / INSTALLER).write_bytes(self.data)
        (self.release / MSI).write_bytes(b"msi")
        (self.release / "latest.yml").write_text(yml if yml is not None else latest_yml(self.data))
        (self.release / f"{INSTALLER}.blockmap").write_bytes(blockmap if blockmap is not None else blockmap_bytes(self.data))
        # The unpacked app beside them is not update metadata.
        (self.release / "win-unpacked").mkdir()
        (self.release / "win-unpacked" / "Agent Harbor.exe").write_bytes(b"MZ")

    def run_check(self, *args: str) -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            [sys.executable, "-I", str(SCRIPT), *args],
            capture_output=True,
            text=True,
            check=False,
        )

    def check(self) -> subprocess.CompletedProcess[str]:
        return self.run_check("--release-dir", str(self.release))

    def assert_fails(self, result: subprocess.CompletedProcess[str], *needles: str) -> None:
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        for needle in needles:
            self.assertIn(needle, result.stdout + result.stderr)

    def test_metadata_that_covers_the_installer_passes(self) -> None:
        self.write_release()
        result = self.check()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn(INSTALLER, result.stdout)

    def test_an_installer_changed_after_the_build_fails_both_files(self) -> None:
        # The post-build signing order: the metadata was written, then the
        # installer gained a signature.
        self.write_release()
        with open(self.release / INSTALLER, "ab") as f:
            f.write(b"\x30\x82 authenticode")
        result = self.check()
        self.assert_fails(result, "latest.yml", "sha512", "size", f"{INSTALLER}.blockmap")

    def test_a_same_size_change_fails_on_the_hash(self) -> None:
        self.write_release()
        changed = bytearray(self.data)
        changed[70_000] ^= 0xFF
        (self.release / INSTALLER).write_bytes(bytes(changed))
        result = self.check()
        self.assert_fails(result, "sha512", "blockmap")
        self.assertNotIn("size ", result.stdout)

    def test_a_wrong_sha512_in_latest_yml_fails(self) -> None:
        self.write_release(yml=latest_yml(self.data, sha512=sha512_b64(b"other")))
        self.assert_fails(self.check(), "latest.yml", "sha512")

    def test_a_wrong_size_in_latest_yml_fails(self) -> None:
        self.write_release(yml=latest_yml(self.data, size=len(self.data) + 1))
        self.assert_fails(self.check(), "latest.yml", "size")

    def test_a_top_level_path_that_differs_from_the_file_entry_fails(self) -> None:
        self.write_release(yml=latest_yml(self.data, path="Agent-Harbor-Setup-0.6.0.exe"))
        self.assert_fails(self.check(), "path")

    def test_latest_yml_naming_a_missing_installer_fails(self) -> None:
        self.write_release()
        (self.release / INSTALLER).unlink()
        (self.release / f"{INSTALLER}.blockmap").unlink()
        self.assert_fails(self.check(), INSTALLER_URL, "not found")

    def test_a_blockmap_that_misses_bytes_fails(self) -> None:
        self.write_release(blockmap=blockmap_bytes(self.data[:-10], None))
        self.assert_fails(self.check(), "blockmap")

    def test_a_blockmap_with_a_wrong_chunk_checksum_fails(self) -> None:
        other = bytearray(self.data)
        other[5] ^= 1
        self.write_release(blockmap=blockmap_bytes(bytes(other)))
        self.assert_fails(self.check(), "blockmap", "chunk 0")

    def test_chunk_boundaries_do_not_matter(self) -> None:
        sizes = [1, 9_999, 40_000, len(self.data) - 50_000]
        self.write_release(blockmap=blockmap_bytes(self.data, sizes))
        self.assertEqual(self.check().returncode, 0)

    def test_a_blockmap_without_its_installer_fails(self) -> None:
        self.write_release()
        (self.release / "Other Setup 1.0.0.exe.blockmap").write_bytes(blockmap_bytes(b"x"))
        self.assert_fails(self.check(), "Other Setup 1.0.0.exe")

    def test_a_blockmap_that_is_not_gzip_json_fails(self) -> None:
        self.write_release(blockmap=b"not gzip")
        self.assert_fails(self.check(), "blockmap")

    def test_a_blockmap_of_another_version_fails(self) -> None:
        doc = json.loads(gzip.decompress(blockmap_bytes(self.data)))
        doc["version"] = "1"
        self.write_release(blockmap=gzip.compress(json.dumps(doc).encode()))
        self.assert_fails(self.check(), "version")

    def test_an_unparseable_latest_yml_fails(self) -> None:
        self.write_release(yml="version: [0.7.0\nfiles: {\n")
        self.assert_fails(self.check(), "latest.yml")

    def test_latest_yml_with_no_file_entry_fails(self) -> None:
        self.write_release(yml=f"version: {VERSION}\npath: {INSTALLER_URL}\nsha512: {sha512_b64(self.data)}\n")
        self.assert_fails(self.check(), "files")

    def write_sums(self, text: str) -> None:
        (self.release / MSI).write_bytes(b"signed msi bytes")
        (self.release / "SHA256SUMS").write_text(text)

    def test_sha256sums_that_match_pass(self) -> None:
        # The MSI channel's metadata (MSI1 (b)): sha256sum format.
        digest = hashlib.sha256(b"signed msi bytes").hexdigest()
        self.write_sums(f"{digest}  {MSI}\n")
        result = self.check()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("SHA256SUMS", result.stdout)

    def test_sha256sums_of_an_msi_changed_afterwards_fail(self) -> None:
        digest = hashlib.sha256(b"signed msi bytes").hexdigest()
        self.write_sums(f"{digest}  {MSI}\n")
        (self.release / MSI).write_bytes(b"signed msi bytes, re-signed")
        self.assert_fails(self.check(), "SHA256SUMS", MSI, "sha256")

    def test_sha256sums_naming_a_missing_or_outside_file_fail(self) -> None:
        digest = hashlib.sha256(b"x").hexdigest()
        self.write_sums(f"{digest}  absent.msi\n{digest}  ../escape.msi\n")
        self.assert_fails(self.check(), "absent.msi", "../escape.msi", "not found")

    def test_a_malformed_sha256sums_fails(self) -> None:
        self.write_sums("not a checksum line\n")
        self.assert_fails(self.check(), "SHA256SUMS", "line 1")

    def test_no_update_metadata_is_nothing_to_check(self) -> None:
        # Today's MSI-only release directories: nothing to compare, and the
        # job must not fail for it ("when those files exist").
        (self.release / MSI).write_bytes(b"msi")
        result = self.check()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("no update metadata", result.stdout)

    def test_a_missing_release_directory_is_an_error(self) -> None:
        result = self.run_check("--release-dir", str(self.tmp / "absent"))
        self.assertEqual(result.returncode, 2, result.stdout + result.stderr)

    def test_the_default_directory_is_the_package_version(self) -> None:
        app = self.tmp / "electron-app"
        (app / "release").mkdir(parents=True)
        (app / "package.json").write_text(json.dumps({"version": VERSION}))
        self.release.rename(app / "release" / VERSION)
        self.release = app / "release" / VERSION
        self.write_release()
        with open(self.release / INSTALLER, "ab") as f:
            f.write(b"late")
        self.assert_fails(self.run_check("--electron-app", str(app)), "sha512")

    def test_real_blockmap_is_accepted(self) -> None:
        lib = Path(os.environ.get("AH_APP_BUILDER_LIB_DIR", ROOT / "node_modules/app-builder-lib"))
        module = lib / "out/targets/blockmap/blockmap.js"
        if not module.is_file() or shutil.which("node") is None:
            self.skipTest(f"electron-builder's blockmap module is not installed at {module}")
        (self.release / INSTALLER).write_bytes(self.data)
        out = self.release / f"{INSTALLER}.blockmap"
        script = (
            "const { buildBlockMap } = require(process.argv[1]);"
            "buildBlockMap(process.argv[2], 'gzip', process.argv[3])"
            ".then(r => process.stdout.write(JSON.stringify(r)));"
        )
        built = subprocess.run(
            ["node", "-e", script, str(module), str(self.release / INSTALLER), str(out)],
            capture_output=True, text=True, check=True,
        )
        info = json.loads(built.stdout)
        self.assertEqual(info["sha512"], sha512_b64(self.data))
        (self.release / "latest.yml").write_text(latest_yml(self.data))
        result = self.check()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        with open(self.release / INSTALLER, "ab") as f:
            f.write(b"signature")
        self.assert_fails(self.check(), "blockmap")


if __name__ == "__main__":
    unittest.main()
