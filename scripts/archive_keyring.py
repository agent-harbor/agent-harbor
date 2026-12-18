#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Build the Agent Harbor archive keyring from the trusted keys in packaging/keys/.

specs/Packaging.md § "The release key and its keyring package", following
metacraft-dev-guidelines policies/package-repository-keys.md (rules 2, 5, 7).

packaging/keys/ holds the OpenPGP public keys a host trusts for the APT, YUM
and Arch repositories, one ASCII-armoured file per key, named by that key's
fingerprint: `<40 upper-case hex digits>.asc`. The name is checked against
the key the file holds, so the directory listing is the trusted set and
nothing else may be in the directory, except the `apk/` subdirectory, which
holds the Alpine repository's RSA keys and is read by scripts/apk_keys.py
(specs/Packaging.md § "Signed Arch and Alpine repositories"). Changing the
trusted set is therefore a reviewed change of one file.

Everything that trusts a key is built from that directory, by this script:

- `build KEYS_DIR OUT_DIR` writes agent-harbor-archive-keyring.pgp, the keys
  as one binary OpenPGP keyring (the .deb's
  /usr/share/keyrings/agent-harbor-archive-keyring.pgp and the file the APT
  repository serves), and agent-harbor-archive-keyring.asc, the same keys
  armoured (the .rpm's /etc/pki/rpm-gpg/RPM-GPG-KEY-agent-harbor and the file
  the YUM repository serves). The build is deterministic: the binary keyring
  is the key files' packets concatenated in file-name order, and the armoured
  one is that keyring armoured with fixed line lengths and no armour headers
  (RFC 9580 § 6). No GnuPG runs, so its version and its import filters
  cannot change the bytes.
- `build-pacman KEYS_DIR OUT_DIR` writes the files of the Arch keyring
  package agent-harbor-keyring, the ones pacman-key(8) `--populate
  agent-harbor` reads from /usr/share/pacman/keyrings/: agent-harbor.gpg
  (the binary keyring), agent-harbor-trusted (one `<FINGERPRINT>:4:` line
  per key, sorted, the ownertrust form archlinux-keyring uses) and
  agent-harbor-revoked (the retired keys' fingerprints; empty while no key
  has been retired). metacraft-dev-guidelines
  policies/package-repository-keys.md § 4.1.
- `fingerprints KEYS_DIR` prints the fingerprints, one per line: the install
  script's pinned list (scripts/bundle-install-script.sh).
- `keyring-fingerprints FILE` prints the primary-key fingerprints of a binary
  or armoured keyring file.
- `require-signing-key KEYS_DIR FINGERPRINT` exits 1 unless FINGERPRINT (the
  full 40 hex digits) is one of the trusted keys: the release refuses to sign
  with any other key.

