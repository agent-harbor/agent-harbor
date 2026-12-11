#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""The Alpine repository's RSA keys, and the signatures made with them.

specs/Packaging.md § "Signed Arch and Alpine repositories", following
metacraft-dev-guidelines policies/package-repository-keys.md § 4.2.

packaging/keys/apk/ holds the public keys a host trusts for the Alpine
repository, one file per key, named as apk looks the key up in
/etc/apk/keys/: `<keyname>.rsa.pub`, the PEM `PUBLIC KEY` (SubjectPublicKeyInfo,
RFC 5280 § 4.1.2.7) of an RSA key of at least 4096 bits. `README.md` is the
only other file allowed. apk 2 finds a signature's key by the file name the
signature names (`.SIGN.RSA256.<keyname>.rsa.pub`), so the name is the
key's identity (apk-v2(5); https://wiki.alpinelinux.org/wiki/Apk_spec).

- `names KEYS_DIR` prints each key's file name, one per line.
- `pins KEYS_DIR` prints `<file name> <SHA-256 of the file>`, one line per
  key: the install script's pinned list (scripts/bundle-install-script.sh).
  It prints nothing for a directory without a key.
- `require-signing-key KEYS_DIR KEYNAME PRIVATE_KEY` exits 1 unless
  `<KEYNAME>.rsa.pub` is a key in KEYS_DIR and is the public half of the PEM
  private key PRIVATE_KEY: the release refuses to sign with any other key.
- `sign index|package PRIVATE_KEY KEYNAME FILE...` signs each file in place
  with RSA and SHA-256 (abuild-sign -t RSA256): it prepends a gzip member
  holding the one tar entry `.SIGN.RSA256.<KEYNAME>.rsa.pub`, whose content is
  the PKCS #1 v1.5 signature of the gzip member that follows it. An index
  (APKINDEX.tar.gz) is one gzip member; a package's signed member is its
  control segment (.PKGINFO and the scripts), the data segment follows
  unsigned, its hash being in .PKGINFO. A signature segment already present
  is replaced: nFPM's apk packager signs with SHA-1 (`.SIGN.RSA.`, abuild's
  default `RSA` type), which the guideline does not allow, so the release
  builds the .apk files unsigned and signs them here.
- `verify KEYS_DIR FILE...` exits 1 unless each file's first gzip member is a
  signature segment holding only `.SIGN.RSA256.<name>` entries, at least one
  of them naming a key in KEYS_DIR and verifying the next member with it.

The signature segment is laid out as abuild-sign writes it: a POSIX ustar
header and the signature, padded to 512 bytes, without the end-of-archive
blocks (abuild-tar --cut), so that apk reads the segments as one tar stream.
RSA runs in `openssl` (`openssl dgst -sha256 -sign/-verify`), the program
abuild-sign runs.

