#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""The Alpine repository's RSA keys and signatures (scripts/apk_keys.py).

specs/Packaging.md § "Signed Arch and Alpine repositories" (approved
2026-12-11 by ZK), following metacraft-dev-guidelines
policies/package-repository-keys.md § 4.2:

- packaging/keys/apk/ holds `<keyname>.rsa.pub` PEM public keys of 4096-bit
  RSA keys (and its README); no production key is minted yet, so it holds
  none, and every consumer must then refuse rather than sign unsigned;
- the install script pins each key file's SHA-256;
- the release signs only with a key whose public half is in the directory;
- indexes and packages are signed with RSA and SHA-256 (`.SIGN.RSA256.`),
  never SHA-1: nFPM's apk packager signs with `.SIGN.RSA.` (SHA-1), and that
  signature is replaced;
- a file is refused when it is unsigned, signed only with SHA-1, signed by a
  key outside the directory, or altered after signing.

The signatures are checked against `openssl dgst -verify` here, and, with
AH_APK_KEYS_CONTAINER_TEST=1 and docker, against the real apk 2
(alpine:3.19) and apk 3 (alpine:latest): `apk verify` accepts a package
signed here with the key in /etc/apk/keys and refuses the unsigned nFPM
package, and `apk update` reads an index signed here (the package then
installs) and reports the unsigned one, and the signed one without the key,
as UNTRUSTED (the package then does not install). (apk still accepts a
SHA-1 `.SIGN.RSA.` signature; the guideline forbids making one, which the
static cases check.) The containers have no network and are removed by
their IDs.

No mocks: the RSA keys are throwaway keys generated with openssl at test
time (no private key is committed), and the packages are real nFPM packages.
"""

from __future__ import annotations

import gzip
import hashlib
import io
import os
import shutil
import subprocess
import sys
import tarfile
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
SCRIPT = ROOT / "scripts/apk_keys.py"
sys.path.insert(0, str(ROOT / "scripts"))
sys.path.insert(0, str(ROOT / "tests/lib"))
import apk_keys  # noqa: E402

KEYNAME = "agent-harbor-test@test.invalid-6761a3b0"


def openssl(*args: str) -> bytes:
    return subprocess.run(["openssl", *args], capture_output=True, check=True).stdout


def new_rsa_key(directory: Path, name: str, bits: int = 4096) -> tuple[Path, Path]:
    """A throwaway RSA key: (private key PEM, public key PEM named <name>.rsa.pub)."""
    private, public = directory / f"{name}.rsa", directory / f"{name}.rsa.pub"
    openssl("genrsa", "-out", str(private), str(bits))
    openssl("rsa", "-in", str(private), "-pubout", "-out", str(public))
    return private, public


def index_archive(text: str) -> bytes:
    """An unsigned APKINDEX.tar.gz: one gzip member holding APKINDEX."""
    buffer = io.BytesIO()
    with tarfile.open(fileobj=buffer, mode="w:gz") as archive:
        data = text.encode()
        info = tarfile.TarInfo("APKINDEX")
        info.size = len(data)
        archive.addfile(info, io.BytesIO(data))
    return buffer.getvalue()


def nfpm_apk(work: Path, signing_key: Path | None = None, keyname: str = KEYNAME) -> Path:
    """A tiny real .apk built by nFPM; signed by nFPM's own signer when `signing_key` is given."""
    out = work / ("nfpm-signed" if signing_key else "nfpm-unsigned")
    out.mkdir(parents=True)
    (out / "f.txt").write_text("payload\n")
    signature = (f"apk:\n  signature:\n    key_file: {signing_key}\n    key_name: {keyname}.rsa.pub\n"
                 if signing_key else "")
    (out / "nfpm.yaml").write_text(
        "name: ah-sign-test\narch: all\nversion: 1.0.0\nrelease: 1\nmaintainer: 't <t@test.invalid>'\n"
        f"description: t\ncontents:\n  - src: {out}/f.txt\n    dst: /usr/share/ah-sign-test/f.txt\n{signature}")
    subprocess.run(["nfpm", "package", "--config", str(out / "nfpm.yaml"), "--packager", "apk", "--target",
                    f"{out}/"], capture_output=True, check=True)
    (package,) = out.glob("*.apk")
    return package


class ApkKeysTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        for tool in ("openssl", "nfpm"):
            if not shutil.which(tool):
                raise AssertionError(f"{tool} is not on PATH: run inside the dev shell")
        cls.work = Path(tempfile.mkdtemp(prefix="apk-keys-"))
        cls.keys = cls.work / "keys"
        cls.keys.mkdir()
        cls.private, cls.public = new_rsa_key(cls.keys, KEYNAME)
        # The private key does not belong in the keys directory.
        cls.private = cls.private.rename(cls.work / cls.private.name)
        cls.outsider_dir = cls.work / "outsider"
        cls.outsider_dir.mkdir()
        cls.outsider, _ = new_rsa_key(cls.outsider_dir, "outsider@test.invalid-1")
        (cls.keys / "README.md").write_text("the test keys\n")

    @classmethod
    def tearDownClass(cls) -> None:
        shutil.rmtree(cls.work, ignore_errors=True)

    def cli(self, *args: str) -> subprocess.CompletedProcess[str]:
        return subprocess.run([sys.executable, "-I", str(SCRIPT), *args], capture_output=True, text=True)

    def keys_dir(self, label: str, files: dict[str, bytes]) -> Path:
        directory = self.work / f"keys-{label}"
        directory.mkdir()
        for name, content in files.items():
            (directory / name).write_bytes(content)
        return directory

    def test_the_committed_directory_holds_no_key_yet(self) -> None:
        # No production key is minted: the directory holds only its README,
        # and the pinned list built from it is empty.
        committed = ROOT / "packaging/keys/apk"
        self.assertEqual(sorted(path.name for path in committed.iterdir()), ["README.md"])
        self.assertEqual(apk_keys.load_keys(committed), [])
        result = self.cli("pins", str(committed))
        self.assertEqual((result.returncode, result.stdout), (0, ""), result.stderr)

    def test_pins_are_the_files_sha256(self) -> None:
        result = self.cli("pins", str(self.keys))
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout, f"{KEYNAME}.rsa.pub {hashlib.sha256(self.public.read_bytes()).hexdigest()}\n")
        self.assertEqual(self.cli("names", str(self.keys)).stdout, f"{KEYNAME}.rsa.pub\n")

    def test_key_refusals(self) -> None:
        small = self.work / "small"
        small.mkdir()
        _, small_public = new_rsa_key(small, "small", bits=2048)
        ed25519 = self.work / "ed25519.pem"
        openssl("genpkey", "-algorithm", "ed25519", "-out", str(ed25519))
        ed25519_public = openssl("pkey", "-in", str(ed25519), "-pubout")
        good = self.public.read_bytes()
        cases = {
            "2048-bit": ({"small.rsa.pub": small_public.read_bytes()}, "4096"),
            "not-rsa": ({"ed.rsa.pub": ed25519_public}, "not an RSA key"),
            "private-key": ({"leak.rsa.pub": self.private.read_bytes()}, "PEM"),
            "wrong-suffix": ({f"{KEYNAME}.pub": good}, "holds only"),
            "other-file": ({f"{KEYNAME}.rsa.pub": good, "notes.txt": b"x\n"}, "notes.txt"),
            "bad-name": ({"../x.rsa.pub".replace("/", "_").replace("..", "-x"): good}, "not a key name"),
            "garbage": ({"g.rsa.pub": b"-----BEGIN PUBLIC KEY-----\n!!!\n-----END PUBLIC KEY-----\n"}, "base64"),
        }
        for label, (files, message) in cases.items():
            with self.subTest(label=label):
                directory = self.keys_dir(label, files)
                with self.assertRaises(apk_keys.ApkKeyError) as raised:
                    apk_keys.load_keys(directory)
                self.assertIn(message, str(raised.exception))
                result = self.cli("pins", str(directory))
                self.assertEqual(result.returncode, 1)
                self.assertEqual(result.stdout, "")

    def test_require_signing_key(self) -> None:
        self.assertEqual(self.cli("require-signing-key", str(self.keys), KEYNAME, str(self.private)).returncode, 0)
        # A name that is not in the directory.
        refused = self.cli("require-signing-key", str(self.keys), "other@test.invalid-2", str(self.private))
        self.assertEqual(refused.returncode, 1)
        self.assertIn("is not a key in", refused.stderr)
        # The right name with another private key.
        refused = self.cli("require-signing-key", str(self.keys), KEYNAME, str(self.outsider))
        self.assertEqual(refused.returncode, 1)
        self.assertIn("not the key of", refused.stderr)
        # An empty directory (packaging/keys/apk today) names the remedy.
        empty = self.keys_dir("require-empty", {"README.md": b"x\n"})
        refused = self.cli("require-signing-key", str(empty), KEYNAME, str(self.private))
        self.assertEqual(refused.returncode, 1)
        self.assertIn("holds no key", refused.stderr)

    def test_an_index_is_signed_with_rsa256_and_verifies(self) -> None:
        index = self.work / "APKINDEX.tar.gz"
        unsigned = index_archive("P:ah-sign-test\nV:1.0.0-r1\n\n")
        index.write_bytes(unsigned)
        self.assertEqual(self.cli("sign", "index", str(self.private), KEYNAME, str(index)).returncode, 0)
        signed = index.read_bytes()
        segment, member, rest = apk_keys.split(signed)
        self.assertEqual([name for name, _ in apk_keys.tar_entries(segment)],
                         [f".SIGN.RSA256.{KEYNAME}.rsa.pub"])
        self.assertEqual((member, rest), (unsigned, b""), "the index itself is unchanged")
        # The signature is openssl's RSA/SHA-256 over the index member.
        signature = self.work / "index.sig"
        signature.write_bytes(apk_keys.tar_entries(segment)[0][1])
        check = subprocess.run(["openssl", "dgst", "-sha256", "-verify", str(self.public), "-signature",
                                str(signature)], input=unsigned, capture_output=True)
        self.assertEqual(check.returncode, 0, check.stderr)
        result = self.cli("verify", str(self.keys), str(index))
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn(f"signed by {KEYNAME}.rsa.pub", result.stdout)
        # The signature segment is a cut tar (no end-of-archive blocks), so
        # the segments read as one tar stream, as apk reads them.
        with tarfile.open(fileobj=io.BytesIO(gzip.decompress(signed))) as archive:
            self.assertEqual(archive.getnames(), [f".SIGN.RSA256.{KEYNAME}.rsa.pub", "APKINDEX"])
        # Signing again replaces the signature instead of adding one.
        self.assertEqual(self.cli("sign", "index", str(self.private), KEYNAME, str(index)).returncode, 0)
        self.assertEqual(index.read_bytes(), signed, "deterministic, and one signature")

    def test_a_package_signed_by_nfpm_with_sha1_is_re_signed_with_rsa256(self) -> None:
        package = nfpm_apk(self.work / "resign", signing_key=self.private)
        # nFPM's own signature is the SHA-1 one: what the guideline rules out.
        segment, control, data = apk_keys.split(package.read_bytes())
        self.assertEqual([name for name, _ in apk_keys.tar_entries(segment)], [f".SIGN.RSA.{KEYNAME}.rsa.pub"])
        refused = self.cli("verify", str(self.keys), str(package))
        self.assertEqual(refused.returncode, 1)
        self.assertIn("not RSA256", refused.stderr)
        self.assertEqual(self.cli("sign", "package", str(self.private), KEYNAME, str(package)).returncode, 0)
        new_segment, new_control, new_data = apk_keys.split(package.read_bytes())
        self.assertEqual([name for name, _ in apk_keys.tar_entries(new_segment)],
                         [f".SIGN.RSA256.{KEYNAME}.rsa.pub"])
        self.assertEqual((new_control, new_data), (control, data), "only the signature segment changes")
        self.assertIn(".PKGINFO", apk_keys.tar_names(new_control))
        self.assertEqual(self.cli("verify", str(self.keys), str(package)).returncode, 0)

    def test_verify_refusals(self) -> None:
        unsigned = nfpm_apk(self.work / "refusals")
        cases = {}
        cases["unsigned"] = (unsigned.read_bytes(), "unsigned")
        by_outsider = apk_keys.sign_bytes(unsigned.read_bytes(), "package", self.outsider, "outsider@test.invalid-1")
        cases["outside key"] = (by_outsider, "no key of")
        # Signed by our key under our name, then the control segment altered.
        good = apk_keys.sign_bytes(unsigned.read_bytes(), "package", self.private, KEYNAME)
        segment, control, data = apk_keys.split(good)
        info = io.BytesIO()
        with tarfile.open(fileobj=info, mode="w:gz") as archive:
            text = b"pkgname = evil\n"
            entry = tarfile.TarInfo(".PKGINFO")
            entry.size = len(text)
            archive.addfile(entry, io.BytesIO(text))
        cases["altered control"] = (segment + info.getvalue() + data, "does not verify")
        # Signed by another key that claims our key's name.
        impostor = apk_keys.sign_bytes(unsigned.read_bytes(), "package", self.outsider, KEYNAME)
        cases["impostor"] = (impostor, "does not verify")
        for label, (content, message) in cases.items():
            with self.subTest(label=label):
                path = self.work / f"refused-{label.replace(' ', '-')}.apk"
                path.write_bytes(content)
                result = self.cli("verify", str(self.keys), str(path))
                self.assertEqual(result.returncode, 1, result.stdout)
                self.assertIn(message, result.stderr)
        # The vacuity guard: the untouched signed package verifies.
        path = self.work / "good.apk"
        path.write_bytes(good)
        self.assertEqual(self.cli("verify", str(self.keys), str(path)).returncode, 0)
        # And nothing verifies against a directory without a key.
        empty = self.keys_dir("verify-empty", {})
        self.assertEqual(self.cli("verify", str(empty), str(path)).returncode, 1)

    def test_sign_refuses_what_is_not_an_index_or_a_package(self) -> None:
        package = nfpm_apk(self.work / "kinds")
        index = self.work / "kinds-APKINDEX.tar.gz"
        index.write_bytes(index_archive("P:x\n\n"))
        self.assertEqual(self.cli("sign", "index", str(self.private), KEYNAME, str(package)).returncode, 1)
        self.assertEqual(self.cli("sign", "package", str(self.private), KEYNAME, str(index)).returncode, 1)
        self.assertEqual(self.cli("sign", "index", str(self.private), "../evil", str(index)).returncode, 1)