Only version 4 keys are read (RFC 9580 § 5.5.2); a version 4 fingerprint is
the SHA-1 of 0x99, the two-octet length of the public-key packet body and the
body (RFC 9580 § 5.5.4, https://www.rfc-editor.org/rfc/rfc9580#section-5.5.4).
tests/archive_keyring_test.py checks the result against `gpg --show-keys`.

Exit status: 0 on success, 1 when the keys are refused or a key is not
trusted, 2 on a usage error. Usable as a library.
"""

from __future__ import annotations

import argparse
import base64
import hashlib
import re
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
KEYS_DIR = ROOT / "packaging/keys"
NAME = "agent-harbor-archive-keyring"
# The pacman keyring name: pacman-key --populate <PACMAN_NAME> reads
# <PACMAN_NAME>.gpg, <PACMAN_NAME>-trusted and <PACMAN_NAME>-revoked
# (pacman-key(8), https://man.archlinux.org/man/pacman-key.8).
PACMAN_NAME = "agent-harbor"
# The subdirectory of the keys directory that holds the Alpine RSA keys
# (scripts/apk_keys.py); it is not an OpenPGP key file.
APK_SUBDIR = "apk"
FINGERPRINT = re.compile(r"^[0-9A-F]{40}$")
ARMOR_HEADER = "-----BEGIN PGP PUBLIC KEY BLOCK-----"
ARMOR_FOOTER = "-----END PGP PUBLIC KEY BLOCK-----"
# The packet tag of a primary public key (RFC 9580 § 5.5.1.1).
PUBLIC_KEY = 6


class KeyringError(Exception):
    """The keys directory or a key file breaks a rule above."""


def crc24(data: bytes) -> int:
    """The armour checksum (RFC 9580 § 6.1)."""
    crc = 0xB704CE
    for byte in data:
        crc ^= byte << 16
        for _ in range(8):
            crc <<= 1
            if crc & 0x1000000:
                crc ^= 0x1864CFB
    return crc & 0xFFFFFF


def dearmor(text: str) -> bytes:
    """The binary packets of the public-key armour blocks in `text`, concatenated.

    Each block's armour checksum, when present, must match.
    """
    lines = [line.rstrip("\r") for line in text.splitlines()]
    result = b""
    index, blocks = 0, 0
    while index < len(lines):
        if lines[index].strip() != ARMOR_HEADER:
            if lines[index].strip():
                raise KeyringError(f"not a public-key armour block: {lines[index][:40]!r}")
            index += 1
            continue
        index += 1
        # Armour headers ("Comment: ...") end at the first blank line.
        while index < len(lines) and lines[index].strip():
            if ":" not in lines[index]:
                break
            index += 1
        body, checksum = [], None
        while index < len(lines) and lines[index].strip() != ARMOR_FOOTER:
            line = lines[index].strip()
            if line.startswith("=") and len(line) == 5:
                checksum = line[1:]
            elif line:
                body.append(line)
            index += 1
        if index == len(lines):
            raise KeyringError("armour block without its end line")
        index += 1
        try:
            data = base64.b64decode("".join(body), validate=True)
        except ValueError as error:
            raise KeyringError(f"armour body is not base64: {error}") from error
        if checksum is not None and base64.b64decode(checksum) != crc24(data).to_bytes(3, "big"):
            raise KeyringError("armour checksum does not match its body")
        result += data
        blocks += 1
    if not blocks:
        raise KeyringError("no public-key armour block")
    return result


def armor(data: bytes) -> str:
    """`data` as one public-key armour block, 64 characters per line, with its checksum."""
    encoded = base64.b64encode(data).decode()
    body = "\n".join(encoded[offset:offset + 64] for offset in range(0, len(encoded), 64))
    checksum = base64.b64encode(crc24(data).to_bytes(3, "big")).decode()
    return f"{ARMOR_HEADER}\n\n{body}\n={checksum}\n{ARMOR_FOOTER}\n"


def packets(data: bytes) -> list[tuple[int, bytes]]:
    """The (tag, body) of each OpenPGP packet in `data` (RFC 9580 § 4.2).

    Indeterminate and partial lengths, which no key packet uses, are refused.
    """
    result, offset = [], 0
    while offset < len(data):
        header = data[offset]
        if not header & 0x80:
            raise KeyringError(f"not an OpenPGP packet at offset {offset}")
        if header & 0x40:  # the current format
            tag, offset = header & 0x3F, offset + 1
            first = data[offset]
            if first < 192:
                length, offset = first, offset + 1
            elif first < 224:
                length, offset = ((first - 192) << 8) + data[offset + 1] + 192, offset + 2
            elif first == 255:
                length, offset = int.from_bytes(data[offset + 1:offset + 5], "big"), offset + 5
            else:
                raise KeyringError("a partial-length packet in a key file")
        else:  # the legacy format
            tag, kind, offset = (header >> 2) & 0x0F, header & 0x03, offset + 1
            if kind == 3:
                raise KeyringError("an indeterminate-length packet in a key file")
            size = (1, 2, 4)[kind]
            length, offset = int.from_bytes(data[offset:offset + size], "big"), offset + size
        if offset + length > len(data):
            raise KeyringError("a packet runs past the end of the key data")
        result.append((tag, data[offset:offset + length]))
        offset += length
    return result


def fingerprint(body: bytes) -> str:
    """The fingerprint of a version 4 public-key packet body (RFC 9580 § 5.5.4)."""
    if not body or body[0] != 4:
        raise KeyringError(f"a version {body[0] if body else '?'} key: only version 4 keys are read")
    return hashlib.sha1(b"\x99" + len(body).to_bytes(2, "big") + body).hexdigest().upper()


def keyring_fingerprints(data: bytes) -> list[str]:
    """The sorted primary-key fingerprints in a binary or armoured keyring."""
    if data.lstrip().startswith(b"-----BEGIN"):
        data = dearmor(data.decode("ascii", errors="replace"))
    return sorted(fingerprint(body) for tag, body in packets(data) if tag == PUBLIC_KEY)


def load_keys(keys_dir: Path) -> list[tuple[str, bytes]]:
    """(fingerprint, binary key) for each key file in `keys_dir`, in file-name order."""
    if not keys_dir.is_dir():
        raise KeyringError(f"{keys_dir}: not a directory")
    keys = []
    for path in sorted(keys_dir.iterdir()):
        if path.name == APK_SUBDIR and path.is_dir() and not path.is_symlink():
            continue
        if path.suffix != ".asc" or not path.is_file():
            raise KeyringError(f"{path.name}: packaging/keys holds only <FINGERPRINT>.asc key files"
                               f" and the {APK_SUBDIR}/ directory")
        try:
            data = dearmor(path.read_text(encoding="ascii"))
        except (KeyringError, UnicodeDecodeError) as error:
            raise KeyringError(f"{path.name}: not an armour block of one public key ({error})") from error
        primaries = [fingerprint(body) for tag, body in packets(data) if tag == PUBLIC_KEY]
        if len(primaries) != 1:
            raise KeyringError(f"{path.name}: holds {len(primaries)} primary keys, not exactly one")
        if path.stem != primaries[0]:
            raise KeyringError(f"{path.name}: is named {path.stem}, but holds the key {primaries[0]}")
        keys.append((primaries[0], data))
    if not keys:
        raise KeyringError(f"{keys_dir}: no key file")
    return keys


def fingerprints(keys_dir: Path) -> list[str]:
    """The trusted fingerprints, sorted."""
    return sorted(fpr for fpr, _ in load_keys(keys_dir))


def binary_keyring(keys_dir: Path) -> bytes:
    return b"".join(data for _, data in load_keys(keys_dir))


def build(keys_dir: Path, out_dir: Path) -> tuple[Path, Path]:
    """Write <NAME>.pgp and <NAME>.asc into `out_dir`; nothing is written on a refusal."""
    binary = binary_keyring(keys_dir)
    written = (out_dir / f"{NAME}.pgp", out_dir / f"{NAME}.asc")
    write_atomically(out_dir, dict(zip(written, (binary, armor(binary).encode()))))
    return written


def write_atomically(out_dir: Path, written: dict[Path, bytes]) -> None:
    """Write each file beside its target and rename it, so a reader never sees half of one."""
    out_dir.mkdir(parents=True, exist_ok=True)
    for path, content in written.items():
        with tempfile.NamedTemporaryFile(dir=out_dir, delete=False) as temporary:
            temporary.write(content)
        Path(temporary.name).chmod(0o644)
        Path(temporary.name).replace(path)


def pacman_files(keys_dir: Path, revoked: tuple[str, ...] = ()) -> dict[str, bytes]:
    """The Arch keyring package's three files, by name, built from `keys_dir`.

    `revoked` lists the fingerprints of retired keys (none today: a key is
    revoked in the third release of a rotation, § 4.3 of the guideline).
    """
    keys = load_keys(keys_dir)
    trusted = "".join(f"{fpr}:4:\n" for fpr in sorted(fpr for fpr, _ in keys))
    return {
        f"{PACMAN_NAME}.gpg": b"".join(data for _, data in keys),
        f"{PACMAN_NAME}-trusted": trusted.encode(),
        f"{PACMAN_NAME}-revoked": "".join(f"{fpr}\n" for fpr in sorted(revoked)).encode(),
    }


def build_pacman(keys_dir: Path, out_dir: Path) -> list[Path]:
    """Write the Arch keyring package's files into `out_dir`; nothing is written on a refusal."""
    files = pacman_files(keys_dir)
    written = {out_dir / name: content for name, content in files.items()}
    write_atomically(out_dir, written)
    return list(written)


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    commands = parser.add_subparsers(dest="command", required=True)
    build_parser = commands.add_parser("build", help="write the binary and armoured keyrings")
    build_parser.add_argument("keys_dir", type=Path)
    build_parser.add_argument("out_dir", type=Path)
    pacman_parser = commands.add_parser("build-pacman", help="write the Arch keyring package's files")
    pacman_parser.add_argument("keys_dir", type=Path)
    pacman_parser.add_argument("out_dir", type=Path)
    commands.add_parser("fingerprints", help="print the trusted fingerprints").add_argument("keys_dir", type=Path)
    commands.add_parser("keyring-fingerprints", help="print a keyring file's fingerprints").add_argument(
        "file", type=Path)
    require = commands.add_parser("require-signing-key", help="exit 1 unless FINGERPRINT is trusted")
    require.add_argument("keys_dir", type=Path)
    require.add_argument("fingerprint")
    arguments = parser.parse_args(argv)
    try:
        if arguments.command == "build":
            for path in build(arguments.keys_dir, arguments.out_dir):
                print(path)
        elif arguments.command == "build-pacman":
            for path in build_pacman(arguments.keys_dir, arguments.out_dir):
                print(path)
        elif arguments.command == "fingerprints":
            print("\n".join(fingerprints(arguments.keys_dir)))
        elif arguments.command == "keyring-fingerprints":
            print("\n".join(keyring_fingerprints(arguments.file.read_bytes())))
        else:
            trusted = fingerprints(arguments.keys_dir)
            wanted = arguments.fingerprint.upper().removeprefix("0X")
            if not FINGERPRINT.match(wanted) or wanted not in trusted:
                print(f"archive_keyring: refusing to sign with {arguments.fingerprint}: it is not the full"
                      f" fingerprint of a key in {arguments.keys_dir} ({', '.join(trusted)})", file=sys.stderr)
                return 1
    except (KeyringError, OSError) as error:
        print(f"archive_keyring: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