Exit status: 0 on success, 1 when a key or a file is refused, 2 on a usage
error. Usable as a library.
"""

from __future__ import annotations

import argparse
import base64
import gzip
import hashlib
import re
import subprocess
import sys
import tarfile
import tempfile
import zlib
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
KEYS_DIR = ROOT / "packaging/keys/apk"
SUFFIX = ".rsa.pub"
# A key name as abuild-keygen makes one (`<email>-<hex time>`), and nothing
# that could leave the directory or need quoting in a URL path segment.
KEYNAME = re.compile(r"^[A-Za-z0-9][A-Za-z0-9._@+-]*$")
MIN_BITS = 4096
PEM_BEGIN = "-----BEGIN PUBLIC KEY-----"
PEM_END = "-----END PUBLIC KEY-----"
# rsaEncryption, 1.2.840.113549.1.1.1 (RFC 8017 Appendix C), DER-encoded.
RSA_OID = bytes.fromhex("2a864886f70d010101")
SIGNATURE_PREFIX = ".SIGN."
SIGNATURE_TYPE = "RSA256"
BLOCK = 512


class ApkKeyError(Exception):
    """A key, the keys directory or a signed file breaks a rule above."""


# --- keys ------------------------------------------------------------------


def der_element(data: bytes, offset: int) -> tuple[int, int, int]:
    """(tag, start of contents, end of contents) of the DER element at `offset` (X.690 § 8.1)."""
    if offset + 2 > len(data):
        raise ApkKeyError("truncated DER element")
    tag, first = data[offset], data[offset + 1]
    offset += 2
    if first < 0x80:
        length = first
    else:
        count = first & 0x7F
        if not 1 <= count <= 4 or offset + count > len(data):
            raise ApkKeyError("unsupported DER length")
        length = int.from_bytes(data[offset:offset + count], "big")
        offset += count
    if offset + length > len(data):
        raise ApkKeyError("a DER element runs past the end of the key")
    return tag, offset, offset + length


def rsa_modulus_bits(der: bytes) -> int:
    """The modulus size of an RSA SubjectPublicKeyInfo (RFC 5280 § 4.1; RFC 8017 Appendix A.1.1)."""
    tag, start, end = der_element(der, 0)
    if tag != 0x30 or end != len(der):
        raise ApkKeyError("not a DER SubjectPublicKeyInfo")
    tag, alg_start, alg_end = der_element(der, start)
    if tag != 0x30:
        raise ApkKeyError("no algorithm identifier")
    tag, oid_start, oid_end = der_element(der, alg_start)
    if tag != 0x06 or der[oid_start:oid_end] != RSA_OID:
        raise ApkKeyError("not an RSA key")
    tag, bits_start, bits_end = der_element(der, alg_end)
    if tag != 0x03 or bits_start >= bits_end or der[bits_start] != 0:
        raise ApkKeyError("no public key bit string")
    key = der[bits_start + 1:bits_end]
    tag, seq_start, _ = der_element(key, 0)
    if tag != 0x30:
        raise ApkKeyError("not an RSAPublicKey")
    tag, n_start, n_end = der_element(key, seq_start)
    if tag != 0x02:
        raise ApkKeyError("no RSA modulus")
    return int.from_bytes(key[n_start:n_end], "big").bit_length()


def public_key_der(text: str) -> bytes:
    """The DER of the one PEM `PUBLIC KEY` block in `text` (RFC 7468 § 13)."""
    lines = [line.strip() for line in text.strip().splitlines()]
    if len(lines) < 3 or lines[0] != PEM_BEGIN or lines[-1] != PEM_END:
        raise ApkKeyError(f"not one PEM {PEM_BEGIN!r} block")
    try:
        return base64.b64decode("".join(lines[1:-1]), validate=True)
    except ValueError as error:
        raise ApkKeyError(f"the PEM body is not base64: {error}") from error


def load_keys(keys_dir: Path) -> list[tuple[str, bytes]]:
    """(file name, file content) of each key in `keys_dir`, in name order; may be empty."""
    if not keys_dir.is_dir():
        raise ApkKeyError(f"{keys_dir}: not a directory")
    keys = []
    for path in sorted(keys_dir.iterdir()):
        if path.name == "README.md" and path.is_file():
            continue
        if not path.name.endswith(SUFFIX) or not path.is_file() or path.is_symlink():
            raise ApkKeyError(f"{path.name}: packaging/keys/apk holds only <keyname>{SUFFIX} key files and README.md")
        keyname = path.name[:-len(SUFFIX)]
        if not KEYNAME.match(keyname):
            raise ApkKeyError(f"{path.name}: {keyname!r} is not a key name ({KEYNAME.pattern})")
        content = path.read_bytes()
        try:
            bits = rsa_modulus_bits(public_key_der(content.decode("ascii")))
        except (ApkKeyError, UnicodeDecodeError) as error:
            raise ApkKeyError(f"{path.name}: not a PEM RSA public key ({error})") from error
        if bits < MIN_BITS:
            raise ApkKeyError(f"{path.name}: a {bits}-bit RSA key; the guideline requires {MIN_BITS} bits")
        keys.append((path.name, content))
    return keys


def pins(keys_dir: Path) -> list[tuple[str, str]]:
    """(file name, SHA-256 hex digest of the file) of each key."""
    return [(name, hashlib.sha256(content).hexdigest()) for name, content in load_keys(keys_dir)]


def openssl(*args: str, input_: bytes | None = None) -> bytes:
    try:
        result = subprocess.run(["openssl", *args], input=input_, capture_output=True)
    except OSError as error:
        raise ApkKeyError(f"cannot run openssl: {error}") from error
    if result.returncode:
        raise ApkKeyError(f"openssl {args[0]} failed: {result.stderr.decode(errors='replace').strip()}")
    return result.stdout


def require_signing_key(keys_dir: Path, keyname: str, private_key: Path) -> None:
    """Refuse unless `<keyname>.rsa.pub` is in `keys_dir` and is `private_key`'s public half."""
    keys = dict(load_keys(keys_dir))
    if not keys:
        raise ApkKeyError(f"{keys_dir} holds no key: copy infra's minted keys/<keyname>{SUFFIX} into it"
                          " (packaging/keys/apk/README.md); the Alpine repository is never signed with another key")
    name = f"{keyname}{SUFFIX}"
    if name not in keys:
        raise ApkKeyError(f"refusing to sign with {keyname}: {name} is not a key in {keys_dir} ({', '.join(keys)})")
    derived = openssl("pkey", "-in", str(private_key), "-pubout", "-outform", "DER")
    if derived != public_key_der(keys[name].decode("ascii")):
        raise ApkKeyError(f"refusing to sign: the private key is not the key of {keys_dir / name}")