@unittest.skipUnless(os.environ.get("AH_APK_KEYS_CONTAINER_TEST") == "1",
                     "set AH_APK_KEYS_CONTAINER_TEST=1 (docker) to verify with the real apk 2 and apk 3")
class RealApkTest(unittest.TestCase):
    """apk itself accepts what apk_keys.py signs, and refuses the unsigned and SHA-1 forms."""

    IMAGES = ("alpine:3.19", "alpine:latest")

    @classmethod
    def setUpClass(cls) -> None:
        from nfpm_packages import Container  # noqa: F401  (tests/lib: the shared container helper)
        cls.Container = Container
        cls.work = Path(tempfile.mkdtemp(prefix="apk-keys-real-"))
        keys = cls.work / "keys"
        keys.mkdir()
        private, _ = new_rsa_key(keys, KEYNAME)
        private.rename(cls.work / private.name)
        private = cls.work / private.name
        files = cls.work / "files"
        files.mkdir()
        unsigned = nfpm_apk(cls.work / "u")
        shutil.copy(unsigned, files / "unsigned.apk")
        signed = files / "signed.apk"
        shutil.copy(unsigned, signed)
        apk_keys.sign_file(signed, "package", private, KEYNAME)
        # Two local repositories with the signed package: one index signed
        # here, one unsigned. `apk index` of the dev shell writes the index.
        for repo, sign in (("repo-signed", True), ("repo-unsigned", False)):
            directory = files / repo / "x86_64"
            directory.mkdir(parents=True)
            shutil.copy(signed, directory / "ah-sign-test-1.0.0-r1.apk")
            # --rewrite-arch: apk fetches <repo>/<package arch>/<file>, so a
            # noarch package is indexed as the directory's architecture, as
            # Alpine's own repositories do.
            subprocess.run(["apk", "index", "--keys-dir", str(keys), "--rewrite-arch", "x86_64", "-o",
                            str(directory / "APKINDEX.tar.gz"),
                            str(directory / "ah-sign-test-1.0.0-r1.apk")], capture_output=True, check=True)
            if sign:
                apk_keys.sign_file(directory / "APKINDEX.tar.gz", "index", private, KEYNAME)
        cls.mounts = {files: "/files", keys: "/keys"}

    @classmethod
    def tearDownClass(cls) -> None:
        shutil.rmtree(cls.work, ignore_errors=True)

    def test_apk_verify_and_update(self) -> None:
        for image in self.IMAGES:
            with self.subTest(image=image), self.Container(image, self.mounts) as container:
                container.sh(f"cp /keys/{KEYNAME}.rsa.pub /etc/apk/keys/")
                ok = container.sh("apk verify /files/signed.apk", check=False)
                self.assertEqual(ok.returncode, 0, ok.stdout + ok.stderr)
                refused = container.sh("apk verify /files/unsigned.apk", check=False)
                self.assertNotEqual(refused.returncode, 0, refused.stdout)
                update = container.sh("echo /files/repo-signed > /etc/apk/repositories && apk update", check=False)
                self.assertEqual(update.returncode, 0, update.stdout + update.stderr)
                self.assertNotIn("UNTRUSTED", update.stdout + update.stderr)
                installed = container.sh("apk add ah-sign-test && apk del ah-sign-test", check=False)
                self.assertEqual(installed.returncode, 0, installed.stdout + installed.stderr)
                # apk update ignores an untrusted index with a warning (and
                # may still exit 0); the package is then not installable.
                for setup in ("echo /files/repo-unsigned > /etc/apk/repositories",
                              f"rm /etc/apk/keys/{KEYNAME}.rsa.pub && echo /files/repo-signed > /etc/apk/repositories"):
                    update = container.sh(f"{setup} && apk update", check=False)
                    self.assertIn("UNTRUSTED", update.stdout + update.stderr, setup)
                    refused = container.sh("apk add ah-sign-test", check=False)
                    self.assertNotEqual(refused.returncode, 0, f"{setup}: {refused.stdout}")


if __name__ == "__main__":
    unittest.main()
