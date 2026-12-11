#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""The archive keyring built from packaging/keys/ (scripts/archive_keyring.py).

specs/Packaging.md § "The release key and its keyring package" (approved
2026-12-11 by ZK), following metacraft-dev-guidelines
policies/package-repository-keys.md rules 2, 5 and 7:

- packaging/keys/ holds the trusted public keys, one armoured file per key,
  named by the key's fingerprint (`<FINGERPRINT>.asc`). Its only key is
  infra's agenix-sealed release key, A5369D358049F91F16004FC3C50BA8F784E3AC24
  (infra `origin/live:keys/agent-harbor-release-signing-key.asc`);
- the keyring package, the served keyring and the install script's pinned
  list are all built from that directory: a binary keyring
  (agent-harbor-archive-keyring.pgp), the same keys armoured
  (agent-harbor-archive-keyring.asc), and the fingerprint list;
- the build is deterministic, so a release and a test build the same bytes
  from the same keys;
- the release refuses to sign with a key that is not among them;
- the Arch keyring package's files (§ "Signed Arch and Alpine repositories",
  approved 2026-12-11 by ZK; guideline § 4.1) are built from the same keys:
  agent-harbor.gpg (the binary keyring), agent-harbor-trusted (one
  `<FINGERPRINT>:4:` line per key) and agent-harbor-revoked (empty);
- the `apk/` subdirectory (the Alpine RSA keys, scripts/apk_keys.py) is the
  one entry of the directory that is not an OpenPGP key file.

What is checked against what: the script's own OpenPGP reading (fingerprints
computed from the key packets, RFC 9580 § 5.5.4) against the real GnuPG
(`gpg --show-keys`), and the built keyring against the real `gpgv`, the
verifier apt uses for `signed-by=` keyrings, on a signature made by a
throwaway key in the keyring and one made by a key outside it. Every refusal
the directory's rules exist for (a misnamed file, a file of two keys, a file
that is not an armoured key, an empty directory, a damaged armour checksum)
is put into a directory and must fail.

No mocks: the keys are throwaway keys generated in a temporary GNUPGHOME at
test time (no private key is committed); the committed key is read as it is.
"""

from __future__ import annotations

import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
SCRIPT = ROOT / "scripts/archive_keyring.py"
sys.path.insert(0, str(ROOT / "scripts"))
sys.path.insert(0, str(ROOT / "tests/lib"))
import archive_keyring  # noqa: E402
from gnupg_tools import tool  # noqa: E402

RELEASE_KEY = "A5369D358049F91F16004FC3C50BA8F784E3AC24"


class Gpg:
    """A throwaway GnuPG home: keys made here never leave the test's directory."""

    def __init__(self, home: Path):
        self.home = home
        home.mkdir(mode=0o700, parents=True)

    def run(self, *args: str, input_: bytes | None = None, check: bool = True) -> subprocess.CompletedProcess[bytes]:
        result = subprocess.run([tool("gpg"), "--homedir", str(self.home), "--batch", "--quiet", *args], input=input_,
                                capture_output=True)
        if check and result.returncode:
            raise AssertionError(f"gpg {' '.join(args)}: {result.stderr.decode()}")
        return result

    def new_key(self, name: str) -> str:
        self.run("--passphrase", "", "--quick-gen-key", f"{name} <{name}@test.invalid>", "ed25519", "sign", "1d")
        listing = self.run("--with-colons", "--list-keys", f"{name}@test.invalid").stdout.decode()
        return next(line.split(":")[9] for line in listing.splitlines() if line.startswith("fpr:"))

    def export(self, fingerprint: str) -> str:
        return self.run("--armor", "--export", fingerprint).stdout.decode()

    def sign(self, fingerprint: str, data: Path) -> Path:
        signature = data.with_suffix(f".{fingerprint[-8:]}.sig")
        self.run("--local-user", fingerprint, "--output", str(signature), "--detach-sign", str(data))
        return signature

    def kill_agent(self) -> None:
        subprocess.run([tool("gpgconf"), "--homedir", str(self.home), "--kill", "gpg-agent"], capture_output=True)


def show_keys(path: Path, home: Path) -> list[str]:
    """The primary-key fingerprints the real GnuPG reads in a key file."""
    result = subprocess.run([tool("gpg"), "--homedir", str(home), "--batch", "--with-colons", "--show-keys", str(path)],
                            capture_output=True, text=True, check=True)
    lines = result.stdout.splitlines()
    return [lines[index + 1].split(":")[9] for index, line in enumerate(lines)
            if line.startswith("pub:") and lines[index + 1].startswith("fpr:")]


class ArchiveKeyringTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        for name in ("gpg", "gpgv", "gpgconf"):
            tool(name)
        cls.work = Path(tempfile.mkdtemp(prefix="archive-keyring-"))
        cls.gpg = Gpg(cls.work / "gnupg")
        cls.first, cls.second, cls.outsider = (cls.gpg.new_key(name) for name in ("first", "second", "outsider"))
        cls.keys = cls.work / "keys"
        cls.keys.mkdir()
        for fingerprint in (cls.first, cls.second):
            (cls.keys / f"{fingerprint}.asc").write_text(cls.gpg.export(fingerprint))

    @classmethod
    def tearDownClass(cls) -> None:
        cls.gpg.kill_agent()
        shutil.rmtree(cls.work, ignore_errors=True)

    def cli(self, *args: str) -> subprocess.CompletedProcess[str]:
        return subprocess.run([sys.executable, "-I", str(SCRIPT), *args], capture_output=True, text=True)

    def keys_dir(self, label: str, files: dict[str, str]) -> Path:
        directory = self.work / f"keys-{label}"
        directory.mkdir()
        for name, text in files.items():
            (directory / name).write_text(text)
        return directory

    def test_the_committed_keys_are_the_sealed_release_key_alone(self) -> None:
        keys = ROOT / "packaging/keys"
        self.assertEqual(sorted(path.name for path in keys.iterdir()), [f"{RELEASE_KEY}.asc", "apk"])
        self.assertTrue((keys / "apk").is_dir())
        self.assertEqual(archive_keyring.fingerprints(keys), [RELEASE_KEY])
        # GnuPG reads the same key from the file.
        self.assertEqual(show_keys(keys / f"{RELEASE_KEY}.asc", self.work / "gnupg"), [RELEASE_KEY])

    def test_fingerprints_agree_with_gnupg(self) -> None:
        self.assertEqual(archive_keyring.fingerprints(self.keys), sorted([self.first, self.second]))
        result = self.cli("fingerprints", str(self.keys))
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout.split(), sorted([self.first, self.second]))

    def test_the_built_keyrings_hold_exactly_the_keys(self) -> None:
        out = self.work / "out-exact"
        result = self.cli("build", str(self.keys), str(out))
        self.assertEqual(result.returncode, 0, result.stderr)
        binary, armoured = out / "agent-harbor-archive-keyring.pgp", out / "agent-harbor-archive-keyring.asc"
        self.assertEqual(sorted(path.name for path in out.iterdir()), sorted([binary.name, armoured.name]))
        # The binary keyring is not armoured (apt 2.x reads a file named .pgp
        # as binary, guideline rule 2); the armoured one is.
        self.assertNotIn(b"-----BEGIN", binary.read_bytes())
        self.assertTrue(armoured.read_text().startswith("-----BEGIN PGP PUBLIC KEY BLOCK-----\n"))
        for path in (binary, armoured):
            with self.subTest(path=path.name):
                self.assertEqual(sorted(show_keys(path, self.work / "gnupg")), sorted([self.first, self.second]))
                self.assertEqual(archive_keyring.keyring_fingerprints(path.read_bytes()),
                                 sorted([self.first, self.second]))
        self.assertEqual(archive_keyring.dearmor(armoured.read_text()), binary.read_bytes())

    def test_the_build_is_deterministic(self) -> None:
        first, second = self.work / "out-a", self.work / "out-b"
        for out in (first, second):
            self.assertEqual(self.cli("build", str(self.keys), str(out)).returncode, 0)
        for name in ("agent-harbor-archive-keyring.pgp", "agent-harbor-archive-keyring.asc"):
            self.assertEqual((first / name).read_bytes(), (second / name).read_bytes(), name)

    def test_gpgv_verifies_through_the_keyring_and_refuses_an_outside_key(self) -> None:
        out = self.work / "out-gpgv"
        self.assertEqual(self.cli("build", str(self.keys), str(out)).returncode, 0)
        data = self.work / "Release"
        data.write_text("Origin: test\n")
        keyring = out / "agent-harbor-archive-keyring.pgp"
        good = subprocess.run([tool("gpgv"), "--keyring", str(keyring), str(self.gpg.sign(self.second, data)), str(data)],
                              capture_output=True, text=True)
        self.assertEqual(good.returncode, 0, good.stderr)
        bad = subprocess.run([tool("gpgv"), "--keyring", str(keyring), str(self.gpg.sign(self.outsider, data)), str(data)],
                             capture_output=True, text=True)
        self.assertNotEqual(bad.returncode, 0, "a signature by a key outside packaging/keys must not verify")

    def test_the_pacman_files_hold_exactly_the_keys(self) -> None:
        out = self.work / "out-pacman"
        result = self.cli("build-pacman", str(self.keys), str(out))
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(sorted(path.name for path in out.iterdir()),
                         ["agent-harbor-revoked", "agent-harbor-trusted", "agent-harbor.gpg"])
        keyring = out / "agent-harbor.gpg"
        # The keys pacman-key --populate imports: the binary keyring, which
        # the real GnuPG reads as exactly the two keys.
        self.assertEqual(keyring.read_bytes(), archive_keyring.binary_keyring(self.keys))
        self.assertEqual(sorted(show_keys(keyring, self.work / "gnupg")), sorted([self.first, self.second]))
        # The ownertrust lines pacman-key lsigns (`<FINGERPRINT>:4:`, as in
        # archlinux-keyring's archlinux-trusted), sorted.
        self.assertEqual((out / "agent-harbor-trusted").read_text(),
                         "".join(f"{fpr}:4:\n" for fpr in sorted([self.first, self.second])))
        # No key is retired yet.
        self.assertEqual((out / "agent-harbor-revoked").read_bytes(), b"")
        # Deterministic, like the other keyrings.
        again = self.work / "out-pacman-again"
        self.assertEqual(self.cli("build-pacman", str(self.keys), str(again)).returncode, 0)
        for path in out.iterdir():
            self.assertEqual(path.read_bytes(), (again / path.name).read_bytes(), path.name)
        # A refused directory writes nothing.
        refused = self.cli("build-pacman", str(self.keys_dir("pacman-empty", {})), str(self.work / "out-pacman-no"))
        self.assertEqual(refused.returncode, 1)
        self.assertFalse((self.work / "out-pacman-no").exists())

    def test_the_apk_subdirectory_is_not_read_as_a_key(self) -> None:
        directory = self.keys_dir("with-apk", {f"{self.first}.asc": self.gpg.export(self.first)})
        (directory / "apk").mkdir()
        (directory / "apk" / "README.md").write_text("the Alpine keys\n")
        self.assertEqual(archive_keyring.fingerprints(directory), [self.first])
        # Only that name, and only as a directory.
        for label, make in (("other-dir", lambda d: (d / "rsa").mkdir()),
                            ("apk-file", lambda d: (d / "apk").write_text("not a directory\n"))):
            with self.subTest(label=label):
                other = self.keys_dir(label, {f"{self.first}.asc": self.gpg.export(self.first)})
                make(other)
                with self.assertRaises(archive_keyring.KeyringError):
                    archive_keyring.fingerprints(other)

    def test_require_signing_key(self) -> None:
        self.assertEqual(self.cli("require-signing-key", str(self.keys), self.first).returncode, 0)
        # The short key id GPG_KEY_ID may hold is not enough: the full
        # fingerprint, case-insensitive.
        self.assertEqual(self.cli("require-signing-key", str(self.keys), self.first.lower()).returncode, 0)
        refused = self.cli("require-signing-key", str(self.keys), self.outsider)
        self.assertEqual(refused.returncode, 1)
        self.assertIn(self.outsider, refused.stderr)
        self.assertEqual(self.cli("require-signing-key", str(self.keys), self.first[-16:]).returncode, 1)

    def test_refusals(self) -> None:
        first, second, outsider = (self.gpg.export(key) for key in (self.first, self.second, self.outsider))
        lines = first.splitlines(keepends=True)
        checksum = next(index for index, line in enumerate(lines) if line.startswith("="))
        damaged = "".join(lines[:checksum] + ["=AAAA\n"] + lines[checksum + 1:])
        cases = {
            "misnamed": ({f"{self.second}.asc": first}, "is named"),
            "two-keys": ({f"{self.first}.asc": first + second}, "exactly one"),
            "not-armoured": ({f"{self.first}.asc": "not a key\n"}, "armour"),
            "other-file": ({f"{self.first}.asc": first, "README.md": "notes\n"}, "README.md"),
            "empty": ({}, "no key"),
            "damaged": ({f"{self.first}.asc": damaged}, "checksum"),
            "outside-name": ({"release.asc": outsider}, "is named"),
        }
        for label, (files, message) in cases.items():
            with self.subTest(label=label):
                directory = self.keys_dir(label, files)
                with self.assertRaises(archive_keyring.KeyringError) as raised:
                    archive_keyring.fingerprints(directory)
                self.assertIn(message, str(raised.exception))
                result = self.cli("build", str(directory), str(self.work / f"out-{label}"))
                self.assertEqual(result.returncode, 1, result.stdout)
                self.assertIn(message, result.stderr)
                self.assertFalse((self.work / f"out-{label}").exists(), "nothing is written on a refusal")


if __name__ == "__main__":
    unittest.main()