# --- signed files ----------------------------------------------------------


def gzip_member_end(data: bytes, start: int) -> int:
    """The offset just after the gzip member (RFC 1952) that starts at `start`."""
    decompressor = zlib.decompressobj(16 + zlib.MAX_WBITS)
    offset = start
    try:
        while not decompressor.eof:
            if offset >= len(data):
                raise ApkKeyError(f"the gzip member at offset {start} has no end")
            chunk = data[offset:offset + (1 << 16)]
            decompressor.decompress(chunk)
            offset += len(chunk)
    except zlib.error as error:
        raise ApkKeyError(f"not a gzip member at offset {start}: {error}") from error
    return offset - len(decompressor.unused_data)


def tar_entries(member: bytes) -> list[tuple[str, bytes]]:
    """(name, content) of each entry of a gzip member's tar stream, which may
    lack its end-of-archive blocks (a segment of an apk file)."""
    try:
        data = zlib.decompress(member, 16 + zlib.MAX_WBITS)
    except zlib.error as error:
        raise ApkKeyError(f"not a gzip member: {error}") from error
    entries, offset = [], 0
    while offset + BLOCK <= len(data) and data[offset:offset + BLOCK] != bytes(BLOCK):
        try:
            info = tarfile.TarInfo.frombuf(data[offset:offset + BLOCK], "utf-8", "surrogateescape")
        except tarfile.TarError as error:
            raise ApkKeyError(f"not a tar header at offset {offset}: {error}") from error
        entries.append((info.name, data[offset + BLOCK:offset + BLOCK + info.size]))
        offset += BLOCK + -(-info.size // BLOCK) * BLOCK
    return entries


def tar_names(member: bytes) -> list[str]:
    return [name for name, _ in tar_entries(member)]


def split(data: bytes) -> tuple[bytes | None, bytes, bytes]:
    """(signature segment or None, signed member, the rest) of an apk index or package."""
    first_end = gzip_member_end(data, 0)
    first = data[:first_end]
    names = tar_names(first)
    if names and all(name.startswith(SIGNATURE_PREFIX) for name in names):
        if first_end >= len(data):
            raise ApkKeyError("a signature segment with nothing after it")
        signed_end = gzip_member_end(data, first_end)
        return first, data[first_end:signed_end], data[signed_end:]
    return None, first, data[first_end:]


def signature_segment(name: str, signature: bytes) -> bytes:
    """A gzip member holding one ustar entry `name` and no end-of-archive blocks (abuild-tar --cut)."""
    info = tarfile.TarInfo(name)
    info.size, info.mode, info.mtime, info.uid, info.gid = len(signature), 0o644, 0, 0, 0
    info.uname = info.gname = ""
    header = info.tobuf(format=tarfile.USTAR_FORMAT)
    body = signature + bytes(-len(signature) % BLOCK)
    # No file name and a zero mtime, as `gzip -n` writes: the bytes depend on the content only.
    return gzip.compress(header + body, compresslevel=9, mtime=0)


def sign_bytes(data: bytes, kind: str, private_key: Path, keyname: str) -> bytes:
    """`data` (an index or a package) signed with `private_key` as `.SIGN.RSA256.<keyname>.rsa.pub`."""
    if not KEYNAME.match(keyname):
        raise ApkKeyError(f"{keyname!r} is not a key name")
    _, signed, rest = split(data)
    names = tar_names(signed)
    if kind == "index":
        if rest or "APKINDEX" not in names:
            raise ApkKeyError("not an apk index: one gzip member holding APKINDEX")
    elif kind == "package":
        if not rest or ".PKGINFO" not in names:
            raise ApkKeyError("not an apk package: a control segment holding .PKGINFO, then the data")
    else:
        raise ApkKeyError(f"unknown kind {kind!r}: index or package")
    signature = openssl("dgst", "-sha256", "-sign", str(private_key), input_=signed)
    entry = f"{SIGNATURE_PREFIX}{SIGNATURE_TYPE}.{keyname}{SUFFIX}"
    return signature_segment(entry, signature) + signed + rest


def sign_file(path: Path, kind: str, private_key: Path, keyname: str) -> None:
    signed = sign_bytes(path.read_bytes(), kind, private_key, keyname)
    with tempfile.NamedTemporaryFile(dir=path.parent, delete=False) as temporary:
        temporary.write(signed)
    Path(temporary.name).chmod(0o644)
    Path(temporary.name).replace(path)


def verify_bytes(data: bytes, keys_dir: Path) -> str:
    """The key file name whose RSA256 signature verifies `data`; refuses anything else."""
    keys = dict(load_keys(keys_dir))
    if not keys:
        raise ApkKeyError(f"{keys_dir} holds no key to verify against")
    segment, signed, _ = split(data)
    if segment is None:
        raise ApkKeyError("unsigned: no .SIGN. segment")
    entries = tar_entries(segment)
    prefix = f"{SIGNATURE_PREFIX}{SIGNATURE_TYPE}."
    weak = [name for name, _ in entries if not name.startswith(prefix)]
    if weak:
        raise ApkKeyError(f"a signature that is not {SIGNATURE_TYPE}: {', '.join(weak)}")
    with tempfile.TemporaryDirectory(prefix="apk-verify-") as temporary:
        for name, signature in entries:
            key_name = name[len(prefix):]
            if key_name not in keys:
                continue
            key_file, signature_file = Path(temporary) / "key.pem", Path(temporary) / "signature"
            key_file.write_bytes(keys[key_name])
            signature_file.write_bytes(signature)
            result = subprocess.run(["openssl", "dgst", "-sha256", "-verify", str(key_file), "-signature",
                                     str(signature_file)], input=signed, capture_output=True)
            if result.returncode == 0:
                return key_name
            raise ApkKeyError(f"the signature by {key_name} does not verify")
    raise ApkKeyError(f"signed by {', '.join(name[len(prefix):] for name, _ in entries)}, no key of {keys_dir}")


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("names", help="print each key's file name").add_argument("keys_dir", type=Path)
    commands.add_parser("pins", help="print each key's file name and SHA-256").add_argument("keys_dir", type=Path)
    require = commands.add_parser("require-signing-key", help="exit 1 unless KEYNAME is a trusted key")
    require.add_argument("keys_dir", type=Path)
    require.add_argument("keyname")
    require.add_argument("private_key", type=Path)
    sign = commands.add_parser("sign", help="sign apk indexes or packages in place with RSA256")
    sign.add_argument("kind", choices=("index", "package"))
    sign.add_argument("private_key", type=Path)
    sign.add_argument("keyname")
    sign.add_argument("files", type=Path, nargs="+")
    verify = commands.add_parser("verify", help="exit 1 unless each file has a valid RSA256 signature")
    verify.add_argument("keys_dir", type=Path)
    verify.add_argument("files", type=Path, nargs="+")
    arguments = parser.parse_args(argv)
    try:
        if arguments.command == "names":
            for name, _ in load_keys(arguments.keys_dir):
                print(name)
        elif arguments.command == "pins":
            for name, digest in pins(arguments.keys_dir):
                print(f"{name} {digest}")
        elif arguments.command == "require-signing-key":
            require_signing_key(arguments.keys_dir, arguments.keyname, arguments.private_key)
        elif arguments.command == "sign":
            for path in arguments.files:
                sign_file(path, arguments.kind, arguments.private_key, arguments.keyname)
        else:
            failed = False
            for path in arguments.files:
                try:
                    print(f"{path}: signed by {verify_bytes(path.read_bytes(), arguments.keys_dir)}")
                except ApkKeyError as error:
                    print(f"apk_keys: {path}: {error}", file=sys.stderr)
                    failed = True
            return 1 if failed else 0
    except (ApkKeyError, OSError) as error:
        print(f"apk_keys: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
